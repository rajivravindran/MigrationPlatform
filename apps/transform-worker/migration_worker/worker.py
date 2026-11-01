"""Temporal worker hosting the transformation activities.

The Go orchestrator dispatches ``preprocess_batch`` and ``build_payload_batch``
activities onto the ``transforms`` task queue whenever it encounters Python
transformations. Keeping these in a dedicated worker lets us scale the Python
sandbox tier independently of the Go workflow/IO tier.

Activities are async so heartbeats and cancellation are handled on the event
loop, while each row's blocking work (sandbox subprocesses, CPU transforms)
runs on a bounded thread pool. One row per activity is in flight at a time, so
pending executor work is bounded by ``ACTIVITY_CONCURRENCY``.
"""
from __future__ import annotations

import asyncio
import hashlib
import logging
import os
import threading
import time
import uuid
from collections import OrderedDict
from collections.abc import Callable, Mapping
from concurrent.futures import Executor, ThreadPoolExecutor
from datetime import timedelta
from typing import Any, Protocol

from prometheus_client import Counter, Histogram, start_http_server
from temporalio import activity, workflow
from temporalio.client import Client
from temporalio.worker import Worker

from . import library, pipelines, transforms
from .settings import env_float, env_int
from .template import PreprocessStep, RuleTemplate

TASK_QUEUE = "transforms"
LOGGER = logging.getLogger("migration_worker")

PREPROCESS_LAT = Histogram("preprocess_batch_seconds", "Latency of preprocess_batch activity")
PAYLOAD_LAT = Histogram("payload_batch_seconds", "Latency of build_payload_batch activity")
ROWS_PROCESSED = Counter("transform_rows_processed_total", "Rows processed through transforms")

# Long enough for the sandbox to notice cancellation and reap its child.
_CANCEL_GRACE_S = 5.0

RowFn = Callable[[dict[str, Any], threading.Event], Any]

# Orchestrator workflow that reads library module sources from the database.
LOAD_MODULES_WORKFLOW = "LoadPythonModulesWorkflow"
ORCHESTRATOR_TASK_QUEUE = "migration"


class ModuleLoader(Protocol):
    """Resolves library module sources for one organization or job."""

    async def load(
        self, scope: Mapping[str, Any], refs: set[tuple[str, str]]
    ) -> dict[str, str]:
        """Sources keyed ``module@version``; refs that do not exist are left out."""
        ...


class TemporalModuleLoader:
    """Loads module sources through the orchestrator and caches them.

    Versions are immutable, so a cached source never goes stale. The cache is
    keyed by scope (organization, or job when only the job is known) and
    bounded. Each source is checked against the SHA-256 the orchestrator
    reports before it is cached.
    """

    def __init__(self, client: Client, *, max_entries: int = 512) -> None:
        self._client = client
        self._max_entries = max_entries
        self._cache: OrderedDict[tuple[str, str, str], str] = OrderedDict()
        self._lock = asyncio.Lock()

    async def load(
        self, scope: Mapping[str, Any], refs: set[tuple[str, str]]
    ) -> dict[str, str]:
        scope_key = _scope_key(scope)
        async with self._lock:
            missing = sorted(r for r in refs if (scope_key, *r) not in self._cache)
            if missing:
                result = await self._client.execute_workflow(
                    LOAD_MODULES_WORKFLOW,
                    {
                        "orgId": scope.get("orgId") or 0,
                        "jobId": scope.get("jobId") or 0,
                        "modules": [{"module": m, "version": v} for m, v in missing],
                    },
                    id=f"pymod-load-{uuid.uuid4()}",
                    task_queue=ORCHESTRATOR_TASK_QUEUE,
                    execution_timeout=timedelta(seconds=30),
                )
                self._store(scope_key, (result or {}).get("modules") or [])
            out = {}
            for module, version in refs:
                key = (scope_key, module, version)
                if key in self._cache:
                    self._cache.move_to_end(key)
                    out[library.module_key(module, version)] = self._cache[key]
            return out

    def _store(self, scope_key: str, items: list[dict[str, Any]]) -> None:
        for item in items:
            source = item.get("source") or ""
            digest = hashlib.sha256(source.encode("utf-8")).hexdigest()
            if item.get("sha256") and item["sha256"] != digest:
                LOGGER.error(
                    "python module %s@%s failed its checksum; not cached",
                    item.get("module"), item.get("version"),
                )
                continue
            self._cache[(scope_key, str(item["module"]), str(item["version"]))] = source
        while len(self._cache) > self._max_entries:
            self._cache.popitem(last=False)


