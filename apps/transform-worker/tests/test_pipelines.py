import json
from pathlib import Path

import pydantic
import pytest
from temporalio.testing import ActivityEnvironment

from migration_worker import pipelines, transforms
from migration_worker.builtins import apply
from migration_worker.template import RuleTemplate
from migration_worker.worker import TransformActivities

FIXTURES = Path(__file__).parents[3] / "packages" / "rule-schema" / "fixtures"

PHONE_MODULE = '''import re


def normalize_phone(value, row, default_country="PT"):
    """E.164 phone number."""
    digits = re.sub(r"[^0-9+]", "", value or "")
    if not digits:
        raise ValueError("no digits")
    if not digits.startswith("+"):
        code = {"PT": "+351", "JP": "+81"}[row.get("country") or default_country]
        digits = code + digits.lstrip("0")
    return digits
'''
MODULES = {"hotel_helpers@1.2.0": PHONE_MODULE}
PHONE_STEP = {
    "lib": {"module": "hotel_helpers", "version": "1.2.0", "function": "normalize_phone"},
    "args": {"default_country": "PT"},
}


def test_title_and_join_builtins():
    assert apply("builtin.title", "  ana  SILVA") == "  Ana  Silva"
    assert apply("builtin.title", "o'brien-smith") == "O'Brien-Smith"
    assert apply("builtin.join", ["ana", "", None, "Silva"], {"separator": " "}) == "ana Silva"
    assert apply("builtin.join", "solo", {"values": ["x"], "separator": "-"}) == "solo-x"


