"""Python library modules: plug-and-play transformation functions.

A library module is the text of a ``.py`` file stored by the API
(``POST /python-modules``) as an immutable, versioned record. Every public
top-level function of the form ``def f(value, row, **settings)`` becomes a
step a designer can add to a field pipeline; parameters after ``value`` and
``row`` become the step's settings.

Library code runs in the same sandbox, with the same guard policy and limits,
as ``$py`` expressions and preprocess snippets (see :mod:`sandbox_child`).
This module only inspects source (``inspect_source``) and builds the code
the sandbox runs for one step (``step_code``).
"""
from __future__ import annotations

import ast
import json
import re
from typing import Any

from RestrictedPython import compile_restricted_exec

# Modules library code may import; each yields a curated namespace in the
# sandbox (``sandbox_child.IMPORTABLE``).
ALLOWED_IMPORTS = frozenset({"re", "datetime", "math", "decimal", "json", "string"})

MAX_SOURCE_BYTES = 64 * 1024
NAME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_]{0,63}$")
VERSION_RE = re.compile(r"^[0-9]+(\.[0-9]+){0,2}$")

_TOP_LEVEL_ALLOWED = (
    ast.Import,
    ast.ImportFrom,
    ast.FunctionDef,
    ast.Assign,
    ast.AnnAssign,
    ast.Expr,  # constant expressions (docstrings) only; checked below
    ast.Pass,
)


class LibraryError(ValueError):
    """A library module or a step referencing one is not usable."""


def inspect_source(source: str) -> dict[str, Any]:
    """Validate a module and describe its step functions.

    Returns ``{"ok": bool, "errors": [str], "functions": [...], "imports": [...]}``
    where each function is ``{"name", "params": [{"name", "default"}], "doc"}``.
    Never raises for bad user code: problems are reported in ``errors``.
    """
    errors: list[str] = []
    if len(source.encode("utf-8")) > MAX_SOURCE_BYTES:
        return _result([f"module is larger than {MAX_SOURCE_BYTES // 1024} KiB"], [], [])
    try:
        tree = ast.parse(source)
    except SyntaxError as exc:
        where = f"line {exc.lineno}: " if exc.lineno else ""
        return _result([f"SyntaxError: {where}{exc.msg}"], [], [])

    imports = _check_nodes(tree, errors)
    _check_top_level(tree, errors)

    compiled = compile_restricted_exec(source)
    errors.extend(compiled.errors)

    functions = []
    for node in tree.body:
        if not isinstance(node, ast.FunctionDef) or node.name.startswith("_"):
            continue
        if node.decorator_list:
            errors.append(f"line {node.lineno}: decorators are not supported ({node.name})")
            continue
        described = _describe_function(node)
        if described is not None:
            functions.append(described)
    if not functions and not errors:
        errors.append(
            "no step functions found: define at least one function like "
            "def normalize(value, row, **settings)"
        )
    return _result(errors, functions, sorted(imports))


def _check_nodes(tree: ast.AST, errors: list[str]) -> set[str]:
    """Imports, classes, async and global/nonlocal anywhere in the module."""
    imports: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                imports.add(alias.name)
                if alias.name not in ALLOWED_IMPORTS:
                    errors.append(_import_error(node, alias.name))
        elif isinstance(node, ast.ImportFrom):
            name = ("." * node.level) + (node.module or "")
            imports.add(name)
            if node.level or name not in ALLOWED_IMPORTS:
                errors.append(_import_error(node, name))
        elif isinstance(node, ast.ClassDef):
            errors.append(f"line {node.lineno}: classes are not supported; use functions")
        elif isinstance(node, ast.AsyncFunctionDef | ast.Await | ast.AsyncFor | ast.AsyncWith):
            errors.append(f"line {node.lineno}: async code is not supported")
        elif isinstance(node, ast.Global | ast.Nonlocal):
            errors.append(f"line {node.lineno}: global and nonlocal are not supported")
    return imports


def _check_top_level(tree: ast.Module, errors: list[str]) -> None:
    """Only imports, constants (and docstrings) and functions at the top level."""
    for node in tree.body:
        constant_expr = isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant)
        if not isinstance(node, _TOP_LEVEL_ALLOWED) or (
            isinstance(node, ast.Expr) and not constant_expr
        ):
            errors.append(
                f"line {node.lineno}: only imports, constants and functions are allowed at "
                f"the top level of a module (found {type(node).__name__.lower()})"
            )


def _result(
    errors: list[str], functions: list[dict[str, Any]], imports: list[str]
) -> dict[str, Any]:
    seen: list[str] = []
    for e in errors:
        if e not in seen:
            seen.append(e)
    return {"ok": not seen, "errors": seen, "functions": functions, "imports": imports}


def _import_error(node: ast.stmt, name: str) -> str:
    allowed = ", ".join(sorted(ALLOWED_IMPORTS))
    return f"line {node.lineno}: import of {name!r} is not allowed (allowed: {allowed})"


def _describe_function(node: ast.FunctionDef) -> dict[str, Any] | None:
    """A step function takes ``value`` and ``row`` first; other public
    functions are helpers and are not offered as steps."""
    args = node.args
    positional = [*args.posonlyargs, *args.args]
    if len(positional) < 2:
        return None
    defaults: list[ast.expr | None] = [None] * (len(positional) - len(args.defaults))
    defaults += list(args.defaults)
    params = [
        {"name": a.arg, "default": _default(d)}
        for a, d in list(zip(positional, defaults, strict=True))[2:]
    ]
    params += [
        {"name": a.arg, "default": _default(d)}
        for a, d in zip(args.kwonlyargs, args.kw_defaults, strict=True)
    ]
    return {"name": node.name, "params": params, "doc": ast.get_docstring(node) or ""}


def _default(node: ast.expr | None) -> Any:
    """JSON-friendly default: literals as values, anything else as source text."""
    if node is None:
        return None
    try:
        value = ast.literal_eval(node)
    except (ValueError, SyntaxError, TypeError):
        return ast.unparse(node)
    if isinstance(value, str | int | float | bool) or value is None:
        return value
    if isinstance(value, list | tuple | dict):
        try:
            json.dumps(value)
            return list(value) if isinstance(value, tuple) else value
        except (TypeError, ValueError):
            return ast.unparse(node)
    return ast.unparse(node)


def step_code(source: str, function: str) -> str:
    """The sandbox program for one library step: the module, then a call of
    ``function`` with the step's settings (``mp_step_args``)."""
    if not NAME_RE.match(function):
        raise LibraryError(f"invalid function name {function!r}")
    return f"{source}\n\nresult = {function}(value, row, **mp_step_args)\n"


def module_key(module: str, version: str) -> str:
    return f"{module}@{version}"
