"""Pydantic models matching the shared rule-template JSON Schema."""
from __future__ import annotations

from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator


class SourceField(BaseModel):
    model_config = ConfigDict(extra="forbid")
    name: str
    type: Literal["string", "integer", "number", "boolean", "datetime", "object"]


class Source(BaseModel):
    model_config = ConfigDict(extra="forbid")
    type: Literal["csv", "json", "xml", "salesforce", "watched_prefix"]
    schema_: list[SourceField] | None = Field(default=None, alias="schema")
    options: dict[str, Any] | None = None
    connectorId: int | None = None


class PreprocessStep(BaseModel):
    model_config = ConfigDict(extra="forbid")
    id: str
    field: str
    fn: str
    args: dict[str, Any] | None = None
    code: str | None = None


class Auth(BaseModel):
    """Destination auth. For oauth2_client, secretRef names the client secret
    and tokenUrl/clientId (required) configure the client-credentials grant."""

    type: Literal["bearer", "basic", "api_key", "oauth2_client"]
    secretRef: str | None = None
    headerName: str | None = None
    tokenUrl: str | None = None
    clientId: str | None = None
    scope: str | None = None
    audience: str | None = None
    clientAuth: Literal["basic", "post"] | None = None

    @model_validator(mode="after")
    def _oauth2_fields(self) -> "Auth":
        if self.type == "oauth2_client":
            missing = [f for f in ("tokenUrl", "clientId", "secretRef") if not getattr(self, f)]
            if missing:
                raise ValueError(f"oauth2_client requires {', '.join(missing)}")
        return self


class Quota(BaseModel):
    """Request rate a destination account allows across all workers."""

    model_config = ConfigDict(extra="forbid")
    key: str | None = Field(default=None, pattern=r"^[A-Za-z0-9_.:-]{1,128}$")
    requestsPerSecond: float | None = Field(default=None, gt=0, le=100000)
    burst: int | None = Field(default=None, ge=1, le=100000)


class Execution(BaseModel):
    """Row scheduling: independent rows may run up to maxParallelRows at once."""

    model_config = ConfigDict(extra="forbid")
    rows: Literal["sequential", "independent"] | None = None
    maxParallelRows: int | None = Field(default=None, ge=1, le=64)


class Destination(BaseModel):
    model_config = ConfigDict(extra="forbid")
    type: Literal["http"]
    method: Literal["GET", "POST", "PUT", "PATCH", "DELETE"]
    # Plain str (not HttpUrl): URLs may contain {placeholder} path templating.
    url: str
    pathParams: dict[str, Any] | None = None
    queryParams: dict[str, Any] | None = None
    headers: dict[str, Any] | None = None
    auth: Auth | None = None
    idempotencyKey: Any | None = None
    idempotencyHeader: str | None = None
    quota: Quota | None = None


class Retry(BaseModel):
    model_config = ConfigDict(extra="forbid")
    maxAttempts: int | None = Field(default=None, ge=1, le=20)
    backoff: Literal["exponential", "fixed"] | None = None
    initialIntervalMs: int | None = Field(default=None, ge=10)


class Mapping(BaseModel):
    model_config = ConfigDict(extra="forbid")
    payload: dict[str, Any]


class Step(BaseModel):
    """One HTTP call in a multi-step chain."""

    model_config = ConfigDict(extra="forbid")
    name: str = Field(pattern=r"^[A-Za-z_][A-Za-z0-9_]*$")
    description: str | None = None
    mapping: Mapping | None = None
    destination: Destination
    onFailure: Literal["stop", "continue"] | None = None


class ExportColumn(BaseModel):
    model_config = ConfigDict(extra="forbid", populate_by_name=True)
    name: str
    from_field: str | None = Field(default=None, alias="$from")
    from_response: str | None = Field(default=None, alias="$fromResponse")
    path: str | None = None


class ExportSpec(BaseModel):
    model_config = ConfigDict(extra="forbid")
    columns: list[ExportColumn] | None = None


class ReconcileCompare(BaseModel):
    """One field the read-back must carry."""

    model_config = ConfigDict(extra="forbid")
    path: str = Field(min_length=1, pattern=r"^\$")
    expect: Any


class ReconcileVerify(BaseModel):
    """Read-only request rendered like a destination (ADR 0006)."""

    model_config = ConfigDict(extra="forbid")
    method: Literal["GET", "HEAD"] | None = None
    url: str
    pathParams: dict[str, Any] | None = None
    queryParams: dict[str, Any] | None = None
    headers: dict[str, Any] | None = None
    foundPath: str | None = Field(default=None, min_length=1, pattern=r"^\$")
    compare: list[ReconcileCompare] | None = Field(default=None, max_length=32)
    ratePerSecond: float | None = Field(default=None, gt=0, le=50)


class Reconciliation(BaseModel):
    """Identifies destination records and optionally verifies them."""

    model_config = ConfigDict(extra="forbid")
    step: str | None = Field(default=None, pattern=r"^[A-Za-z_][A-Za-z0-9_]*$")
    idPath: str | None = Field(default=None, min_length=1, pattern=r"^\$")
    verify: ReconcileVerify | None = None


class RuleTemplate(BaseModel):
    model_config = ConfigDict(extra="forbid")
    id: str
    version: int = Field(ge=1)
    name: str
    source: Source
    preprocess: list[PreprocessStep]
    # Exactly one of (mapping + destination) or steps -- enforced below.
    mapping: Mapping | None = None
    destination: Destination | None = None
    steps: list[Step] | None = Field(default=None, min_length=1, max_length=10)
    retry: Retry | None = None
    concurrency: int | None = Field(default=None, ge=1, le=512)
    execution: Execution | None = None
    export: ExportSpec | None = None
    reconciliation: Reconciliation | None = None

    @model_validator(mode="after")
    def _one_shape(self) -> RuleTemplate:
        has_single = self.mapping is not None and self.destination is not None
        has_steps = self.steps is not None
        if has_single == has_steps:
            raise ValueError(
                "template must have either mapping+destination or steps, not both/neither"
            )
        return self

    def execution_steps(self) -> list[Step]:
        """Normalize either template shape into an ordered step list."""
        if self.steps is not None:
            return self.steps
        assert self.mapping is not None and self.destination is not None
        return [Step(name="main", mapping=self.mapping, destination=self.destination)]
