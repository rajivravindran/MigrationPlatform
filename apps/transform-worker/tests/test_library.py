import pytest

from migration_worker import library, sandbox

HELPERS = '''"""Hotel data helpers."""
import re
from datetime import date

DIAL_CODES = {"PT": "+351", "JP": "+81"}


def normalize_phone(value, row, default_country="PT"):
    """Phone number in E.164, e.g. +351912345678."""
    digits = re.sub(r"[^0-9+]", "", value or "")
    if not digits.strip("+"):
        raise ValueError("no digits")
    if digits.startswith("00"):
        digits = "+" + digits[2:]
    if not digits.startswith("+"):
        cc = row.get("country") or default_country
        digits = DIAL_CODES[cc] + digits.lstrip("0")
    return digits


def full_name(value, row, order="first last", *, upper=False):
    first = (row.get("first_name") or "").strip().title()
    last = (row.get("last_name") or "").strip().title()
    parts = [first, last] if order == "first last" else [last, first]
    out = " ".join(p for p in parts if p)
    return out.upper() if upper else out


def helper(x):
    return x


def year(value, row):
    return date.fromisoformat(value).year
'''


def test_inspect_lists_step_functions_with_settings_and_docs():
    out = library.inspect_source(HELPERS)
    assert out["ok"], out["errors"]
    by_name = {f["name"]: f for f in out["functions"]}
    assert set(by_name) == {"normalize_phone", "full_name", "year"}  # helper(x) is not a step
    assert by_name["normalize_phone"]["params"] == [{"name": "default_country", "default": "PT"}]
    assert by_name["normalize_phone"]["doc"].startswith("Phone number in E.164")
    assert by_name["full_name"]["params"] == [
        {"name": "order", "default": "first last"},
        {"name": "upper", "default": False},
    ]
    assert out["imports"] == ["datetime", "re"]


@pytest.mark.parametrize(
    ("source", "fragment"),
    [
        ("import os\ndef f(value, row):\n    return value\n", "import of 'os' is not allowed"),
        ("from subprocess import run\ndef f(value, row):\n    return 1\n", "'subprocess'"),
        ("def f(value, row):\n    import socket\n    return 1\n", "'socket'"),
        ("from . import x\ndef f(value, row):\n    return 1\n", "not allowed"),
        ("def f(value, row)\n    return 1\n", "SyntaxError"),
        ("class A:\n    pass\n", "classes are not supported"),
        ("def f(value, row):\n    return value.__class__\n", "__class__"),
        ("_secret = 1\ndef f(value, row):\n    return _secret\n", "_secret"),
        ("print('loaded')\ndef f(value, row):\n    return 1\n", "top level"),
        ("for i in range(3):\n    pass\ndef f(value, row):\n    return 1\n", "top level"),
        ("def only_helper(x):\n    return x\n", "no step functions"),
        ("x" * (library.MAX_SOURCE_BYTES + 1), "larger than"),
    ],
)
def test_inspect_rejects_unsafe_or_invalid_modules(source, fragment):
    out = library.inspect_source(source)
    assert not out["ok"]
    assert any(fragment in e for e in out["errors"]), out["errors"]


def test_library_function_runs_in_the_sandbox_with_settings(no_leaked_children):
    code = library.step_code(HELPERS, "normalize_phone")
    out = sandbox.run(code, value="912 345 678", row={"country": "JP"}, params={})
    assert out == "+81912345678"
    assert (
        sandbox.run(code, value="0912345678", row={}, params={"default_country": "PT"})
        == "+351912345678"
    )
    with pytest.raises(sandbox.SandboxError, match="no digits"):
        sandbox.run(code, value="n/a", row={}, params={})


def test_allowlisted_imports_work_and_others_fail_at_run_time(no_leaked_children):
    code = library.step_code(HELPERS, "year")
    assert sandbox.run(code, value="2026-11-14", row={}) == 2026
    with pytest.raises(sandbox.SandboxError, match="ImportError"):
        sandbox.run("import os\nresult = 1", value=None, row={})
    ok = (
        "import math\nimport json\nfrom decimal import Decimal\n"
        "result = [math.floor(2.7), json.dumps([1]), str(Decimal('1.50'))]"
    )
    assert sandbox.run(ok, value=None, row={}) == [2, "[1]", "1.50"]


def test_step_code_refuses_injected_function_names():
    with pytest.raises(library.LibraryError):
        library.step_code("def f(value, row):\n    return 1\n", "f(value, row); import os #")