def _scope_key(scope: Mapping[str, Any]) -> str:
    if scope.get("orgId"):
        return f"org:{scope['orgId']}"
    if scope.get("jobId"):
        return f"job:{scope['jobId']}"
    return "none"


class TransformActivities:
    def __init__(
        self,
        executor: Executor,
        *,
        heartbeat_interval_s: float = 5.0,
        module_loader: ModuleLoader | None = None,
    ) -> None:
        if heartbeat_interval_s <= 0:
            raise ValueError("heartbeat_interval_s must be positive")
        self._executor = executor
        self._heartbeat_interval_s = heartbeat_interval_s
        self._module_loader = module_loader

    async def _modules(self, payload: Mapping[str, Any], *trees: Any) -> dict[str, str]:
        """Library module sources referenced by ``trees`` (empty when none).

        ``payload`` carries the scope: ``orgId`` (previews) or ``jobId`` (jobs).
        A module that cannot be found is left out, so the step that uses it
        fails with "not available" like any other step error.
        """
        refs = pipelines.library_refs(*trees)
        if not refs:
            return {}
        if self._module_loader is None:
            LOGGER.warning("python library modules requested but no loader is configured")
            return {}
        scope = {"orgId": payload.get("orgId"), "jobId": payload.get("jobId")}
        return await self._module_loader.load(scope, refs)

    @activity.defn(name="preprocess_batch")
    async def preprocess_batch(self, payload: dict[str, Any]) -> list[dict[str, Any]]:
        steps = [PreprocessStep(**s) for s in payload["steps"]]
        start = time.perf_counter()
        try:
            return await self._run_rows(
                payload["rows"],
                lambda row, cancel: transforms.preprocess_row(row, steps, cancel=cancel),
                on_row_done=ROWS_PROCESSED.inc,
            )
        finally:
            PREPROCESS_LAT.observe(time.perf_counter() - start)

    @activity.defn(name="build_payload_batch")
    async def build_payload_batch(self, payload: dict[str, Any]) -> list[dict[str, Any]]:
        template = RuleTemplate.model_validate(payload["template"]).model_dump(by_alias=True)
        modules = await self._modules(payload, template.get("mapping"))
        start = time.perf_counter()
        try:
            return await self._run_rows(
                payload["rows"],
                lambda row, cancel: transforms.build_payload(
                    row, template, cancel=cancel, modules=modules
                ),
            )
        finally:
            PAYLOAD_LAT.observe(time.perf_counter() - start)

    @activity.defn(name="render_payload_batch")
    async def render_payload_batch(self, payload: dict[str, Any]) -> list[dict[str, Any]]:
        """Evaluate the remaining $py expressions and $steps pipelines in a
        partially-rendered payload.

        Input: {"rows": [row, ...], "payload": partially-rendered payload
        template, "jobId"?: int, "orgId"?: int}.
        Output: one fully-rendered payload per row.
        """
        tpl = payload["payload"]
        modules = await self._modules(payload, tpl)
        start = time.perf_counter()
        try:
            return await self._run_rows(
                payload["rows"],
                lambda row, cancel: transforms.render_py_expressions(
                    tpl, row, cancel=cancel, modules=modules
                ),
            )
        finally:
            PAYLOAD_LAT.observe(time.perf_counter() - start)

    @activity.defn(name="preview_preprocess_batch")
    async def preview_preprocess_batch(self, payload: dict[str, Any]) -> list[dict[str, Any]]:
        """Preprocess rows for a preview or preflight without stopping at the
        first failing row: each result is ``{"row": ...}`` or ``{"error": ...}``.
        Uses the same sandbox and limits as ``preprocess_batch``.
        """
        steps = [PreprocessStep(**s) for s in payload["steps"]]
        start = time.perf_counter()
        try:
            return await self._run_rows(
                payload["rows"],
                lambda row, cancel: transforms.preview_preprocess_row(row, steps, cancel=cancel),
            )
        finally:
            PREPROCESS_LAT.observe(time.perf_counter() - start)

    @activity.defn(name="preview_render_batch")
    async def preview_render_batch(self, payload: dict[str, Any]) -> list[dict[str, Any]]:
        """Evaluate the ``$py`` sigils and ``$steps`` pipelines of
        partially-rendered payloads for a preview or preflight, collecting
        per-expression errors and the value after each pipeline step.

        Input: ``{"items": [{"row": row, "payload": partial}, ...], "orgId"?: int}``.
        Output: one ``{"payload": ..., "errors": [...], "traces": [...]}`` per item.
        """
        items = payload["items"]
        modules = await self._modules(payload, *(item["payload"] for item in items))
        start = time.perf_counter()
        try:
            return await self._run_rows(
                items,
                lambda item, cancel: transforms.preview_py_expressions(
                    item["payload"], item["row"], cancel=cancel, modules=modules
                ),
            )
        finally:
            PAYLOAD_LAT.observe(time.perf_counter() - start)

    @activity.defn(name="inspect_python_module")
    async def inspect_python_module(self, payload: dict[str, Any]) -> dict[str, Any]:
        """Validate a library module's source and describe its step functions.

        Input: ``{"source": str}``. Output: see :func:`library.inspect_source`.
        """
        loop = asyncio.get_running_loop()
        return await loop.run_in_executor(
            self._executor, library.inspect_source, payload.get("source") or ""
        )

    async def _run_rows(
        self,
        rows: list[dict[str, Any]],
        fn: RowFn,
        *,
        on_row_done: Callable[[], None] | None = None,
    ) -> list[Any]:
        """Apply ``fn`` to each row on the executor, heartbeating progress.

        Heartbeat details are ``{"rows_processed": n, "rows_total": total}``.
        On cancellation the in-flight row's sandbox child is killed before the
        ``CancelledError`` propagates.
        """
        loop = asyncio.get_running_loop()
        cancel = threading.Event()
        total = len(rows)
        results: list[Any] = []
        future: asyncio.Future[Any] | None = None
        next_beat = time.monotonic() + self._heartbeat_interval_s
        try:
            for row in rows:
                future = loop.run_in_executor(self._executor, fn, row, cancel)
                while not future.done():
                    await asyncio.wait({future}, timeout=max(0.0, next_beat - time.monotonic()))
                    if time.monotonic() >= next_beat:
                        activity.heartbeat(_progress(len(results), total))
                        next_beat = time.monotonic() + self._heartbeat_interval_s
                results.append(future.result())
                if on_row_done is not None:
                    on_row_done()
                if time.monotonic() >= next_beat:
                    activity.heartbeat(_progress(len(results), total))
                    next_beat = time.monotonic() + self._heartbeat_interval_s
            activity.heartbeat(_progress(total, total))
            return results
        except asyncio.CancelledError:
            cancel.set()
            if future is not None and not future.done():
                await asyncio.wait({future}, timeout=_CANCEL_GRACE_S)
                if future.done() and not future.cancelled():
                    future.exception()
            LOGGER.info(
                "transform batch cancelled activity_id=%s rows_processed=%d rows_total=%d",
                activity.info().activity_id, len(results), total,
            )
            raise


