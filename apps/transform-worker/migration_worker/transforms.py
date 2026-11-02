"""Core transform logic - preprocess rows, render payload templates."""
from __future__ import annotations

import copy
import threading
from collections.abc import Iterable, Mapping
from typing import Any

from . import builtins, pipelines, sandbox
from .template import PreprocessStep, RuleTemplate


def preprocess_row(
    row: dict[str, Any],
    steps: Iterable[PreprocessStep],
    *,
    cancel: threading.Event | None = None,
) -> dict[str, Any]:
    out = copy.deepcopy(row)
    for step in steps:
        value = out.get(step.field)
        if step.fn == "python":
            if not step.code:
                continue
            out[step.field] = sandbox.run(step.code, value=value, row=out, cancel=cancel)
        elif step.fn.startswith("builtin."):
            out[step.field] = builtins.apply(step.fn, value, step.args or {})
        else:
            raise ValueError(f"unknown preprocess fn {step.fn!r}")
    return out


def build_payload(
    row: dict[str, Any],
    template_dict: dict[str, Any],
    *,
    cancel: threading.Event | None = None,
    modules: Mapping[str, str] | None = None,
) -> dict[str, Any]:
    payload_template = template_dict.get("mapping", {}).get("payload", {})
    return _render(payload_template, row, cancel, modules or {})


def _render(
    template: Any,
    row: dict[str, Any],
    cancel: threading.Event | None,
    modules: Mapping[str, str],
) -> Any:
    if isinstance(template, dict):
        if pipelines.CRYPTO_KEY in template:
            # Rendering into the spec would resolve its $from to plaintext.
            raise ValueError(pipelines.CRYPTO_REFUSED)
        if pipelines.is_pipeline(template):
            return pipelines.run_pipeline(template, row, modules, cancel=cancel)
        if "$from" in template:
            field = template["$from"]
            return row.get(field)
        if "$py" in template:
            code = f"result = {template['$py']}"
            return sandbox.run(code, value=None, row=row, cancel=cancel)
        if "$const" in template:
            return template["$const"]
        return {k: _render(v, row, cancel, modules) for k, v in template.items()}
    if isinstance(template, list):
        return [_render(v, row, cancel, modules) for v in template]
    return template


def render_py_expressions(
    payload: Any,
    row: dict[str, Any],
    *,
    cancel: threading.Event | None = None,
    modules: Mapping[str, str] | None = None,
) -> Any:
    """Evaluate the remaining ``$py`` sigils and ``$steps`` pipelines in an
    already-rendered payload.

    The Go workflow resolves ``$from``/``$fromResponse``/``$literal`` itself and
    ships the partially-rendered payload here so the sandbox tier only runs
    Python expressions and field pipelines (with the preprocessed row in
    scope). A failing pipeline step raises :class:`pipelines.StepError`.
    """
    mods = modules or {}
    if isinstance(payload, dict):
        if pipelines.CRYPTO_KEY in payload:
            raise ValueError(pipelines.CRYPTO_REFUSED)
        if pipelines.is_pipeline(payload):
            return pipelines.run_pipeline(payload, row, mods, cancel=cancel)
        if "$py" in payload:
            code = f"result = {payload['$py']}"
            return sandbox.run(code, value=None, row=row, cancel=cancel)
        return {
            k: render_py_expressions(v, row, cancel=cancel, modules=mods)
            for k, v in payload.items()
        }
    if isinstance(payload, list):
        return [render_py_expressions(v, row, cancel=cancel, modules=mods) for v in payload]
    return payload


def preview_preprocess_row(
    row: dict[str, Any],
    steps: Iterable[PreprocessStep],
    *,
    cancel: threading.Event | None = None,
) -> dict[str, Any]:
    """``preprocess_row`` for previews and preflight: a failing step is
    reported instead of raised, so one bad row does not hide the others.

    Returns ``{"row": out}`` or ``{"error": msg, "step": id, "field": f}``.
    Cancellation still propagates.
    """
    out = copy.deepcopy(row)
    for step in steps:
        try:
            out = preprocess_row(out, [step], cancel=cancel)
        except sandbox.SandboxCancelled:
            raise
        except Exception as exc:  # reported to the caller as data
            where = f"preprocess step {step.id!r} ({step.fn} on {step.field!r})"
            return {
                "error": f"{where}: {_describe(exc)}",
                "step": step.id,
                "field": step.field,
            }
    return {"row": out}


def preview_py_expressions(
    payload: Any,
    row: dict[str, Any],
    *,
    cancel: threading.Event | None = None,
    modules: Mapping[str, str] | None = None,
) -> dict[str, Any]:
    """``render_py_expressions`` that evaluates every ``$py`` sigil and
    ``$steps`` pipeline and collects failures instead of stopping at the first.

    Returns ``{"payload": rendered, "errors": [{"location", "error"}],
    "traces": [{"location", "input", "steps", "output", "error"}]}``: a failed
    value renders as ``None``, and each pipeline reports the value after every
    step. Cancellation still propagates.
    """
    errors: list[dict[str, str]] = []
    traces: list[dict[str, Any]] = []
    mods = modules or {}

    def walk(node: Any, location: str) -> Any:
        if isinstance(node, dict):
            if pipelines.is_pipeline(node):
                trace = pipelines.trace_pipeline(node, row, mods, cancel=cancel)
                traces.append({"location": location or "$", **trace})
                if trace["error"]:
                    errors.append({"location": location or "$", "error": trace["error"]})
                    return None
                return trace["output"]
            if "$py" in node:
                code = f"result = {node['$py']}"
                try:
                    return sandbox.run(code, value=None, row=row, cancel=cancel)
                except sandbox.SandboxCancelled:
                    raise
                except Exception as exc:  # reported to the caller as data
                    errors.append({"location": location or "$", "error": _describe(exc)})
                    return None
            return {k: walk(v, f"{location}.{k}" if location else k) for k, v in node.items()}
        if isinstance(node, list):
            return [walk(v, f"{location}[{i}]") for i, v in enumerate(node)]
        return node

    rendered = walk(payload, "")
    return {"payload": rendered, "errors": errors, "traces": traces}


def _describe(exc: BaseException) -> str:
    text = str(exc) or type(exc).__name__
    return text if len(text) <= 500 else text[:500] + "…"


def apply_batch(rows: list[dict[str, Any]], template: RuleTemplate) -> list[dict[str, Any]]:
    out = []
    for row in rows:
        pre = preprocess_row(row, template.preprocess)
        payload = build_payload(pre, template.model_dump(by_alias=True))
        out.append(payload)
    return out
