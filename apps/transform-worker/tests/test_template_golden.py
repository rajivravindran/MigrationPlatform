import json
from pathlib import Path

from migration_worker.template import RuleTemplate

GOLDEN = Path(__file__).parents[3] / "packages" / "rule-schema" / "fixtures" / "golden.json"


def test_golden_parses():
    data = json.loads(GOLDEN.read_text())
    template = RuleTemplate.model_validate(data)
    assert template.id == "rt_golden"
    assert template.source.type == "csv"
    assert len(template.preprocess) == 2


def test_golden_roundtrip():
    data = json.loads(GOLDEN.read_text())
    template = RuleTemplate.model_validate(data)
    again = RuleTemplate.model_validate_json(template.model_dump_json(by_alias=True))
    assert again == template


def test_golden_steps_scaling_fields():
    data = json.loads((GOLDEN.parent / "golden_steps.json").read_text())
    template = RuleTemplate.model_validate(data)
    assert template.execution is not None
    assert template.execution.rows == "independent"
    assert template.execution.maxParallelRows == 8
    quota = template.steps[0].destination.quota
    assert quota is not None and quota.key == "crm-prod" and quota.requestsPerSecond == 12.5
    again = RuleTemplate.model_validate_json(template.model_dump_json(by_alias=True))
    assert again == template


def test_golden_relationships_roundtrip():
    data = json.loads((GOLDEN.parent / "golden_relationships.json").read_text())
    template = RuleTemplate.model_validate(data)
    assert template.identity is not None
    assert template.identity.entity == "subscription" and template.identity.onDuplicate == "fail"
    pipeline = template.steps[0].mapping.payload["billingCountry"]
    assert pipeline["$lookup"]["field"] == "receipt"
    dumped = template.model_dump_json(by_alias=True, exclude_none=True)
    again = RuleTemplate.model_validate_json(dumped)
    assert again == template


def test_lookups_are_validated():
    import pytest
    from pydantic import ValidationError

    data = json.loads((GOLDEN.parent / "golden_relationships.json").read_text())
    for bad in (
        {"$lookup": {"entity": "customer", "key": {"$py": "row['id']"}}},
        {"$lookup": {"entity": "customer", "key": "x", "path": "$.a"}},
        {"$lookup": {"entity": "customer", "key": "x"}, "extra": 1},
        {"$from": "a", "$lookup": {"entity": "customer", "key": "x"}, "$steps": []},
    ):
        data["steps"][0]["mapping"]["payload"]["bad"] = bad
        with pytest.raises(ValidationError):
            RuleTemplate.model_validate(data)
    data["steps"][0]["mapping"]["payload"]["bad"] = {"x": 1}
    data["identity"]["onDuplicate"] = "random"
    with pytest.raises(ValidationError):
        RuleTemplate.model_validate(data)


def test_golden_oauth2_roundtrip():
    data = json.loads((GOLDEN.parent / "golden_oauth2.json").read_text())
    template = RuleTemplate.model_validate(data)
    auth = template.steps[0].destination.auth
    assert auth is not None and auth.type == "oauth2_client"
    assert auth.tokenUrl == "https://login.example.com/oauth/token"
    assert auth.clientId == "migration-platform" and auth.clientAuth == "post"
    again = RuleTemplate.model_validate_json(template.model_dump_json(by_alias=True))
    assert again == template


def test_oauth2_requires_token_url_and_client_id():
    import pytest
    from pydantic import ValidationError

    data = json.loads((GOLDEN.parent / "golden_oauth2.json").read_text())
    del data["steps"][0]["destination"]["auth"]["tokenUrl"]
    with pytest.raises(ValidationError, match="tokenUrl"):
        RuleTemplate.model_validate(data)
