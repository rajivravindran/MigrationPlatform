"""Pydantic models matching the shared rule-template JSON Schema."""
from __future__ import annotations

from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator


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
    """Destination authentication. ``secretRef`` names an organization secret;
    for ``oauth2_client`` it holds the client secret used at ``tokenUrl``."""

    model_config = ConfigDict(extra="forbid")
    type: Literal["bearer", "basic", "api_key", "oauth2_client"]
    secretRef: str | None = Field(default=None, pattern=r"^[A-Za-z0-9_.-]{1,128}$")
    headerName: str | None = None
    tokenUrl: str | None = None
    clientId: str | None = None
    scope: str | None = None
    audience: str | None = None
    clientAuth: Literal["basic", "post"] | None = None

    @model_validator(mode="after")
    def _oauth2_fields(self) -> Auth:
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
    # ADR 0003 delivery policy; its shape is enforced by the JSON Schema, the
    # API and the orchestrator, which are the only readers.
    delivery: dict[str, Any] | None = None


class Retry(BaseModel):
    model_config = ConfigDict(extra="forbid")
    maxAttempts: int | None = Field(default=None, ge=1, le=20)
    backoff: Literal["exponential", "fixed"] | None = None
    initialIntervalMs: int | None = Field(default=None, ge=10)


class LibraryRef(BaseModel):
    """A function of a versioned Python library module."""

    model_config = ConfigDict(extra="forbid")
    module: str = Field(pattern=r"^[A-Za-z][A-Za-z0-9_]{0,63}$")
    version: str = Field(pattern=r"^[0-9]+(\.[0-9]+){0,2}$")
    function: str = Field(pattern=r"^[A-Za-z][A-Za-z0-9_]{0,63}$")


class FieldStep(BaseModel):
    """One transformation in a field pipeline: a built-in, an inline Python
    snippet (``fn: "python"`` with ``code``) or a library function."""

    model_config = ConfigDict(extra="forbid")
    fn: str | None = Field(default=None, pattern=r"^(python|builtin\.[a-z_]+)$")
    lib: LibraryRef | None = None
    args: dict[str, Any] | None = None
    code: str | None = None

    @model_validator(mode="after")
    def _one_kind(self) -> FieldStep:
        if (self.fn is None) == (self.lib is None):
            raise ValueError("a step has exactly one of fn or lib")
        if self.fn == "python" and not self.code:
            raise ValueError('fn "python" requires code')
        if self.code is not None and self.fn != "python":
            raise ValueError('code is only used with fn "python"')
        return self


ENTITY_PATTERN = r"^[A-Za-z][A-Za-z0-9_.-]{0,63}$"


def _check_key(key: Any) -> Any:
    """A business key comes from the source row: a field, a literal or a list of these."""
    parts = key if isinstance(key, list) else [key]
    if isinstance(key, list) and not 1 <= len(key) <= 5:
        raise ValueError("a composite key lists 1 to 5 parts")
    for part in parts:
        if isinstance(part, str) and part:
            continue
        if isinstance(part, dict) and len(part) == 1:
            value = part.get("$from", part.get("$literal"))
            if isinstance(value, str) and value:
                continue
        raise ValueError("a key part is a field ({'$from': ...}) or a literal")
    return key


class LookupBody(BaseModel):
    """``{"$lookup": {...}}``: a record another row or job migrated (ADR 0009).

    The Go orchestrator resolves it before the payload reaches this worker."""

    model_config = ConfigDict(extra="forbid")
    entity: str = Field(pattern=ENTITY_PATTERN)
    key: Any
    field: Literal["id", "receipt"] | None = None
    path: str | None = Field(default=None, pattern=r"^\$")
    optional: bool | None = None

    @field_validator("key")
    @classmethod
    def _key(cls, key: Any) -> Any:
        return _check_key(key)

    @model_validator(mode="after")
    def _path_needs_receipt(self) -> LookupBody:
        if self.path is not None and self.field != "receipt":
            raise ValueError('path is only used with field "receipt"')
        return self


class Identity(BaseModel):
    """The records a template creates, by entity and source business key."""

    model_config = ConfigDict(extra="forbid")
    entity: str = Field(pattern=ENTITY_PATTERN)
    key: Any
    step: str | None = Field(default=None, pattern=r"^[A-Za-z_][A-Za-z0-9_]*$")
    idPath: str | None = Field(default=None, min_length=1, pattern=r"^\$")
    onDuplicate: Literal["fail", "first_wins", "latest_wins"] | None = None

    @field_validator("key")
    @classmethod
    def _key(cls, key: Any) -> Any:
        return _check_key(key)


class FieldPipeline(BaseModel):
    """A mapping value transformed by ordered steps (``$steps``)."""

    model_config = ConfigDict(extra="forbid", populate_by_name=True)
    from_: str | list[str] | None = Field(default=None, alias="$from")
    from_response: str | None = Field(default=None, alias="$fromResponse", min_length=1)
    path: str | None = Field(default=None, pattern=r"^\$")
    lookup: LookupBody | None = Field(default=None, alias="$lookup")
    steps: list[FieldStep] = Field(alias="$steps", max_length=20)

    @model_validator(mode="after")
    def _one_input(self) -> FieldPipeline:
        if isinstance(self.from_, list) and not (
            1 <= len(self.from_) <= 10 and all(isinstance(f, str) and f for f in self.from_)
        ):
            raise ValueError("$from lists 1 to 10 field names")
        if isinstance(self.from_, str) and not self.from_:
            raise ValueError("$from must name a field")
        if sum(x is not None for x in (self.from_, self.from_response, self.lookup)) > 1:
            raise ValueError("use one of $from, $fromResponse or $lookup as the input")
        if (self.from_response is None) != (self.path is None):
            raise ValueError("$fromResponse and path go together")
        return self


def validate_pipelines(node: Any) -> None:
    """Validate every ``$steps`` node in a payload (``$literal`` values are data)."""
    if isinstance(node, dict):
        if "$steps" in node:
            FieldPipeline.model_validate(node)
            return
        if "$literal" in node:
            return
        if "$lookup" in node:
            if set(node) != {"$lookup"}:
                raise ValueError("a $lookup value has no other keys")
            LookupBody.model_validate(node["$lookup"])
            return
        for v in node.values():
            validate_pipelines(v)
    elif isinstance(node, list):
        for v in node:
            validate_pipelines(v)


class Mapping(BaseModel):
    model_config = ConfigDict(extra="forbid")
    payload: dict[str, Any]

    @field_validator("payload")
    @classmethod
    def _pipelines(cls, payload: dict[str, Any]) -> dict[str, Any]:
        validate_pipelines(payload)
        return payload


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
    identity: Identity | None = None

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
