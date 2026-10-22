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
