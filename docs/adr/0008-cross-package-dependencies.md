# ADR 0008: Cross-package dependencies, completion evidence and atomic gating

- Status: accepted (P4); implemented-unverified (no live-stack run).
- Date: 2026-11-02
- Builds on: [ADR 0006](0006-reconciliation-and-exceptions.md) (published
  reconciliation revisions), [ADR 0007](0007-campaigns-environments-manifest-v2.md)
  (campaign + environment scope, manifest v2, dependency versions).

## Context

P1 resolved a manifest v2 `requires` only to a provider inside the same
package and refused anything else; plan steps waited only for steps of the
same plan. The product plan requires that a requirement may also be
satisfied by a *qualified historical completion* in the same campaign and
environment, that the evidence chosen is persisted, that two concurrent
submissions cannot both pass a gate on evidence that is being withdrawn,
and that withdrawn evidence blocks work that has not started while marking
started work for investigation — without pretending destination effects can
be undone.

## Decision

### Completion index

`dependency_completions` (migration 0031) has one row per execution that
provided a dependency key at a version, in the campaign and environment it
ran in. Rows are written only by database triggers from canonical outcomes:

| Event | Effect |
|---|---|
| batch stage becomes `succeeded` | one row per `provides` of the stage (provider `package:<packageKey>/<file id>`) |
| plan run becomes `completed` | one row for the step at the dependency version of the run's plan version (provider `plan:<plan_key>/<step_key>`) |
| stage/run leaves success, or a stage's job leaves `succeeded` | `execution_status = outcome_changed`, invalidated |
| it returns to success | restored (unless reopened or contradicted by reconciliation) |
| the job's *published* reconciliation completes `discrepancies` | invalidated |
| a later published reconciliation completes `clean` | restored, `reconciliation_status = clean` |
| a coordinator reopens it (`POST /dependencies/completions/{id}/reopen`) | `execution_status = reopened`, invalidated, never restored automatically |

Every change of evidence increments `evidence_revision`. A reconciliation
that could not finish (`failed`, `stale`) is not evidence either way.
Executions completed before the migration are backfilled.

### Completion policy (what "qualified" means)

A completion qualifies when it is not invalidated, its execution status is
`succeeded`, and:

- **clean**: every record succeeded (a succeeded job). A plan run that met a
  tolerance rule (`max_failed_pct`) with failed or unresolved records is
  *partial*: it satisfies the steps of its own plan — the rule the
  coordinator declared — but never a requirement from another package or
  plan. Partial, cancelled, unresolved and failed executions therefore never
  qualify across packages; failed and cancelled ones never enter the index.
- **policy**: each plan has `completion_policy` — `execution` (default) or
  `reconciled`, which additionally requires the provider job's published
  reconciliation to be `clean`. Runs of the plan and packages that name the
  plan (manifest v2 `plan`) are gated by it; a standalone package uses
  `execution`. The policy is frozen with the published plan version.

### Selection rule (multiple providers)

`dependency_resolve(org, campaign, environment, key, version, policy,
provider?)` decides one requirement:

1. Among qualified completions, if they all come from **one provider key**,
   the **latest** (`completed_at`, then id) is selected: re-runs of the same
   package file or plan step supersede each other.
2. If qualified completions come from **more than one provider key** the
   requirement is **ambiguous**: nothing is chosen, the dependent is blocked,
   and the reason names every candidate with its job and completion time. A
   coordinator reopens ("retires") the completions that must not count.
3. Otherwise it explains why not: `invalidated` (completions exist but none
   qualifies — blocked), `awaiting_reconciliation` (waits),
   `version_mismatch` (only other versions complete — waits), `missing`
   (waits).

A provider in the same package, or a step of the same plan, is resolved with
the provider restricted to that sibling, so an unrelated old file of the same
name or template never satisfies it.

### Evidence identity and atomic gating

`dependency_claims` records, per dependent (batch stage or plan run) and
requirement, the completion id, provider job, evidence revision, policy and
whether it came from the package/plan itself or from history. The claim is
the dispatch intent for the dependency gate:

