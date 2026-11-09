# Migration plans

A **plan** is a coordinator's dependency tree for a migration, designed before any file exists. Files arrive later and run against the plan's **steps**; each is held until the steps it depends on have completed.

## Concepts

| Term | Meaning |
|---|---|
| Plan | Named, versioned tree of steps (`plans`). A draft is edited in place; publishing freezes it; revising a published plan creates the next version. Runs pin the version they ran under. A plan belongs to one **campaign**, fixed when it is created and kept by every revision, and records the installation **environment** (ADR 0007). |
| Step | One part of the migration, e.g. `accounts` (`plan_steps`): `depends_on`, optional default template, optional file name pattern, completion rule, and a **dependency version** (default `1`): the version of the output the step provides to the steps that wait for it. |
| Completion rule | When a run of the step counts as complete for its dependents. `strict`: every record succeeded. `max_failed_pct`: failed + unresolved records are at most N% of records read. A run that was cancelled, errored, read nothing or did not attempt every record never passes. |
| Plan run | One file bound to one step (`plan_runs`), always in the plan's campaign and the installation's environment: `waiting → running → completed | failed | cancelled`. A waiting run is **blocked** when a prerequisite's latest run failed its rule; it still starts automatically if that prerequisite later completes. |
| Intake | An archive (`.tar.gz`/`.zip`) received for a plan (`plan_intakes`), unpacked and fanned out into runs. |

A step is **completed** for a waiting run once some run of it met its rule **in the same campaign and environment, at the dependency version the waiting run's plan version requires** (any version of the plan counts as long as the step's dependency version matches) **and that completion's evidence still qualifies** (P4, ADR 0008). Later re-runs do not undo that; a reconciliation that finds discrepancies in the run's job, or a coordinator reopening the completion on the Dependencies page, does — waiting runs become blocked and runs that already started on it are marked affected. Bumping a step's dependency version in a revision means runs under the new version wait for a fresh completion; the waiting reason says, e.g., "waiting for accounts version 2 (completed only at version 1)". Production cannot inherit UAT completion: each installation has its own database and environment, and the gate filters on it as well.

## Prerequisites from other packages and plans (P4)

A step may also **require** dependency keys that other packages or plans of the campaign provide (`requires: [{key, version}]`, "Requires from other packages or plans" in the editor), e.g. `customers@1` from a customer package. A file for the step starts only once each has a **qualified completion** in the same campaign and environment:

- The plan's **completion policy** decides what qualifies: *a successful execution* (default) or *a successful execution with a clean reconciliation*. It applies to the plan's own step dependencies too, and to packages whose manifest v2 names the plan. It is fixed when the version is published.
- Partial executions (a tolerance rule passed with failed or unresolved records), failed, cancelled and unresolved executions never satisfy another package or plan.
- Re-runs of one provider supersede each other (the latest counts). Two different providers of the same key and version are ambiguous: the run is blocked until a coordinator reopens the completions that must not count.
- The run records which completion (job and evidence revision) it started on. If that evidence is later withdrawn, the run is marked **affected**; nothing at the destination is undone, a person investigates and records what they found.
- Publishing refuses a version whose requirements form a loop with other published plans or in-flight packages.

The **Dependencies** page (coordinator workspace) shows the whole campaign as a graph and a table; the plan page's **Prerequisites** tab shows this version's requirements and the evidence each run started on.

## How files arrive

- **Single file** (CSV, JSON / JSON Lines, XML) — `POST /plans/:id/runs {source_ref, step_key, rule_template_id?}`. The template defaults to the step's. A file whose format differs from the template's source type is refused at submit.
- **Archive** — `POST /plans/:id/runs {source_ref, overrides?}`. The archive's `manifest.json` (version 1 or 2, see `api.md`) names a template per file (`templateKey`, or v2 `template.key` with a pinned `version` and optional `digest`; the pin binds that exact published version unless an override or step default replaces the template). A v2 manifest's `plan` reference must name the plan key and version the archive was submitted to; v2 `requires` that no file in the archive provides are left to the plan's step dependencies. Each file is bound to a step by: an override, else a step whose key equals the manifest stage id, else the step file patterns. The template is: override, else manifest, else step default. Files that cannot be bound are recorded as failed runs saying why.
- **Watched folder** — a schedule created with `plan_id` routes arrivals: archives become intakes; files matching a step pattern become runs; other files keep the schedule's single-template behaviour. Each object version is routed once.

Manifest `dependsOn` (v1) and `requires`/`provides` edges (v2) are ignored for plan archives: the plan's dependencies govern order.

## Execution

- `PlanRunWorkflow` (orchestrator) re-checks the run's prerequisites every 15 s (`CheckPlanRunGate`, scoped by campaign, environment and dependency version, recording the waiting/blocked reason), then creates and runs an ordinary migration job (`StartPlanRunJob`, child `MigrationWorkflow`), then applies the step's rule to the job's persisted totals (`FinalizePlanRun`). It continues as new every 400 polls.
- `PlanArchiveWorkflow` unpacks (`StagePlanArchive`, sharing the batch unpack and verification path), binds files (`CreatePlanIntakeRuns`) and starts a detached `PlanRunWorkflow` per file.
- Cancelling a waiting run (`POST /plan-runs/:id/cancel`) records it cancelled immediately; cancelling a running one cancels its job.

Rule logic, gate decisions and pattern matching are pure functions in `apps/orchestrator-go/internal/plan`.

## UI

- **Plans** (`/plans`): list with progress. **Design a plan** (`/plans/new`): canvas plus step forms (name, default template, file pattern, completion rule, waits-for). Positions are saved with the plan.
- **Plan page** (`/plans/:id`): live graph — pending (no file yet), waiting, blocked, running, completed, failed, cancelled — a **Run a file** panel (archives are read in the browser to preview and adjust the file → step/template mapping before upload), the runs list with reasons, and archives received. The header shows the plan's campaign, environment and `plan_key` (what a manifest v2 `plan` reference names).
- The top bar's campaign selector scopes the Plans list; a new plan is created in the selected campaign (the default campaign under "All campaigns"). The plan editor has a **Dependency version** field per step.
- Schedule creation offers **Route files into a plan**.

## Not yet

- A step completes on its first passing run; there is no "expect N files" rule.
- A plan cannot be reused in another campaign; copy it instead.
- A package stage waits at most an hour for a prerequisite from another package before failing; resubmit it once the prerequisite is complete. (Plan runs wait indefinitely.)
- Scheduled watched-folder runs record their plan's campaign; schedules themselves have no campaign.
- JSON files must be an array of records or JSON Lines; records nested under a key (`{"data": [...]}`) are not yet supported. XML records are found by element name (`source.options.recordTag`, default `record`).
- There is no reconciler for plan runs whose workflow was lost; the job reconciler still settles their jobs.