def test_builtin_steps_run_in_order():
    node = {"$from": "name", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.title"}]}
    assert pipelines.run_pipeline(node, {"name": "  ana  "}, {}) == "Ana"


def test_several_inputs_give_a_list_value():
    node = {"$from": ["first", "last"], "$steps": [{"fn": "builtin.join"}]}
    assert pipelines.run_pipeline(node, {"first": "Ana", "last": "Silva"}, {}) == "Ana Silva"


def test_resolved_value_takes_precedence_over_from():
    node = {"$value": 7, "$steps": [{"fn": "builtin.coerce", "args": {"to": "string"}}]}
    assert pipelines.run_pipeline(node, {}, {}) == "7"


def test_python_and_library_steps_see_the_whole_row(no_leaked_children):
    node = {
        "$from": "phone",
        "$steps": [
            {"fn": "builtin.trim"},
            {"fn": "python", "code": "result = value.replace('-', '')"},
            PHONE_STEP,
        ],
    }
    assert pipelines.run_pipeline(node, {"phone": " 90-1234-5678 ", "country": "JP"}, MODULES) == (
        "+819012345678"
    )


def test_failing_step_reports_its_position(no_leaked_children):
    node = {"$from": "phone", "$steps": [{"fn": "builtin.trim"}, PHONE_STEP]}
    with pytest.raises(pipelines.StepError) as err:
        pipelines.run_pipeline(node, {"phone": "n/a"}, MODULES)
    assert err.value.index == 1
    assert "step 2 (hotel_helpers.normalize_phone)" in str(err.value)
    assert "no digits" in str(err.value)


def test_missing_module_is_a_step_error():
    node = {"$from": "phone", "$steps": [PHONE_STEP]}
    with pytest.raises(pipelines.StepError, match="hotel_helpers@1.2.0 is not available"):
        pipelines.run_pipeline(node, {"phone": "1"}, {})


def test_preview_reports_value_after_each_step(no_leaked_children):
    payload = {
        "contact": {
            "phone": {"$value": " 0912345678 ", "$steps": [{"fn": "builtin.trim"}, PHONE_STEP]}
        },
        "bad": {"$value": "n/a", "$steps": [PHONE_STEP, {"fn": "builtin.lowercase"}]},
        "plain": 1,
    }
    out = transforms.preview_py_expressions(payload, {"country": "PT"}, modules=MODULES)
    assert out["payload"] == {"contact": {"phone": "+351912345678"}, "bad": None, "plain": 1}
    traces = {t["location"]: t for t in out["traces"]}
    assert traces["contact.phone"]["steps"] == [{"value": "0912345678"}, {"value": "+351912345678"}]
    assert traces["contact.phone"]["output"] == "+351912345678"
    assert traces["bad"]["steps"] == [{"error": "SandboxError: ValueError: no digits"}] or (
        "no digits" in traces["bad"]["steps"][0]["error"]
    )
    assert len(traces["bad"]["steps"]) == 1  # later steps are not run
    assert [e["location"] for e in out["errors"]] == ["bad"]


def test_templates_without_steps_render_as_before():
    tpl = {"mapping": {"payload": {"a": {"$from": "x"}, "b": {"$const": 2}, "c": "lit"}}}
    assert transforms.build_payload({"x": 1}, tpl) == {"a": 1, "b": 2, "c": "lit"}
    nested = {"a": 1, "n": {"k": [1]}}
    assert transforms.render_py_expressions(nested, {}) == nested


def test_library_refs_are_collected_from_payloads():
    payload = {
        "a": {"$value": 1, "$steps": [PHONE_STEP, {"fn": "builtin.trim"}]},
        "b": [{"$literal": {"$steps": []}}],
    }
    assert pipelines.library_refs(payload) == {("hotel_helpers", "1.2.0")}


def test_golden_field_steps_fixture_validates_and_round_trips():
    data = json.loads((FIXTURES / "golden_field_steps.json").read_text())
    template = RuleTemplate.model_validate(data)
    auth = template.steps[0].destination.auth
    assert auth is not None and auth.type == "oauth2_client"
    assert auth.tokenUrl == "https://login.example.com/oauth2/token" and auth.audience
    again = RuleTemplate.model_validate_json(template.model_dump_json(by_alias=True))
    assert again == template


@pytest.mark.parametrize(
    "node",
    [
        {"$from": "a", "$steps": [{"fn": "builtin.trim", "lib": PHONE_STEP["lib"]}]},
        {"$from": "a", "$steps": [{}]},
        {"$from": "a", "$steps": [{"fn": "python"}]},
        {"$from": "a", "$steps": [{"fn": "builtin.trim", "code": "x"}]},
        {"$from": "a", "$steps": [{"fn": "os.system"}]},
        {"$from": "a", "$steps": [{"lib": {"module": "m", "version": "latest", "function": "f"}}]},
        {"$from": "a", "$steps": [{"lib": {"module": "m", "version": "1", "function": "f()"}}]},
        {"$from": "a", "$steps": [], "extra": 1},
        {"$from": [], "$steps": []},
        {"$from": "a", "$fromResponse": "s", "path": "$.id", "$steps": []},
    ],
)
def test_invalid_pipelines_are_rejected(node):
    data = json.loads((FIXTURES / "golden.json").read_text())
    data["mapping"]["payload"]["x"] = node
    with pytest.raises(pydantic.ValidationError):
        RuleTemplate.model_validate(data)


def test_auth_rejects_unknown_keys():
    data = json.loads((FIXTURES / "golden_steps.json").read_text())
    data["steps"][0]["destination"]["auth"]["token"] = "inline-secret"
    with pytest.raises(pydantic.ValidationError):
        RuleTemplate.model_validate(data)


class _Loader:
    def __init__(self) -> None:
        self.calls: list[tuple[dict, set]] = []

    async def load(self, scope, refs):
        self.calls.append((dict(scope), set(refs)))
        return {k: v for k, v in MODULES.items() if tuple(k.split("@")) in refs}


async def test_render_activity_loads_modules_once_per_batch(executor, no_leaked_children):
    loader = _Loader()
    acts = TransformActivities(executor, module_loader=loader)
    out = await ActivityEnvironment().run(
        acts.render_payload_batch,
        {
            "jobId": 42,
            "rows": [{"country": "PT"}, {"country": "JP"}],
            "payload": {"p": {"$value": "912345678", "$steps": [PHONE_STEP]}},
        },
    )
    assert out == [{"p": "+351912345678"}, {"p": "+81912345678"}]
    assert loader.calls == [({"orgId": None, "jobId": 42}, {("hotel_helpers", "1.2.0")})]


async def test_preview_activity_returns_traces(executor, no_leaked_children):
    acts = TransformActivities(executor, module_loader=_Loader())
    out = await ActivityEnvironment().run(
        acts.preview_render_batch,
        {
            "orgId": 1,
            "items": [
                {"row": {"n": " ana "}, "payload": {"n": {"$value": " ana ", "$steps": [
                    {"fn": "builtin.trim"}, {"fn": "builtin.title"}]}}},
            ],
        },
    )
    assert out[0]["payload"] == {"n": "Ana"}
    assert out[0]["traces"][0]["steps"] == [{"value": "ana"}, {"value": "Ana"}]


async def test_inspect_activity(executor):
    acts = TransformActivities(executor)
    out = await ActivityEnvironment().run(acts.inspect_python_module, {"source": PHONE_MODULE})
    assert out["ok"] and out["functions"][0]["name"] == "normalize_phone"


# BL-005: $crypto needs a data key and runs only in the orchestrator's
# CallEndpoint activity. The orchestrator never sends it to this tier; if it
# ever arrives, it is refused instead of being rendered (which would resolve
# the spec's $from to the plaintext).
CRYPTO_STEP = {"$crypto": {"op": "tokenize", "keyRef": "mrn-vault"}}
CRYPTO_NODE = {"$crypto": {"op": "encrypt", "keyRef": "pii", "$from": "aadhaar"}}
CRYPTO_ROW = {"aadhaar": "1234-5678-9012", "mrn": " m-1 "}


def test_crypto_pipeline_step_is_refused():
    node = {"$from": "mrn", "$steps": [{"fn": "builtin.trim"}, CRYPTO_STEP]}
    with pytest.raises(pipelines.StepError, match="only in the orchestrator"):
        pipelines.run_pipeline(node, CRYPTO_ROW, {})
    trace = pipelines.trace_pipeline(node, CRYPTO_ROW, {})
    assert trace["steps"][0] == {"value": "m-1"}
    assert "only in the orchestrator" in trace["error"]


@pytest.mark.parametrize(
    "render",
    [
        lambda p: transforms.render_py_expressions(p, CRYPTO_ROW),
        lambda p: transforms.build_payload(CRYPTO_ROW, {"mapping": {"payload": p}}),
    ],
)
def test_crypto_value_is_refused_not_rendered(render):
    with pytest.raises(ValueError, match="only in the orchestrator"):
        render({"aadhaar": CRYPTO_NODE})


def test_crypto_in_preview_is_reported_without_the_plaintext():
    out = transforms.preview_py_expressions(
        {"mrn": {"$value": " m-1 ", "$steps": [CRYPTO_STEP]}}, CRYPTO_ROW
    )
    assert out["payload"]["mrn"] is None
    assert "only in the orchestrator" in out["errors"][0]["error"]
    assert "1234" not in json.dumps(out)
