"""Per-field transformation pipelines (``$steps``).

A mapping value may carry an ordered list of steps applied to its input::

    {"$from": "phone", "$steps": [
        {"fn": "builtin.trim"},
        {"fn": "python", "code": "result = value.title()"},
        {"lib": {"module": "hotel_helpers", "version": "1.2.0",
                 "function": "normalize_phone"}, "args": {"default_country": "PT"}}
    ]}

The input is ``$from`` (one field, or a list of fields giving a list value),
or ``$value`` when the orchestrator already resolved it (for example from a
``$fromResponse`` reference). Built-ins run in this process; inline Python
and library functions run in the sandbox with the whole row in scope.
"""
from __future__ import annotations

import threading
from collections.abc import Iterator, Mapping
from typing import Any

from . import builtins, library, sandbox

PIPELINE_KEY = "$steps"
VALUE_KEY = "$value"
CRYPTO_KEY = "$crypto"

# $crypto steps and values (BL-005) need an organization data key. They run
# only in the orchestrator's CallEndpoint activity; the orchestrator never
# sends them here, and this tier refuses them if they ever arrive.
CRYPTO_REFUSED = (
    "$crypto runs only in the orchestrator's CallEndpoint activity; "
    "the Python sandbox never evaluates it"
)


class StepError(RuntimeError):
    """A pipeline step failed; ``index`` is the zero-based step position."""

    def __init__(self, index: int, label: str, message: str) -> None:
        super().__init__(f"step {index + 1} ({label}): {message}")
        self.index = index
        self.label = label
        self.message = message


def is_pipeline(node: Any) -> bool:
    return isinstance(node, dict) and PIPELINE_KEY in node


def pipeline_input(node: Mapping[str, Any], row: Mapping[str, Any]) -> Any:
    if VALUE_KEY in node:
        return node[VALUE_KEY]
    source = node.get("$from")
    if isinstance(source, str):
        return row.get(source)
    if isinstance(source, list):
        return [row.get(f) for f in source]
    return None


def step_label(step: Mapping[str, Any]) -> str:
    lib = step.get("lib")
    if isinstance(lib, Mapping):
        return f"{lib.get('module')}.{lib.get('function')}"
    return str(step.get("fn"))


def iter_pipelines(node: Any) -> Iterator[Mapping[str, Any]]:
    if isinstance(node, dict):
        if PIPELINE_KEY in node:
            yield node
            return
        if "$literal" in node:
            return
        for v in node.values():
            yield from iter_pipelines(v)
    elif isinstance(node, list):
        for v in node:
            yield from iter_pipelines(v)


def library_refs(*payloads: Any) -> set[tuple[str, str]]:
    """``(module, version)`` of every library step in the given payloads."""
    refs: set[tuple[str, str]] = set()
    for payload in payloads:
        for node in iter_pipelines(payload):
            for step in node.get(PIPELINE_KEY) or []:
                lib = step.get("lib") if isinstance(step, dict) else None
                if isinstance(lib, dict):
                    refs.add((str(lib.get("module")), str(lib.get("version"))))
    return refs


def apply_step(
    step: Mapping[str, Any],
    value: Any,
    row: dict[str, Any],
    modules: Mapping[str, str],
    *,
    cancel: threading.Event | None = None,
) -> Any:
    if CRYPTO_KEY in step:
        raise ValueError(CRYPTO_REFUSED)
    args = step.get("args") or {}
    lib = step.get("lib")
    if isinstance(lib, Mapping):
        key = library.module_key(str(lib.get("module")), str(lib.get("version")))
        source = modules.get(key)
        if source is None:
            raise library.LibraryError(f"Python library module {key} is not available")
        code = library.step_code(source, str(lib.get("function")))
        return sandbox.run(code, value=value, row=row, params=dict(args), cancel=cancel)
    fn = step.get("fn")
    if fn == "python":
        code = step.get("code") or ""
        if not code.strip():
            return value
        return sandbox.run(code, value=value, row=row, cancel=cancel)
    if isinstance(fn, str) and fn.startswith("builtin."):
        return builtins.apply(fn, value, args)
    raise ValueError(f"unknown step {fn!r}")


def run_pipeline(
    node: Mapping[str, Any],
    row: dict[str, Any],
    modules: Mapping[str, str],
    *,
    cancel: threading.Event | None = None,
) -> Any:
    """Apply every step in order; the first failure raises :class:`StepError`."""
    value = pipeline_input(node, row)
    for i, step in enumerate(node.get(PIPELINE_KEY) or []):
        try:
            value = apply_step(step, value, row, modules, cancel=cancel)
        except sandbox.SandboxCancelled:
            raise
        except Exception as exc:  # reported with the step's position
            raise StepError(i, step_label(step), describe(exc)) from exc
    return value


def trace_pipeline(
    node: Mapping[str, Any],
    row: dict[str, Any],
    modules: Mapping[str, str],
    *,
    cancel: threading.Event | None = None,
) -> dict[str, Any]:
    """Run a pipeline for a preview, keeping the value after each step.

    Returns ``{"input", "steps": [{"value"} | {"error"}], "output", "error"}``.
    Steps after a failing one are not run and are not listed.
    """
    value = pipeline_input(node, row)
    trace: dict[str, Any] = {"input": value, "steps": [], "output": None, "error": None}
    for i, step in enumerate(node.get(PIPELINE_KEY) or []):
        try:
            value = apply_step(step, value, row, modules, cancel=cancel)
        except sandbox.SandboxCancelled:
            raise
        except Exception as exc:  # reported to the caller as data
            err = StepError(i, step_label(step), describe(exc))
            trace["steps"].append({"error": err.message})
            trace["error"] = str(err)
            return trace
        trace["steps"].append({"value": value})
    trace["output"] = value
    return trace


def describe(exc: BaseException) -> str:
    text = str(exc) or type(exc).__name__
    return text if len(text) <= 500 else text[:500] + "…"
