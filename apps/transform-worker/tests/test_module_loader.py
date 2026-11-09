"""The worker loads library module sources through the orchestrator
(``LoadPythonModulesWorkflow``), checks each checksum and caches by scope
(DEF-006). Versions are immutable, so a cached source never goes stale."""
from __future__ import annotations

import hashlib
from datetime import timedelta

import pytest

from migration_worker.worker import (
    LOAD_MODULES_WORKFLOW,
    ORCHESTRATOR_TASK_QUEUE,
    TemporalModuleLoader,
)

SOURCE = "def f(value, row):\n    return value\n"
SHA = hashlib.sha256(SOURCE.encode("utf-8")).hexdigest()


class _Client:
    """Stands in for the Temporal client: records every workflow start."""

    def __init__(self, modules: list[dict]) -> None:
        self.modules = modules
        self.calls: list[dict] = []

    async def execute_workflow(self, name, arg, *, id, task_queue, execution_timeout):  # noqa: A002
        self.calls.append(
            {
                "name": name,
                "arg": arg,
                "id": id,
                "task_queue": task_queue,
                "timeout": execution_timeout,
            }
        )
        wanted = {(m["module"], m["version"]) for m in arg["modules"]}
        return {"modules": [m for m in self.modules if (m["module"], m["version"]) in wanted]}


async def test_loads_through_the_orchestrator_and_caches_per_scope():
    client = _Client([{"module": "helpers", "version": "1", "source": SOURCE, "sha256": SHA}])
    loader = TemporalModuleLoader(client)  # type: ignore[arg-type]

    out = await loader.load({"orgId": 7}, {("helpers", "1"), ("missing", "2")})
    assert out == {"helpers@1": SOURCE}, "a version that does not exist is left out"
    assert len(client.calls) == 1
    call = client.calls[0]
    assert call["name"] == LOAD_MODULES_WORKFLOW
    assert call["task_queue"] == ORCHESTRATOR_TASK_QUEUE
    assert call["arg"] == {
        "orgId": 7,
        "jobId": 0,
        "modules": [{"module": "helpers", "version": "1"}, {"module": "missing", "version": "2"}],
    }
    assert call["id"].startswith("pymod-load-")
    assert call["timeout"] == timedelta(seconds=30)

    # Second request in the same scope: served from the cache for the known
    # version; the missing one is asked for again (it may exist by now).
    out = await loader.load({"orgId": 7}, {("helpers", "1")})
    assert out == {"helpers@1": SOURCE}
    assert len(client.calls) == 1
    await loader.load({"orgId": 7}, {("helpers", "1"), ("missing", "2")})
    assert len(client.calls) == 2
    assert client.calls[1]["arg"]["modules"] == [{"module": "missing", "version": "2"}]

    # Another organization (or a job-scoped request) never sees the cache of
    # the first: the orchestrator decides what that scope may load.
    await loader.load({"jobId": 42}, {("helpers", "1")})
    assert client.calls[2]["arg"] == {
        "orgId": 0,
        "jobId": 42,
        "modules": [{"module": "helpers", "version": "1"}],
    }


async def test_tampered_source_is_not_cached_or_used():
    tampered = {"module": "helpers", "version": "1", "source": SOURCE + "X = 1\n", "sha256": SHA}
    client = _Client([tampered])
    loader = TemporalModuleLoader(client)  # type: ignore[arg-type]
    out = await loader.load({"orgId": 1}, {("helpers", "1")})
    assert out == {}, "a source that fails its checksum is treated as unavailable"
    await loader.load({"orgId": 1}, {("helpers", "1")})
    assert len(client.calls) == 2, "and is asked for again next time"


async def test_cache_is_bounded():
    modules = [
        {"module": f"m{i}", "version": "1", "source": SOURCE, "sha256": SHA} for i in range(5)
    ]
    loader = TemporalModuleLoader(_Client(modules), max_entries=3)  # type: ignore[arg-type]
    for i in range(5):
        await loader.load({"orgId": 1}, {(f"m{i}", "1")})
    assert len(loader._cache) == 3  # noqa: SLF001 - the bound is the behaviour under test
    assert [k[1] for k in loader._cache] == ["m2", "m3", "m4"]  # noqa: SLF001


@pytest.mark.parametrize("scope", [{}, {"orgId": None, "jobId": None}])
async def test_unscoped_requests_still_ask_the_orchestrator(scope):
    client = _Client([])
    loader = TemporalModuleLoader(client)  # type: ignore[arg-type]
    assert await loader.load(scope, {("helpers", "1")}) == {}
    assert client.calls[0]["arg"]["orgId"] == 0 and client.calls[0]["arg"]["jobId"] == 0