- Plan runs: `StartPlanRunJob` claims and creates the job **in one
  transaction**. If the claim refuses (the gate check was stale) nothing is
  created and the workflow keeps waiting with the reason.
- Package stages: `ClaimStagePrerequisites` (BatchWorkflow, version-gated
  `batch-cross-package-gate`) claims before `StartBatchStageJob`. A stage
  waits while unsatisfied (`BatchGateMaxPolls` × 15 s, one hour by default)
  and then fails with the last reason; the package's failure policy applies.

The claim transaction share-locks every candidate completion, resolves,
then re-locks the selected completion and re-checks its revision and
qualification before writing (this covers completions committed after the
first lock). An invalidation is an `UPDATE` of the completion, which waits
for those share locks. Hence:

- invalidation first → the claim sees the withdrawn evidence and refuses;
- claim first → the invalidation's trigger marks the committed claim
  `affected`.

Concurrent submissions of the same dependent serialize on the dependent's
row (`FOR UPDATE`) and on unique claim and job identities, so one evidence
set and one job result. Concurrent submissions of different dependents may
all pass a gate whose evidence is valid — the gate is a prerequisite, not a
mutual exclusion — but none can pass on evidence withdrawn before it
committed.

### Invalidation semantics

When evidence is withdrawn:

- dependents that have **not claimed** it are blocked (the resolver reports
  the reason; plan runs show `blocked`, package stages wait and then fail);
- dependents that **claimed** it are marked `affected` with the reason. For
  a package stage whose job was not yet created, `StartBatchStageJob`
  (which locks the claims) refuses with `PrerequisiteWithdrawn` and the
  claim becomes `released`: it never started;
- an affected dependent's destination effects are **not** undone. A person
  investigates and records what they found
  (`POST /dependencies/claims/{id}/acknowledge` → `acknowledged`). Restoring
  the evidence later does not clear `affected`.

### Cycles and version mismatch

- In-package and in-plan cycles are refused as before.
- At package admission (`MaterializeBatchStages`) and plan publication
  (`POST /plans/{id}/publish`), the new work is checked together with the
  campaign's in-flight packages and latest published plans. A loop through
  the new work in which no requirement is already met by a qualified
  completion is refused (`cross-package dependency cycle: …`, each hop
  named). In-package and in-plan edges are bound to their sibling, so
  another provider of the same key cannot create a false loop.
- A package requirement whose key the campaign provides (by a completion,
  an in-flight package or a published plan) only at other versions is
  refused at admission (`version mismatch: …`). A plan may be published
  ahead of its providers; its runs wait with the version reason. A
  completion at another version never satisfies a requirement.

### Graph versions

A published plan version is frozen in the database: inserting, updating or
deleting its steps, changing its completion policy, or returning it to draft
raises an error (`plan_steps_frozen`, `plans_frozen_policy`). A coordinator
edit revises the plan into a new version (existing API); every run keeps the
`plan_id` it was submitted to and claims the prerequisites of that version.
Release activation writes a new plan version as a draft and then publishes
it. A package's binding (`batches.binding_json`, stage `requires`/`provides`)
was already frozen at admission (ADR 0007).

## Consequences

- New endpoints: `GET /dependencies`, `GET /dependencies/node`,
  `POST /dependencies/completions/{id}/reopen`,
  `POST /dependencies/claims/{id}/acknowledge`; `GET /batches/{id}` gains
  `prerequisites`; plans gain `completion_policy`, step `requires`,
  `requirements` and `claims`. See `api.md`.
- Manifest v2 packages may now require keys no file provides; they were
  refused before.
- Release bundles carry step `requires` and a plan's `completionPolicy`
  only when present, so existing bundle digests are unchanged.
- A batch workflow holds its stage state in memory, so a package stage
  waits at most `BatchGateMaxPolls` × 15 s for prerequisites; plan runs wait
  indefinitely (continue-as-new).
- Not covered: a live-stack (Temporal + workers) run of the gate; automatic
  re-dispatch of a package stage that failed while waiting (resubmit the
  package); reopening by row-level exception workflows; executive roll-ups of
  affected dependents.
