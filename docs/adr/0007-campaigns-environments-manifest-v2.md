# ADR 0007: Campaigns, installation environment and manifest v2

- Status: accepted (P1); implemented-unverified. Check the ADR number at merge
  (0006 is used by the P6 workstream).
- Date: 2026-10-22

## Context

The product plan's confirmed decisions scope dependency completion to
**campaign + environment + dependency version**, make Development, UAT and
Production separate installations, and require a manifest v2 whose bindings
are resolved once at admission. Before this change no execution recorded a
campaign or environment, plan-step completion counted any run of the step in
any context, and archives only understood the v1 manifest.

## Decision

**Environment.** One database belongs to one installation, so the
environment is an installation fact, not a per-request value. The API reads
`INSTALLATION_ENVIRONMENT` (development | uat | production; `dev`/`prod`
accepted) and records it in the singleton `installation` table at startup.
Without a configured value an existing record is kept and a new installation
defaults to development (with a warning). A configured value that disagrees
with the record stops the API: a database's executions cannot be relabelled.
A `BEFORE INSERT` trigger stamps `environment` on jobs, batches, plans, plan
runs and plan intakes from that row, overriding whatever the inserting code
supplied, so neither the orchestrator nor an archive can claim another
environment. Rows written before the environment was recorded are backfilled
at startup: every row in this database was executed by this installation.

**Campaign.** `campaigns` are organization-scoped and named, with a stable
`campaign_key`. Each organization has exactly one default campaign (created on
first use by `org_default_campaign(org)`); all existing executions were
backfilled into it, and submissions that name no campaign use it. Jobs,
batches, plans, plan runs and plan intakes carry a `NOT NULL campaign_id` with
a composite foreign key `(campaign_id, org_id)`, so a row can never reference
another organization's campaign. Triggers keep scope consistent without
relying on every insert site: a job with a `batch_id` takes the batch's
campaign; plan runs and intakes always take their plan's; anything else
without a campaign gets the default. Campaign and (once set) environment are
immutable (`guard_execution_scope`). A plan's campaign is fixed at creation and
copied to every revision; its runs cannot be submitted to another campaign.

**Dependency version.** `plan_steps.dependency_version` (default `1`) is the
version of the output a step provides. `CheckPlanRunGate` counts a
prerequisite complete only for runs of the same plan key, in the waiting run's
campaign and environment, whose step declared the dependency version that the
waiting run's (immutable, published) plan version requires. A completion at
another version keeps the run waiting with a reason naming the versions.

**Manifest v2 and the pinned package.** `batch.ParsePackage` dispatches on
`version`: 1 goes through the unchanged v1 parser, 2 through `ParseManifestV2`
(`packageKey`, optional `plan {key, version}`, `files[]` with `id`, `path`,
`sha256`, `template {key, version, digest?}`, `requires`, `provides`,
`onFailure`); any other version is rejected. Both translate to one internal
`batch.Package`. v1 keeps its semantics exactly (array order without
`dependsOn`, DAG with it). v2 `requires` resolve to the single in-package file
providing the same key and version; duplicate providers are ambiguous and
rejected, a provider at another version is a mismatch, cycles are rejected.
Requirements nothing in the package provides are refused for standalone
packages (cross-package gating is P4) and left to the plan's step
dependencies for plan archives. At unpack every named file must exist and v2
digests must match; the verified digest is recorded for v1 files too.
Duplicate archive entries are now rejected for every manifest version.

At admission (`MaterializeBatchStages`) the v2 template pin binds that exact
published version, a supplied template digest must match, a v2 plan reference
must be a published plan version in the batch's campaign, and the whole
binding — campaign, environment, plan, and per file the content digest,
template id/version/digest, dependency keys and edges — is written once to
`batches.binding_json`. A redelivery keeps the first binding and refuses
different content. The template digest is provisional: sha256 of the stored
definition's canonical `jsonb` text (published versions are immutable), until
P3 release bundles define a portable release digest.

## Consequences

- Existing endpoints and ids are unchanged; `campaign_id` is an optional
  request field and an additive response field. List endpoints accept
  `?campaign_id=`.
- Manifest validation failures are non-retryable (`InvalidManifest`) and
  quarantine the archive instead of retrying.
- Scheduled and watched executions record the default campaign; schedules
  have no campaign yet.
- Not covered: cross-package prerequisite gating and completion evidence
  identity (P4), reconciliation-based completion (P6), release digests (P3).
  P4 is now specified in [ADR 0008](0008-cross-package-dependencies.md):
  requirements no file provides are admitted and satisfied at dispatch.