def _progress(processed: int, total: int) -> dict[str, int]:
    return {"rows_processed": processed, "rows_total": total}


async def main() -> None:
    logging.basicConfig(
        level=logging.INFO,
        format='{"time":"%(asctime)s","level":"%(levelname)s","msg":"%(message)s"}',
    )
    metrics_port = int(os.environ.get("METRICS_PORT", "9464"))
    start_http_server(metrics_port)
    LOGGER.info("prometheus metrics listening on :%d", metrics_port)

    max_workers = env_int("TRANSFORM_MAX_WORKERS", os.cpu_count() or 4)
    heartbeat_interval_s = env_float("TRANSFORM_HEARTBEAT_INTERVAL_S", 5.0)
    executor = ThreadPoolExecutor(max_workers=max_workers, thread_name_prefix="transform")
    client = await Client.connect(
        os.environ.get("TEMPORAL_ADDRESS", "localhost:7233"),
        namespace=os.environ.get("TEMPORAL_NAMESPACE", "default"),
    )
    activities = TransformActivities(
        executor,
        heartbeat_interval_s=heartbeat_interval_s,
        module_loader=TemporalModuleLoader(client),
    )
    worker = Worker(
        client,
        task_queue=TASK_QUEUE,
        activities=[
            activities.preprocess_batch,
            activities.build_payload_batch,
            activities.render_payload_batch,
            activities.preview_preprocess_batch,
            activities.preview_render_batch,
            activities.inspect_python_module,
        ],
        max_concurrent_activities=env_int("ACTIVITY_CONCURRENCY", 64),
    )
    LOGGER.info(
        "transform-worker listening on queue %s max_workers=%d heartbeat_interval_s=%.1f",
        TASK_QUEUE, max_workers, heartbeat_interval_s,
    )
    try:
        await worker.run()
    finally:
        executor.shutdown(wait=True, cancel_futures=True)


# Workflow registration is not required - this worker hosts activities only.
workflow._NOT_REGISTERED = True  # noqa: SLF001 - sentinel to document intent


if __name__ == "__main__":
    asyncio.run(main())
