# Defect log

Defects found while using the product, for example during hands-on testing.
New feature ideas belong in [BACKLOG.md](BACKLOG.md); this file is for things
that are broken, missing from an expected flow or confusing enough to stop a
user.

**Status legend:** `open` · `in progress` · `fixed` · `wontfix`
**Severity:** `S1` blocks a core flow · `S2` major, has a workaround · `S3` minor

---

## Index

| ID | Title | Severity | Status | Found |
|----|-------|----------|--------|-------|
| DEF-001 | No visible way to reach Jobs; naming differs across the UI | S2 | fixed | 2026-10-24 |
| DEF-002 | Executive view offers operational actions instead of read-only status | S2 | fixed | 2026-10-24 |
| DEF-003 | Executive overview does not say what was migrated | S2 | fixed | 2026-10-24 |
| DEF-004 | "Reconciled 100%" shown when no reconciliation was run | S2 | fixed | 2026-10-24 |
| DEF-005 | "Committed rows per hour" stays empty after a short migration | S3 | fixed | 2026-10-24 |
| DEF-006 | Designer cannot add transformations (builtins or Python) | S1 | fixed | 2026-10-24 |
| DEF-007 | Sampling types phone numbers as `integer` | S3 | fixed | 2026-10-24 |
| DEF-008 | Running job shows no live progress, total, percentage or ETA | S1 | fixed | 2026-10-24 |
| DEF-009 | Default throughput is about 5 records/second (one row at a time) | S1 | fixed | 2026-10-24 |
| DEF-010 | Pages need scrolling; long lists are not paginated | S2 | fixed | 2026-10-24 |
| DEF-011 | No view of the jobs running in parallel and how they share a destination | S2 | fixed | 2026-10-24 |
| DEF-012 | One job cannot use more than one backend instance (~25 records/s ceiling) | S1 | fixed | 2026-10-24 |
| DEF-013 | No UI to set destination authentication or store its token; OAuth2 not supported | S1 | fixed | 2026-10-30 |
| DEF-014 | Saving in the designer drops destination auth, idempotency header and quota | S1 | fixed | 2026-10-30 |
| DEF-015 | Audit trail is recorded but cannot be viewed, shows no changes, and has gaps | S2 | fixed | 2026-11-02 |
| DEF-016 | No way to choose an older template version, set it active, or re-run a job | S2 | fixed | 2026-11-02 |
| DEF-017 | Field pipelines were skipped when rows ran in chunks | S1 | fixed | 2026-11-02 |
| DEF-018 | Administrator sidebar "Credentials" opens a page that does not exist (404) | S2 | fixed | 2026-11-02 |
| DEF-019 | Harness CI scenario set fails: totals check rejects the live-progress fields added by WS5/R10 | S2 | fixed | 2026-11-02 |
| DEF-020 | Upload auto-match ignores the active template version (runs v2 after "Make v1 active") | S2 | fixed | 2026-11-02 |
| DEF-021 | Releases page needs page scrolling at 1440×900 and 1280×800 | S3 | fixed | 2026-11-02 |
| DEF-022 | Job page shows "Succeeded" next to a stale "345 of 400 · 86%" band | S3 | fixed | 2026-11-02 |
| DEF-023 | Row chunks are cancelled and retried while waiting for destination quota; throughput collapses | S1 | fixed | 2026-11-02 |
| DEF-024 | Upload dialog rewrites a version 2 package as version 1, dropping its prerequisites | S1 | fixed | 2026-11-02 |
| DEF-025 | `docker compose up --scale orchestrator=N` fails: fixed host port | S2 | fixed | 2026-11-02 |
| DEF-026 | k6 smoke passes without running; `make smoke` runs a missing script; seed prints an unusable curl | S2 | fixed | 2026-11-02 |
| DEF-027 | Executive overview scrolls 4 px at 1280×800 (screen-reader table not clipped) | S3 | fixed | 2026-11-02 |
| DEF-028 | Playwright e2e suite fails on the current UI (ambiguous headings and links) | S2 | fixed | 2026-11-02 |
| DEF-029 | Two orchestrator replicas exhaust Postgres connections; the job fails | S1 | fixed (Compose); open (Helm sizing) | 2026-11-02 |
| DEF-030 | A transient database error marks rows failed and fails the whole job | S2 | open | 2026-11-02 |
| DEF-031 | Adding orchestrator replicas does not make one job faster (~140 rows/s) | S2 | open | 2026-11-02 |
| DEF-032 | Jobs status chip counts queued jobs as "Running" | S3 | open | 2026-11-02 |
| DEF-033 | Settings → Notifications scrolls once there are several channels (screen-reader legend not clipped) | S3 | fixed | 2026-11-02 |
| DEF-034 | Restore runbook: the database swap is refused while the Postgres exporter is connected; object storage and Compose not covered | S3 | fixed | 2026-11-02 |
| DEF-035 | A finished job from before the upgrade says "total not known yet" | S3 | open | 2026-11-02 |
| DEF-036 | Uploads over 2 MB fail ("Error parsing multipart/form-data request") | S1 | fixed | 2026-11-02 |
| DEF-037 | The install.md quick start installs the 13 August 2026 build from Docker Hub | S1 | open (needs an image push) | 2026-11-02 |
| DEF-038 | Edit & retry preview shows the pipeline JSON and untransformed values | S3 | open | 2026-11-02 |
| DEF-039 | A quota wait that times out marks rows failed instead of retrying | S2 | open | 2026-11-02 |
| DEF-040 | Provisioned Grafana dashboards query metrics that are not exported | S2 | open | 2026-11-02 |
| DEF-041 | Template list and pickers stop at 100 templates | S2 | open | 2026-11-02 |
| DEF-042 | Release detail page needs page scrolling at 1440×900 | S3 | open | 2026-11-02 |
| DEF-043 | Activity hides most entries until "All campaigns" is chosen | S3 | open | 2026-11-02 |
| DEF-044 | Operator overview names an older template version by number | S3 | open | 2026-11-02 |
| DEF-045 | A job that finished in seconds shows "measuring" and no rate | S3 | open | 2026-11-02 |
| DEF-046 | The sign-in page shows the Executive sidebar and the read-only pill | S3 | open | 2026-11-02 |
| DEF-047 | Release bundle may not list a data key the template needs as a binding | S2 | open | 2026-11-02 |
| DEF-048 | Dependency graph shows "In progress" for a package waiting on a prerequisite | S3 | open | 2026-11-02 |
| DEF-049 | Python library search keeps only the first letter typed | S2 | fixed | 2026-11-04 |

---

## Items

### DEF-001 — No visible way to reach Jobs; naming differs across the UI

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (core flow blocked for a new user; reachable by URL or other labels) |
| **Found** | 2026-10-24, fresh-stack walkthrough (build template → run job) as `admin` |
| **Area** | `apps/web/lib/workspace.tsx` (`navFor`), `components/shell.tsx` (Topbar), `app/jobs/**` |

**What happens**

A user who has just built a template looks for "Jobs" to run it and finds no
tab, link or button with that name.

- The sidebar never says "Jobs". The same page (`/jobs`) is called
  **Migrations** in the operator, coordinator and executive workspaces and
  **Test runs** in the designer workspace.
- The **administrator** workspace has no link to `/jobs` at all.
- Templates are only in the designer and administrator workspaces, so the user
  who builds a template is in exactly the two workspaces where Jobs is
  renamed or missing. No single workspace covers "build a template, then run
  it".
- The top bar's link to `/jobs` is labelled **Migration details**, which reads
  as a detail view, not a list with a start action.
- Pages inside disagree with the navigation: `/jobs/new` is titled
  **Start a job** with the breadcrumb **Jobs**, while the Overview button says
  **Start a migration**.
- The same split exists for packages: the sidebar says **Packages**, the page
  at `/batches` is titled **Batches** and its empty state says "No batches
  yet".

**Expected**

One name for this concept everywhere (nav, top bar, page titles, breadcrumbs,
buttons). **Decision (product owner, 2026-10-24): the name is "Jobs"**: a
**Jobs** sidebar item in every workspace that runs or monitors work, a
**Start a job** button, and "Job #N" on detail pages. There is also a visible path to start a run from every workspace that can
create or publish templates. A published template should offer "Run this
template" directly.

**Workaround**

Switch to the operator workspace and use **Migrations**, or open
`http://localhost:3000/jobs/new` directly.

**Acceptance sketch**

1. From each workspace that shows Templates, a user reaches the start-run page
   in one click.
2. The nav label, top-bar label, page title, breadcrumb and start button use
   the same term.
3. A published template page links to the start-run page with that template
   preselected.

**Fix (2026-10-31, WS1)**

- Sidebar per workspace (`lib/workspace.tsx` `navFor`), as in the approved
  designs: operator and coordinator: Overview, Plans, **Jobs**, Exceptions,
  Packages, Schedules; designer: Overview, Templates, Python library, **Jobs**,
  Sources, Releases; executive: Overview, Campaigns (read-only progress);
  admin: Overview, Connections, Credentials, Templates, **Jobs**, Releases,
  Activity, Settings. Every workspace that shows Templates shows Jobs. The
  active item is the longest matching path (`activeNavHref`).
- Top bar: the "Operations overview / Migration details" tabs are gone;
  navigation lives only in the sidebar.
- `/batches` is titled **Packages** in its list, detail ("Package #N"),
  breadcrumbs, empty state and the legacy `Nav`; routes unchanged.
- "Start a migration" / "Upload package" buttons in WS1 pages are **Upload a
  file** and link to `/jobs?upload=1` (the Jobs page opens the dialog, WS2).
  The templates list has **Run** on published templates
  (`/jobs?upload=1&template=<id>`). Job links read "Job #N".
- `outcomeLabel` (`lib/identity.ts`) says **Completed** for a succeeded job
  instead of "Reconciled" (DEF-004 wording).

**Evidence:** `npx tsc --noEmit` and `npx next lint` clean; layout check
(Playwright, see DEF-010 note) on every WS1 page in each workspace.

---

### DEF-002 — Executive view offers operational actions instead of read-only status

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (wrong audience for actions; server still enforces roles) |
| **Found** | 2026-10-24, fresh-stack walkthrough as `admin` in the Executive workspace |
| **Area** | `apps/web/lib/workspace.tsx` (`navFor("executive")`), `app/batches/page.tsx`, `app/jobs/page.tsx`, `app/plans/page.tsx`, `app/page.tsx`, `components/shell.tsx` (`CampaignContextBar`) |

**What happens**

The Executive workspace is meant to show where the migration is heading and
its status. Instead it offers the same operational pages and buttons as the
operator workspace:

- The sidebar lists **Plans**, **Packages** and **Migrations**, which are
  operational work lists, not summaries.
- On Packages the page shows **Build package** (twice) and **View jobs**.
  Migrations shows the start-a-run button, and the top bar shows
  **New campaign**.
- Workspaces only change what is shown; none of these buttons check the
  workspace or the account's role. An `admin` in the Executive view can
  start work from it. A `viewer` account (whose only workspace is Executive)
  sees the same buttons, which then fail.

**Server side (checked in code, not yet in a live test)**

The API already refuses these actions for `viewer`: starting jobs, building
packages, creating campaigns and changing plans all call
`require_role(["admin", "editor", "operator"])`. So this is a UI and product
definition defect, not a permission hole.

**Expected**

The Executive workspace is read-only status: overall progress, totals,
reconciled vs planned, what is blocked and why, ETA and trends. It has no
create, start, retry, edit or build actions anywhere (sidebar, top bar, page
headers, empty states). Drill-down, if kept, is read-only. Separately, action
buttons in every workspace are hidden or disabled when the account's role
cannot perform them.

**Acceptance sketch**

1. In the Executive workspace, no page shows a button that changes data,
   including the top bar's **New campaign**.
2. A `viewer` account sees no action it is not allowed to take, in any
   workspace.
3. The Executive sidebar contains only status views (for example Overview and
   a read-only progress view), decided with the product owner.

**Fix (2026-10-31, WS1)**

- Every action button in WS1 pages is shown only when `useCan(action)` allows
  it; `useCan` returns false for every action in the Executive workspace and
  for roles the API would refuse. New actions in `lib/can.ts`:
  `manage_connectors`, `delete_connectors`, `manage_schedules`,
  `manage_settings`, `set_sla_targets`, `retry_notifications`.
- Top bar: **New campaign** uses `useCan("manage_campaigns")`; a **Read-only
  view** pill shows while the Executive workspace is active.
- Executive sidebar: Overview and Campaigns only (both read-only). The
  overview has no action buttons; opening a campaign only changes which
  campaign the overview shows.
- A `viewer` (Executive only) sees no create, start, retry, edit or build
  button in WS1 pages, including empty states; the build-package, schedule
  and plan-editor pages explain the role instead of offering a form.

**Evidence:** code review of every `Button` in WS1 files; layout check run
as `admin` in the Executive workspace shows no action buttons.

---

### DEF-003 — Executive overview does not say what was migrated

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (the executive cannot tell what happened) |
| **Found** | 2026-10-24, after running the 8-guest CRS migration (job 1) as a standalone job |
| **Area** | `apps/web/app/page.tsx` (`ExecutiveHome`), `apps/api/src/routes/reports.rs` (`/reports/executive`) |

**What happens**

After one successful migration, the Executive overview shows only anonymous
totals (Planned 8, Processed 8, Reconciled 100%, Unresolved 0) and an empty
**Packages** card. Nothing says *what* was migrated:

- no migration name, template or business object (for example "CRS guests and
  reservations");
- no source (file name), destination system or campaign;
- no when (started, finished, duration) or who started it;
- no per-migration status list, so with several migrations the totals cannot
  be traced to any of them.

The only list on the page is **Packages**, so standalone migrations (the
common case in this walkthrough) are invisible apart from the totals.

**Expected**

The overview answers "what has been migrated, to where, and how did it go?"
at a glance: a read-only list (or summary per campaign / business object) of
recent and active migrations with name, destination, records planned vs
processed vs failed, status, and finish time. It includes standalone migrations,
not only packages. Totals are traceable to that list. Keep it read-only
(DEF-002).

**Acceptance sketch**

1. After the CRS walkthrough, the overview names the migration, its
   destination, 8/8 records, its status and when it finished.
2. With two migrations in different campaigns, the list and totals follow the
   campaign picker.
3. No item on the overview offers an action that changes data.

**Fix (2026-10-31, WS1)**

`GET /reports/executive` now returns `objects` (one row per business object,
i.e. template key, paged server-side with `objects_page` /
`objects_page_size`): name, source file pattern or last file, destination
host, planned, migrated %, reconciled %, status (Complete / Running /
Waiting / Scheduled / Failed / Cancelled) and finished-at or ETA; plus
`attention` (blocked or failed plan steps and packages with their reason,
records awaiting correction, stalled or at-risk jobs), `forecast` and
`throughput.daily_committed_rows` (last 7 days). `ExecutiveHome` was rebuilt
to `Executive.dc.html`: headline status, five totals with a reconciled /
migrated-not-checked bar, the paged "What is being migrated" table (rows open
`/jobs?template=<id>`), Needs attention and Records migrated per day (with a
24-hour view). It follows the campaign picker and has no action buttons.
Standalone jobs are included (grouping is by template, not package).

**Evidence:** `apps/api/tests/executive_report.rs`
`reconciled_counts_only_matched_rows_of_the_current_completed_run` asserts
the object row (name, last file, destination host, planned, percentages,
status, finished time), paging (page size 1, page 2, past the end) and
campaign scoping.

---

### DEF-004 — "Reconciled 100%" shown when no reconciliation was run

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (overstates assurance to the audience that signs off) |
| **Found** | 2026-10-24, same run; job 1 has `reconciliation_revision = 0` (never reconciled) |
| **Area** | `apps/api/src/routes/reports.rs` (`reconciled_rows`), `apps/web/app/page.tsx` |

**What happens**

The overview shows **Reconciled 100%** with "8 records in migrations that
completed clean". No reconciliation run exists for the job. The API computes
`reconciled_rows` as the processed rows of `succeeded` jobs, so "reconciled"
here means "the job finished without failures", not "the destination was
checked" (the P6 reconciliation, which has its own runs and verdicts).

**Expected**

"Reconciled" counts only records confirmed by a completed reconciliation run
(matched verdicts in the job's current run). Records from jobs that were never
reconciled appear as "not yet reconciled". If a "completed without failures"
figure is useful, it gets its own label.

**Acceptance sketch**

1. Run a migration without reconciliation: the overview shows 0% reconciled
   (or "not reconciled") and 8 processed.
2. Run reconciliation with a clean verdict: it shows 100%.
3. A reconciliation with discrepancies lowers the figure by the mismatched,
   missing or unverifiable records.

**Fix (2026-10-31, WS1)**

`rows.reconciled` counts only the `matched` rows of each job's current,
completed reconciliation run (`jobs.reconciliation_revision` > 0 and that
`reconciliation_runs` row's status `completed`, from its `counts_json`).
Jobs never reconciled contribute 0 and appear in `rows.not_yet_reconciled`;
the old figure is kept as `rows.completed_clean`. The overview labels it
"not yet reconciled" until a reconciliation runs, and succeeded jobs read
**Completed**, not "Reconciled".

**Evidence:** `reconciled_counts_only_matched_rows_of_the_current_completed_run`:
a clean job never reconciled reports 0 reconciled (0%) with 8 migrated; a
stale run does not count; a clean completed run gives 100%; a later run with
6 of 8 matched gives 75%.

---

### DEF-005 — "Committed rows per hour" stays empty after a short migration

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S3 (chart misses real work; totals are unaffected) |
| **Found** | 2026-10-24, same run: 8 rows committed within the hour, chart says "No committed rows measured in the last 24 hours" |
| **Area** | `apps/api/src/routes/reports.rs` (hourly trend query), progress sampling in the orchestrator |

**What happens**

The chart is built only from `job_progress_samples`, using the difference
between consecutive samples of the same job. Job 1 finished before any sample
was taken (the table has no rows for it), so its 8 committed rows never appear.
Even with one sample, the query drops it (`WHERE prev IS NOT NULL`). Any job
shorter than the sampling interval is invisible in the chart.

**Expected**

Every committed row appears in the hour it was committed, however short the
job. For example, take a final sample when a job finishes and treat the
job's first sample as starting from zero.

**Acceptance sketch**

1. A migration that finishes in a few seconds shows its rows in the current
   hour.
2. A long migration's rows are not double-counted.

**Fix (2026-10-31, WS1)**

The hourly (and new daily) committed-rows series treat each job's samples as
a series that starts from zero when the job started inside the window (from
its last earlier sample otherwise), keep single-sample jobs, and add a
finished job's final count at `finished_at`. A job that ended between
samples, or before the first sample, is counted; when a final sample is also
written at the finish (WS5) it adds nothing, so rows are never counted twice.
Buckets follow the viewer's time zone (`?tz=`).

**Evidence:** `committed_rows_include_one_sample_and_unsampled_jobs_without_double_counting`:
a running job with one sample (5 rows) shows 5; a job with no samples that
finished with 8 adds 8; a sampled job (3, 7, finished at 10) adds 10 and
still 10 after a final sample at the finish; a job that started 30 h ago
counts only the 40 rows committed inside the 24 h window; the daily series
has 7 days with today's total.

---

### DEF-006 — Designer cannot add transformations (builtins or Python)

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-02, WS3) |
| **Severity** | S1 (a core capability has no UI; only reachable through the API) |
| **Found** | 2026-10-24, CRS walkthrough: wanted names in capital case and dates in another format |
| **Area** | `apps/web/app/templates/[id]/page.tsx` (designer), `components/mapper/*` |

**What happens**

The engine supports transformations, documented in USER_HANDBOOK §8:

- preprocess steps: `builtin.uppercase`, `lowercase`, `trim`,
  `regex_replace`, `date_format`, `lookup`, `concat`, `coerce`, `default`,
  `substring` and others;
- sandboxed Python, both as a preprocess step (`fn: "python"`) and as a
  `$py` expression in the mapping.

The designer offers none of this. There is no control to add, edit or remove a
preprocess step or a `$py` expression, and no way to see one on the canvas.
**Advanced template JSON** is read-only. The designer keeps any `preprocess`
it loads, but a user cannot create one. The only way today is to `POST` a new
template version through the API.

**Expected**

On the canvas, a user can put a transformation between a source field and a
destination field: pick a builtin with its arguments (for example
`date_format` input/output), or write a small Python snippet with `value` and
`row` in scope. The transformation shows on the connection, and **Run
preview** shows before/after values. Errors from the Python sandbox appear in
preview and preflight (those messages already exist in
`PreflightPanel`).

**Acceptance sketch**

1. Without using the API, a designer makes `last_name` upper case and
   reformats `arrival_date` from `2026-11-14` to `14/11/2026`, and sees both
   in preview.
2. A Python transform (for example `result = value.title()`) can be added,
   edited, previewed and removed.
3. Saved versions keep the transformations; the release bundle counts them
   (already supported).

**Fix (2026-11-02, WS3)**

Each destination value is now a *field pipeline*: `{"$from": "phone",
"$steps": [...]}` where every step is a built-in (`fn: "builtin.trim"`,
`builtin.date_format` with `args`, …), inline Python (`fn: "python"`, `code`)
or a function of a versioned Python library module
(`lib: {module, version, function}` with `args` from the function's
parameters). `$from` may list several fields (a list value, for example
for `builtin.join`). The designer (`apps/web/app/templates/[id]/page.tsx`,
`components/mapper/*`) shows every field as a row — source value →
steps with the value after each step → what is sent — with **+ Step**
opening the library (built-ins and the organization's Python modules),
**Import .py file** (each `def f(value, row, …)` becomes a step; other
parameters become settings), **Write Python here** (inline `result = …`),
a Step panel with settings, the source and "tested on your sample"
before/after values, and Move earlier/later/Remove. The preview re-runs
automatically and reports per-step pass counts; sandbox errors show on the
step and in the row. Modules are stored as immutable versions
(`POST /python-modules`, migration `0023_python_library.sql`), shared across
templates (**Python library** page), carried in release bundles
(`content.pythonModules`) and restored on activation. The Go renderer
resolves the pipeline input and routes the row to the transform worker,
which runs built-ins in-process and Python in the sandbox, loading module
sources through `LoadPythonModulesWorkflow` with a checksum-verified cache.
Loading and saving a template without changes gives back the same JSON, so
auth, idempotency header and quota are kept (the designer side of DEF-014).

Verified: Rust unit and route tests (`cargo test`, `cargo test --test
python_modules -- --ignored`: upload validation, immutable versions, used-by,
pipeline validation, preview scoping, bundles carry and restore modules), Go
`go test ./...` (preview traces and `MigrationWorkflow` routing of `$steps`
to the Python tier), Python `pytest` (pipelines, library inspection, sandbox
runs with settings, module loader cache), rule-schema tests, web
`npm run test:unit` (model: pipelines, DEF-014 round trip, validation) and
`npm run lint && npm run build`; designer and library pages checked at
1440×900 and 1280×800 in light and dark with no page scroll.

---

### DEF-007 — Sampling types phone numbers as `integer`

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-02, WS3) |
| **Severity** | S3 (wrong type label; values were sent unchanged in this run) |
| **Found** | 2026-10-24, **Sample file** on `crs_guests.csv` |
| **Area** | sample-file type inference (designer **Sample file**) |

**What happens**

Sampling `crs_guests.csv` set `phone` (values like `+351912345678`) to
`integer`. Phone numbers are identifiers: a leading `+` or `0` is
significant and they are never used for arithmetic. In this run the values
still reached the destination as `"+351912345678"`, but any step that coerces
by the declared type could drop the `+` or a leading zero.

**Expected**

Values with a leading `+` or `0`, or that are long digit strings, are inferred
as `string`. The designer makes it obvious when an inferred type is a guess
and lets the user change it.

**Acceptance sketch**

1. Sampling `crs_guests.csv` types `phone` as `string`.
2. A column like `007, 012` is inferred as `string`.

**Fix (2026-11-02, WS3)**

`apps/api/src/sampling/type_infer.rs` treats a value as an identifier, and
the column as `string`, when it has a leading `+` (`+351912345678`), a
leading zero on a multi-digit value (`007`, `0912345678`) or ten or more
digits. CSV and XML values are text, so the rule applies to them; JSON
columns whose values are typed numbers (`"adults": 2`) are never identifiers
(`sampling/json.rs`). In the designer the Field panel shows the inferred
type with a hint that it is a guess and lets the user change it.

Verified: `cargo test` (`phone_numbers_and_padded_codes_are_strings`:
`+351912345678` and `007, 012` → `string`; `12, 0, -4` stays `integer`,
`0, 1` stays `boolean`), web `npm run test:unit` (`inferType`).

---

### DEF-008 — Running job shows no live progress, total, percentage or ETA

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-01, WS2) |
| **Severity** | S1 (operators cannot monitor large migrations) |
| **Found** | 2026-10-24. Reported on job 3 (8 rows, page showed 0 everywhere while running). Reproduced at scale with a 20,000-row probe job in a separate org, polled every 5 s for 400 s, then cancelled. |
| **Area** | `apps/orchestrator-go/internal/workflows/checkpoint.go` (`maxBatchSize = 500`), job totals, `apps/web/app/jobs/[id]/page.tsx` |

**What happens**

Observed on the 20,000-row probe:

| Time | `processed` | `total` |
|------|-------------|---------|
| 0–100 s | 0 | 0 |
| 110 s | 500 | 500 |
| 200 s | 1,000 | 1,000 |
| 300 s | 1,500 | 1,500 |
| 400 s | 2,000 | 2,000 |

- **Progress moves in 500-row jumps about every 100 s.** Counts are only
  updated when a whole ingest chunk (500 rows) is committed, so for the first
  ~100 s the page shows 0 records, 0 succeeded, "No records have been read
  yet".
- **The size of the job is never known.** `total` grows with `processed`
  (it counts what has been read so far, not the file), so the page cannot show
  "2,000 of 20,000", a percentage, or an ETA. ETA stays "Unavailable".
- **The throughput card says "no progress samples yet"** while the job is
  clearly running.
- **The record list does not scale:** the page polls
  `/jobs/{id}/rows?limit=2000` every 10 s and shows that list, so for large
  jobs it shows an arbitrary first 2,000 rows and refetches them continually.

**Expected**

From the moment a job starts, the operator sees:

- the total record count (known from preflight or a fast count at ingest);
- live processed / succeeded / failed counts that move smoothly, not in
  500-row jumps;
- percentage complete, current throughput and an ETA;
- recent failures as they happen, without waiting for the end;
- a paginated or summarized record view that stays fast at millions of rows.

**Acceptance sketch**

1. Start a 20,000-row job: within 10 s the page shows "x of 20,000" and a
   rising count.
2. Throughput and ETA appear within 30 s and are within 20% of the actual
   finish time.
3. A failing row is visible on the page within 10 s of failing.
4. The job page stays responsive for a 1,000,000-row job.

**Fix (2026-11-01, WS2).** The job page (`apps/web/app/jobs/[id]/page.tsx`)
now follows the approved `Main.dc.html`: a progress band with "x of y ·
%", a bar, ETA (with the clock time it completes), current rate and elapsed
time, five counters (succeeded, failed, unresolved, in flight, remaining),
and a side column with records per second against the destination's quota,
the latest failures as they happen and the run details. It polls the new
`GET /jobs/{id}/progress` (`apps/api/src/routes/jobs_live.rs`) every 5 s.
The total comes from `jobs.expected_rows` (counted at start, P7) or the
run's `totals_json.expected`; the rate is records reaching an outcome per
second over the last minute of progress samples; the ETA is the BL-008 one
when it is reliable, else a projection from the current rate marked `~`.
Counts move per row: with the engine's per-row totals trigger (migration
`0027_live_job_progress`, WS5) `totals_json` is live; without it the API
counts an active job's `job_rows` (`counts_source: "job_rows"`), so the
page works either way. Records are paged server-side (`GET
/jobs/{id}/rows?page=`, 10–20 rows per screen, filter chips with counts,
search by row number, value or error) and never loaded all at once.
Verified by `apps/api/tests/jobs_ui.rs`
(`running_jobs_capacity_progress_and_activity`: expected, done, in flight,
rate, estimated ETA, series, and row-count fallback on a job whose
published totals lag; `job_rows_page_with_counts_search_and_recent`) and
unit tests in `jobs_live.rs`; the web build and lint pass.

**Fix (engine side, WS5)** (2026-11-02)

Migration `0027_live_job_progress.sql`: the `job_rows` trigger that already
bumped `jobs.outcome_revision` per row now applies the row's status change
to `totals_json.processed / failed / unresolved / total` in the same
statement, so the counts move per row (exact under concurrency, verified
with 48 rows in flight across three workers) instead of per 500-row batch;
`totals_json.expected` mirrors `jobs.expected_rows` as soon as it is known
(seeded from a completed preflight of the same source and template version
when there is one, else the ingest-time count); a terminal transition
records a final `job_progress_samples` row so a job shorter than the
sampling interval still has a rate. The workflow writes
`totals_json.execution` (`mode`, `rows`, `maxParallelRows`,
`maxActiveChunks`, `chunks{total,active,done,created,rows,rowsDispatched}`,
`workers`, `workerNames`, `ingestDone`) at most every 2 s. The API's
sampler (`apps/api/src/progress.rs`) now takes committed/settled counts
from `totals_json` instead of counting `job_rows` per tick, so rate and
ETA stay cheap at millions of rows. These are the columns WS2's
`GET /jobs/running` and `GET /jobs/:id/progress` read. The UI side of this
item (the page itself) is WS2's.

---

### DEF-009 — Default throughput is about 5 records/second (one row at a time)

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-02, WS5) |
| **Severity** | S1 (large migrations take days) |
| **Found** | 2026-10-24, same 20,000-row probe. The fake destination recorded 2,096 requests exactly 0.2 s apart (median gap 0.200 s, max 0.7 s). |
| **Area** | `apps/orchestrator-go/internal/workflows/parallel_rows.go`, `internal/template/scaling.go`, designer |

**What happens**

By default a job processes **one row at a time**. Each row is several
Temporal activities in sequence (call, persist outcome, …), which costs about
0.2 s, giving about **5 records/second** regardless of how fast the
destination is. The destination rate limit (50 req/s default) is never the
bottleneck. At this rate:

| Records | Time |
|---------|------|
| 20,000 | ~67 minutes |
| 1,000,000 | ~2.3 days |

Parallel rows already exist in the engine: a template can declare
`"execution": {"rows": "independent", "maxParallelRows": N}`. But they are
off by default, the designer has no control for them, and nothing tells the
user that their job is running sequentially.

**Expected**

Templates whose rows do not depend on each other run in parallel by default,
or the designer offers the setting with a clear explanation. Throughput is
then bounded by the destination quota, not by per-row orchestration overhead.
The job page shows when a job runs sequentially and why.

**Acceptance sketch**

1. With parallel rows enabled, the 20,000-row probe reaches the destination
   quota (about 50 records/s by default) and finishes in under 10 minutes.
2. A designer can turn row parallelism on and off and set the limit without
   using the API.
3. The job page shows the mode (sequential / parallel, limit) in use.

**Fix** (2026-11-02, WS5)

Rows no longer run as one Temporal activity per call and per outcome inside
the job's workflow. Each ingested batch (≤ 500 rows) becomes one
`ProcessRowChunk` activity (`apps/orchestrator-go/internal/activities/chunk.go`,
`internal/workflows/chunked_rows.go`) in which a row is plain function calls:
quota admission, the HTTP call through the operation ledger, the outcome
write. Row and operation identities, idempotency keys and attempt ids are
unchanged, so retries and resume go through the ledger exactly as before.
Row chunks are on by default (`ROW_CHUNKS=on`); a template's declared order
is kept: sequential templates run one row at a time inside one chunk at a
time, `execution.rows: independent` templates run up to
`ROW_CHUNKS_MAX_ACTIVE` (8) chunks at once with `maxParallelRows` rows each,
and the coordinated destination quota is the only rate limiter. Templates
with `$py` payloads stay on the per-row path.

Measured (`TestPGChunkThroughput`: real Postgres ledger and `job_rows`
trigger, HTTP fake destination answering in 20 ms, no quota, idle 12-core
machine, Postgres 16 in Docker): sequential chunk **29 rows/s** (was ~5
with the per-row activities and a 0 ms destination); independent rows on
one worker **57 rows/s**, on three workers **87 rows/s** (a repeat run:
23 / 100 / 104); with a 0 ms destination 30 / 99 / 77 rows/s. A row now costs the destination's latency
plus about 12 Postgres round trips, three of them fsync-bound commits, and
every row's outcome commit serialises on the job's `jobs` row (the
`job_rows` trigger updates it per row), so on this disk one job tops out
near 100 rows/s whatever the parallelism; see
[`evidence/DEF009_DEF012_THROUGHPUT.md`](evidence/DEF009_DEF012_THROUGHPUT.md).
The default 50 rps destination quota is reached by an independent-row
template on one worker (acceptance 1). Verified by `go test ./...`
(with `-race` on the two packages), `go test -tags integration` against
Postgres, a three-worker run on a Temporal dev server with pause/resume
(`TestRecordRowChunksHistory`) and the replay of its history
(`TestRowChunksHistoryReplays`). Still open from this item: the designer
control for row parallelism (acceptance 2) and the job page showing the
mode (acceptance 3; the engine now reports it in
`totals_json.execution`, the UI is WS2's).

---

### DEF-010 — Pages need scrolling; long lists are not paginated

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-02; WS1 general pages, WS2 Jobs and Exceptions, WS3 designer) |
| **Severity** | S2 (key information sits below the fold) |
| **Found** | 2026-10-24, job page and template designer during the CRS walkthrough |
| **Area** | `apps/web/app/jobs/[id]/page.tsx` first; then the other list and detail pages |

**What happens**

Pages are long single columns. On the job page the record list sits below the
cards and grows with the job (it loads up to 2,000 rows), so the operator
scrolls to find anything. The template designer canvas also runs below the
fold.

**Expected (product owner requirement)**

Each page fits one screen at common laptop and desktop sizes (1440×900,
1280×800): no page scroll. Content that can be long is split into pages or
tabs inside a fixed panel. The key status (progress, counts, ETA, failures)
is always visible without scrolling.

**Proposed design**

Designs, all 1440×900 with no page scroll, on one canvas:
https://claude.ai/artifact/Dx7ZYhGWGQbauMVbHPTSKj (private to the owner).
Pages: running job (also covers DEF-008), Jobs list (DEF-011), Upload a
file, template designer with transformations and speed settings (DEF-006,
DEF-009), Exceptions grouped by cause, a read-only Executive overview
(DEF-002, DEF-003, DEF-004), Activity (DEF-015) and template Versions
(DEF-016).

- Header row: name, source → destination, who and when, status with mode,
  Pause / Cancel.
- Progress band: "12,480 of 20,000 · 62.4%", a progress bar, ETA, current
  rate, elapsed.
- Five counters: succeeded, failed, unresolved, in flight, remaining.
- Main panel: tabs (Records / Activity / Reconciliation). Records has
  filter chips with counts, search, and 10 rows per page with first, previous,
  next and last.
- Side column: records-per-second chart against the quota, latest failures
  linking to Exceptions, run details.

**Acceptance sketch**

1. At 1440×900 and 1280×800 the job page has no vertical page scroll.
2. A 1,000,000-row job's records are reachable by page and search, never
   loaded all at once.
3. The same rule is applied to the other pages, starting with the template
   designer and the Overview.

**Partial fix (2026-10-31, WS1: general pages)**

The workspace home pages (operator, coordinator, designer, admin, executive),
Campaigns, Packages (list, detail, build), Plans (list, detail), Schedules
(list, detail, new), Connections / Sources, Settings, Notifications and the
Templates list now use `FitPage` + `Panel`: lists page to the height of
their panel (`Pager`, or the API cursor for Packages), long detail views
are tabs, and forms scroll inside a fixed panel. `<main>` uses the full
width beside the 188 px sidebar (24 px side padding). Below the `md`
breakpoint pages flow and scroll normally. The job page and designer are
WS2 / WS3.

**Evidence:** Playwright layout check (scrollHeight ≤ innerHeight, no
horizontal scroll) at 1440×900 and 1280×800 on every page above, light and
dark.

**Fix (Jobs and Exceptions pages, WS2).** The Jobs list, the job page and
Exceptions are built on the shared no-scroll frame (`FitPage`, `Panel`,
`Pager`, `usePageSize` in `apps/web/components/layout.tsx`): the header
keeps its height, panels take the rest and page their own content, so
nothing scrolls at 1440×900 or 1280×800 (below the `md` breakpoint pages
flow normally for phones). Jobs (`Migrations.dc.html`): "Running now" on
top, then "All jobs" paged by `GET /jobs?page=&page_size=` with status
chips that carry counts, a search box and a template filter. Job page
(`Main.dc.html`): records, activity and reconciliation are tabs in one
fixed panel; records and activity are paged (`GET /jobs/{id}/rows?page=`,
`GET /jobs/{id}/timeline?page=`); a record opens in a side drawer
inspector. Exceptions (`Exceptions.dc.html`): causes on the left (`GET
/exceptions/groups`), the selected cause's records on the right, paged
(`GET /exceptions?group=&page=`), with a suggested fix and bulk retry,
assign and resolve (`POST /exceptions/bulk`); scopes Open / Assigned to me
/ Resolved. Verified by `apps/api/tests/jobs_ui.rs` (paging, counts,
search, groups and bulk actions) and the web build; the other pages are in
other worktrees.

**Fix (designer and Python library pages, WS3).** The template designer
(`apps/web/app/templates/[id]/page.tsx`) and the Python library page are
built on the same `FitPage` / `Panel` / `Pager` frame: field pipelines page
inside their panel, the right-hand Step / Add / Field / Settings / Preview
panels are tabs in one fixed column, and the sample record pager replaces
scrolling through records. Verified in headless Chromium at 1440×900 and
1280×800, light and dark, on every designer panel and the library page
(no page scroll, no horizontal scroll). With WS1 and WS2 this closes every
page listed under "What happens".

---

### DEF-011 — No view of the jobs running in parallel and how they share a destination

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-01, WS2) |
| **Severity** | S2 (operators cannot see concurrent load or explain slowdowns) |
| **Found** | 2026-10-24, product owner review of the designs |
| **Area** | `apps/web/app/jobs/page.tsx`, quota metrics (P5) |

**What happens**

Several jobs can run at once, and jobs that write to the same destination
share its rate limit (P5 quota). The Jobs list shows every job in one table
with a status filter. There is no single place that shows which jobs are
running right now, their live progress side by side, and how much of each
destination's limit each one is using. So when one job slows down because
another started, the operator cannot see why.

**Expected**

The top of the Jobs page shows a **Running now** panel: every running job
with progress (x of y, %), rate, failures and ETA, plus a per-destination
capacity bar ("Mock CRS · limit 50/s · 97% used: #48 26/s, #47 22/s").
History stays below, paginated.

**Acceptance sketch**

1. Start two jobs against the same destination: both appear under Running
   now within 5 s, and the capacity bar shows each one's share.
2. When one finishes, the other's share and ETA update.
3. The panel stays at the top of the Jobs page without scrolling.

**Fix (2026-11-01, WS2).** The Jobs page (`apps/web/app/jobs/page.tsx`)
opens with a **Running now** panel, as in `Migrations.dc.html`: every
pending, running or paused job with destination, progress bar and "x of y
· %", rate, failures and ETA, "N in parallel" and the combined rate in the
title, three rows at a time with a pager, refreshed every 5 s from `GET
/jobs/running`. Under it, a capacity bar per destination from `GET
/destinations/capacity` ("mock-crs:8099 · limit 50/s · 97% used — shared by
2 jobs"), split per job in distinct colours with each job's share in
records per second; the two busiest destinations are shown. A destination
is the template's `destination.quota.key`, else the URL host; its limit is
the declared `requestsPerSecond` (the lowest when several steps share a
key) or the orchestrator default, marked "(default)"; a job's share counts
one call per step per record. The job page's throughput chart names the
other jobs sharing its destination and how much of the limit is used.
History stays below, paged. Verified by `apps/api/tests/jobs_ui.rs`
(`running_jobs_capacity_progress_and_activity`: two jobs on one quota key
share its limit, a default limit is marked as such, a paused job is listed
but draws nothing) and `jobs_live.rs` unit tests; the web build passes.

---

### DEF-012 — One job cannot use more than one backend instance (~25 records/s ceiling)

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-02, WS5) |
| **Severity** | S1 (adding backend pods does not make a large job faster) |
| **Found** | 2026-10-24, local test with 3 orchestrator worker instances (the compose one plus 2 extra containers on the same Temporal task queue), probe org, fake destination |
| **Area** | `apps/orchestrator-go/internal/workflows` (MigrationWorkflow, `parallel_rows.go`), `cmd/worker/main.go`, Helm `orchestrator.hpa` |

**What was measured**

| Test | Result |
|------|--------|
| 1 job, 20,000 rows, default (sequential) | ~5 records/s (DEF-009) |
| 1 job, 3,000 rows, `execution.rows: independent`, `maxParallelRows: 32`, 3 workers | 125 s, **~25 records/s** (peak 32/s). Record calls ran on **2 of 3 workers in blocks** (1,000 on one, then 2,000 on another); the third worker did **nothing** |
| 3 jobs at once, 1,000 rows each, 3 workers | each job ran **entirely on one worker**, one job per worker; 3,000 records in 86 s (~35/s combined) |

**What this means**

- **Scaling the number of jobs works**: separate jobs spread across worker
  pods, so more pods = more jobs at once (Helm already has an HPA for the
  orchestrator: 6–N replicas in `values-prod.yaml`).
- **Scaling one big job does not**: a job's records are processed by the
  worker that runs that job's workflow, so extra pods sit idle. Within-job
  parallelism (DEF-009) helps about 5×, but one job tops out at about 25
  records/s here, below the 50/s destination limit. At that rate 1,000,000
  records take about 11 hours whatever the cluster size.
- Likely cause (not yet confirmed in code): the whole job is one Temporal
  workflow, and its activities run on the worker that holds it (sticky
  workflow plus eager activity dispatch), so one workflow's event loop is the
  bottleneck. This matches the open P5 items "chunk preparation" and
  "multi-pod … measured throughput" (plan doc, P5 progress: not started).

**Expected**

A large job is split into chunks (for example 10,000 records each) that run
as separate child workflows or activity batches, which any worker can pick
up. Throughput then grows with the number of pods until the destination
limit is reached. The job page shows how many workers/chunks are active
(design: Running job and Jobs pages).

**Acceptance sketch**

1. One 100,000-row job on 1, 2 and 4 workers: throughput roughly doubles each
   step until the destination quota (shared across pods via Redis) caps it.
2. Every worker shows record calls for that one job.
3. Killing a worker mid-job loses no records and creates no duplicates; its
   chunks are picked up by the others.
4. Workflow history stays bounded for a 1,000,000-row job.

**Fix** (2026-11-02, WS5)

A job's chunks are activities on their own task queue,
`migration-row-chunks`, which every orchestrator replica polls with
`ROW_CHUNKS_PER_WORKER` (16) slots, so Temporal hands each chunk to
whichever replica has a free slot, not to the replica that holds the
workflow (eager activity dispatch is also disabled on the workflow queue).
The workflow reads the next batch while chunks run, keeps at most
`ROW_CHUNKS_MAX_ACTIVE` chunks of one job in flight, records one activity
per chunk and a progress write at most every 2 s, drains its chunks before
it continues as new (so the checkpoint never skips or repeats a row), and
re-queues the unstarted rows of a chunk a pause cancelled ahead of
everything else. A chunk lost with its worker is noticed by the 10 s
heartbeat timeout and retried elsewhere; the retry counts the rows the lost
attempt already recorded (`job_rows.last_attempt_id`) and the ledger
replays receipts for operations it sent, so nothing is sent twice
(`TestPGChunkRetryAfterWorkerLossSendsNothingTwice`).

Measured: on a Temporal dev server with three workers
(`TestRecordRowChunksHistory`), one 6,000-row job ran 17 chunks spread
5 / 3 / 9 over the three workers, a pause cancelled 5 running chunks (no
row started while paused, every row settled exactly once after the
resume), 281 history events, and the history replays deterministically.
On Postgres (`TestPGChunkThroughput`) three workers took 8 / 3 / 1 chunks
of one job: 87 rows/s against 57 on one worker with a 20 ms destination;
the gain is bounded by the database (each row's outcome commit serialises
on the `jobs` row, fsync-bound), not by the chunking; see the evidence
note. Acceptance 3 (worker loss) is
covered on the real ledger; acceptance 1 (100,000 rows on 1/2/4 pods up
to the shared quota) and 4 (a 1,000,000-row history) have not been run on
a live stack and remain for the P5 load test.

**Live-stack measurement (P8, 2026-11-02).** One 20,000-row
independent-rows job (quota 5,000/s, so the engine is the limit) on 1, 2
and 4 Compose replicas: **140, 146 and 138 rows/s**; every row exactly
once at the destination fixture; with 2 and 4 replicas the job's chunks ran
on 2 and 4 workers. So one job now uses every backend instance and runs
5–6× faster than the 25 rows/s found, but more instances do not make it
faster: acceptance 1 is **not met** (DEF-031). Scaling first needed
DEF-025 and DEF-029.

---

### DEF-013 — No UI to set destination authentication or store its token; OAuth2 not supported

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-01, WS4) |
| **Severity** | S1 (most real destination APIs need a token; today that needs curl and JSON) |
| **Found** | 2026-10-30, product owner question "what if some APIs need an authorization token?" |
| **Area** | `apps/web/app/templates/[id]/page.tsx` (designer), settings pages, `apps/api/src/routes` (`/secrets`), USER_HANDBOOK §9 |

**How it works today (engine)**

- A template step's destination can declare
  `"auth": {"type": "bearer" | "basic" | "api_key", "secretRef": "<name>", "headerName": "…"}`.
- The token is a **destination secret** stored encrypted (AES-GCM) per
  organization: `PUT /secrets/<name>` with `{"value": "…"}`, list names with
  `GET /secrets`, revoke with `DELETE /secrets/<name>`. Nobody can read a
  value back.
- The secret is read on every call, so rotation applies to the next request
  even in a running job. A missing or revoked secret fails the record with
  "not available" and sends nothing.
- Release bundles never carry secret values. The harness covers this with
  its `destination-auth` scenario.

**What is missing**

- **No screen** to create, rotate or revoke destination secrets. It is only
  possible through the API with curl.
- **No auth setting in the designer**: a designer cannot choose "Bearer
  token / Basic / API key" or pick a secret on a destination.
- **OAuth2 client credentials** (`oauth2_client`, token fetched and refreshed
  from a token URL) is in the schema but not implemented. Templates that use
  it are rejected when saved. Many enterprise APIs (Salesforce, Dynamics,
  Oracle Hospitality OHIP, Amadeus) need it.
- No "Test connection" to check that a token works before a job runs.

**Expected**

- Settings → **Destination credentials**: add, rotate and revoke named
  secrets (value write-only), showing last rotated, who rotated it, and which
  templates use it.
- Designer → Destination: **Authentication** picker (None, Bearer, Basic,
  API key with header name, OAuth2 client credentials) plus a secret
  dropdown, and **Test connection**.
- OAuth2 client credentials: token URL, client id, client secret (as a
  secret) and scope; token cached and refreshed before expiry; a 401 causes
  one refresh and retry.

**Acceptance sketch**

1. Without curl, a user stores a token, selects Bearer on a destination,
   tests the connection and runs a job against a token-protected
   destination.
2. Rotating the secret mid-job applies to the next call; revoking it fails
   the next records with a clear message.
3. An OAuth2 destination runs a long job across a token expiry without
   failures.

**Fix (2026-11-01, WS4)**

- **Settings → Destination credentials** (`/settings/destination-credentials`,
  `apps/web/app/settings/destination-credentials/page.tsx`): paged,
  searchable list with type hint, last rotated and by whom, which templates
  use each credential (`used_by`), add / rotate / revoke (write-only value,
  confirmation on revoke) and **Test** against a template that uses it or a
  destination typed in. Admin-only actions through `useCan`; editors see the
  list. Fits the window without page scrolling (FitPage, Pager).
- **Designer → Destination → Authentication**: None / Bearer / Basic / API
  key (header name) / OAuth2 client credentials (token URL, client id,
  scope, audience, client auth), a credential dropdown fed by `GET /secrets`
  and a **Test connection** button (`apps/web/app/templates/[id]/page.tsx`).
- API: `GET /secrets` returns metadata (`kind`, `label`,
  `updated_by_email`, `used_by`, `total`) with `limit`/`offset`/`q`/
  `include_revoked`; `PUT /secrets/{name}` takes an optional `label`
  (migration `0025_destination_credentials.sql`). `POST /destinations/test`
  runs the check in the orchestrator over its internal bridge
  (`POST /v1/destinations/test`) with the same egress guard as real calls:
  OAuth2 runs only the token request, other auth a HEAD/GET; never a write.
  Audited without values.
- OAuth2 client credentials end to end: schema (`tokenUrl`, `clientId`,
  `scope`, `audience`, `clientAuth` in `packages/rule-schema`, Rust, Go and
  Python types), save-time validation (https token URL, http only with
  `ALLOW_PRIVATE_DESTINATIONS`), and the orchestrator package
  `internal/oauth2cc` (per worker token cache keyed by org / token URL /
  client / scope / audience / secret digest, refresh a minute before
  `expires_in`, one refresh and retry on a 401, retryable vs non-retryable
  token failures, nothing sent when the token request fails). Secrets and
  tokens are redacted from receipts, errors, logs and history.
- Verified: Rust unit tests (`validate_auth`, `probe_body`, label rules,
  golden OAuth2 round trip) and the Docker route suite
  `apps/api/tests/destination_credentials.rs` (metadata, used-by, paging,
  search, audit never holds a value, OAuth2 validation, test connection
  through the bridge with RBAC and audit); Go `internal/oauth2cc`,
  `oauth_endpoint_test.go` (token fetched once and reused, refresh once on
  401, 16 concurrent calls share one token, invalid client / token endpoint
  down / revoked secret, probe status mapping, no leaks), bridge route test
  and the `integration`-tagged resolver test; Python and TS golden fixtures
  (`golden_oauth2.json`); harness fixture `tests/harness/destination/oauth.go`
  with the new `destination-oauth2` live scenario (token cached per job,
  expiry mid-job, invalid client, revoked secret, Test connection never
  writes, no secret or token in history, rows or logs).

---

### DEF-014 — Saving in the designer drops destination auth, idempotency header and quota

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-01, WS4) |
| **Severity** | S1 (silently removes authentication and duplicate protection) |
| **Found** | 2026-10-30, reading `deriveStepJson` while answering the auth question |
| **Area** | `apps/web/app/templates/[id]/page.tsx` (`deriveStepJson`) |

**What happens**

When the designer saves a version, it rebuilds each step's destination from
scratch, from the fields shown on screen only:

```ts
const destination: Destination = { type: "http", method: step.method, url: step.url };
// + pathParams, queryParams, headers taken from the canvas
```

Destination settings that the designer does not show (`auth`,
`idempotencyHeader`, `quota`, and anything else set through the API or a
release bundle) are not carried over. So a template that had
`"auth": {"type": "bearer", "secretRef": "crs_token"}` loses it the first
time someone moves a field in the designer and clicks **Save version**.
Every call of the next job is then sent without a token (401s), or, worse,
without its idempotency header, which removes the protection against
duplicate records on retries.

**Expected**

Saving keeps every destination setting the designer does not edit
(merge onto the loaded destination, not rebuild). Settings the designer can
show (auth after DEF-013) are edited explicitly. A save that would remove a
setting says so before saving.

**Acceptance sketch**

1. Create a template with `auth`, `idempotencyHeader` and `quota` through
   the API, open it in the designer, move one field, save: all three are
   still present in the new version.
2. A designer round-trip (load, save without changes) produces an
   identical destination block.

**Fix (2026-11-01, WS4)**

- The JSON shaping moved out of the page into `apps/web/lib/template-json.ts`.
  `initStepUI` now keeps every destination key the designer does not edit
  (`idempotencyKey`, `idempotencyHeader`, `quota`, `delivery`, `lookup`, …)
  in `StepUI.destinationExtras` and step keys such as `description` in
  `stepExtras`; `deriveStepJson` starts from those and overlays only what
  the designer edits (method, URL, path/query/header keys, body mapping and
  the new auth block). The Destination card lists what it keeps ("Also kept
  on save: idempotencyHeader (Idempotency-Key) · quota (crm-prod, 12.5 req/s)").
- Authentication is edited explicitly (DEF-013). A save that would remove
  the authentication a step was loaded with asks for confirmation first.
- Verified: `apps/web/lib/template-json.test.ts` (`npm test` in `apps/web`,
  Node's test runner): load → save without changes is deep-equal to the
  original steps; moving a field keeps auth, idempotency key and header,
  quota, delivery and description; designer edits win; removing auth drops
  only auth; OAuth2 and legacy single-destination templates round-trip.

---

### DEF-015 — Audit trail is recorded but cannot be viewed, shows no changes, and has gaps

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-02, WS6) |
| **Severity** | S2 (compliance and cutover sign-off need "who did what, when, and what changed") |
| **Found** | 2026-10-30, product owner question; checked the `audit_log` table on the local stack and the API code |
| **Area** | `apps/api/src/security/audit.rs`, `audit_log` table, routes, web |

**What exists**

The API writes an `audit_log` row (organization, actor, entity, id, action,
before/after JSON, time) for most changes: job start, cancel, retry and
retry-failed; template create, new version, publish and delete; schedules;
plans and plan runs; campaigns; packages; connectors; destination secrets
(names only); source corrections and correction retries; exception assign,
resolve and reopen; reconciliation; notification channels and settings;
OpenAPI specs; LLM config; release export, import, approve and activate.
Jobs also store `created_by`. Example from this stack: `job 4 create` and
`job 4 cancel` by user 2 at 14:54 and 15:01 on 24 Oct.

**What is wrong or missing**

- **No way to see it**: there is no audit API endpoint and no screen. It is
  only readable with SQL.
- **"What was updated" is not shown**: a template `create_version` stores the
  whole new version as `after_json` with no `before_json`, so nobody can see
  which fields or mappings changed without comparing two versions by hand.
- **Actor is a bare user id** (`"2"`), not a name or email, and is not kept
  if the user is later deleted.
- **Gaps**: job **pause and resume** are not audited; logins and failed
  logins are not recorded; file uploads are not recorded; users created with
  the `migration-admin` CLI are not audited.
- **Not tamper-evident**: rows can be updated or deleted by anyone with
  database access; there is no retention setting or export.

**Expected**

- An **Activity / Audit** page (admin, and per object: job, template,
  release) listing who, what, when, filterable by person, object and date,
  paginated (no scroll, DEF-010), with CSV export.
- Template and plan changes shown as a **readable diff** ("mapping
  `last_name → profile.lastName`: added Upper case").
- Actor recorded as name + email at the time of the action.
- Pause/resume, logins (success and failure), uploads and CLI user
  management audited.
- Append-only storage (no update/delete grants for the app role, or a hash
  chain), with a retention setting.

**Acceptance sketch**

1. An operator pauses and resumes a job; the job's Activity tab shows both
   with name and time.
2. A designer changes one mapping and publishes; the template's history
   shows that exact change.
3. An auditor exports last month's activity for a campaign as CSV without
   SQL access.

**Fix (2026-11-02, WS6)**

- **Storage** (migration 0029): `audit_log` keeps the actor's name, email
  and role as they were (filled by an insert trigger from `users` for every
  writer, so it survives the user being deleted), the client IP, and a
  readable `summary` + `changes` (`[{what, before, after}]`, computed by the
  API at write time: `activity::describe`, template diffs in
  `activity::template_diff`). Older rows and orchestrator rows are described
  at read time.
- **Append-only**: triggers reject UPDATE, DELETE and TRUNCATE. **Hash
  chain** per organization (`seq`, `prev_hash`, `hash` = sha256 of
  `audit_log_canonical`, head in `audit_chain_heads`, existing rows
  back-filled); `GET /activity/verify` / `migration-admin audit-verify`.
- **Retention** (chosen: an explicit, audited job, not automatic):
  `AUDIT_RETENTION_DAYS` (default 2555 = 7 years); `migration-admin
  audit-prune` removes the oldest prefix past retention in one transaction and
  records an `audit_log prune` entry that anchors the remaining chain.
- **Gaps closed**: sign-in and failed sign-in (email attempted, IP, reason,
  never the password), uploads (name, size, sha256), CLI `create-user`
  (create/update), active-version changes (with reason), Run again. Pause and
  resume were already written on confirmation; they now read "Paused job #N"
  with `Status: running → paused`.
- **API**: `GET /activity` (admin; `actor`, `entity`, `entity_id`, `action`,
  `from`, `to`, `q`, `campaign_id`, `page`, `page_size`),
  `GET /activity/export.csv` (streamed), `GET /activity/actors`,
  `GET /activity/verify`, and per item `GET /jobs/{id}/activity`,
  `/rule-templates/{id}/activity`, `/releases/{id}/activity` (anyone who
  can see the item).
- **Web**: `/activity` per `Activity.dc.html` (Who / Item / Campaign / When
  filters, chips, search, paged list sized to the panel, detail with
  before/after, Export CSV, Check integrity), in the Administrator sidebar;
  reusable `ActivityFeed({entity, entityId})` in `components/activity.tsx`
  used by the job page's **Activity** tab (`/jobs/{id}?tab=activity`), the
  template's Activity view at `/templates/{id}/activity` (Design / Versions
  / Activity tabs in the designer header) and the release page. Light and
  dark themes come from the shared palette tokens; the pages use the
  `FitPage` / `Panel` / `Pager` frame, so nothing scrolls at 1440×900 or
  1280×800.

**Evidence** (2026-11-02): `cargo test --test activity -- --ignored` (7
route-level tests on Postgres: append-only + tamper/gap detection, audited
prune, sign-in / upload / CLI user entries with IP and no password,
pause/resume on the job's feed, `/activity` filters + paging + CSV +
admin-only, template diff summaries and active-version rules, Run again);
unit tests in `activity::tests` and `activity::template_diff::tests`; the
whole API route suite (`cargo test --tests -- --ignored`) still passes with
the append-only `audit_log`; `npm run lint && npm run build`.

---

### DEF-016 — No way to choose an older template version, set it active, or re-run a job

| Field | Value |
|-------|--------|
| **Status** | `fixed` (2026-11-02, WS6) |
| **Severity** | S2 (no rollback when a new version is wrong; re-runs need a re-upload) |
| **Found** | 2026-10-30, product owner question "can I set the template to version 1 and rerun the job?" |
| **Area** | `apps/api/src/routes/templates.rs` (list query), `apps/api/src/admission.rs`, `apps/web/app/jobs/new/page.tsx`, template pages |

**How it works today**

- Every saved version is its own row (`template_key` + `version`) and is
  never edited after publishing. Publishing v4 does **not** unpublish v1–v3.
- A job pins the exact template id and version it started with
  (`rule_template_id`, `rule_template_version`).
- The API accepts **any published version** for a new job
  (`admit_template` only requires `published`), so a v1 run is possible
  with curl if you know v1's template id. An unpublished old version can be
  published later.

**What is missing**

- **No "active version"**: "latest published wins" implicitly. There is no
  way to say "use v1 again" (rollback) and have uploads, schedules and plans
  follow it.
- **Start a job only offers the newest published version** of each template
  (`GET /rule-templates?published=true` returns one row per template, the
  latest), so older versions cannot be chosen in the UI.
- **No "Run again"**: to re-run a file with the same or another version, the
  user has to upload the file again. There is no button on a job, and no
  warning that re-sending creates duplicates unless the destination honours
  idempotency keys.
- **No version history screen** showing what changed between versions and
  which jobs used each one.

**Expected**

- Each template has an explicit **active version**, changed with
  "Make vN active" (reason required, recorded in Activity). Uploads,
  schedules and plans use the active version. Running jobs keep theirs.
- A **Versions** tab: all versions with status (draft, published, active),
  author, a readable change summary, and the jobs that used each one.
- **Run again with vN**: pick a file from an earlier job (or upload), test
  or full run, with a duplicate warning.

**Acceptance sketch**

1. With v1–v4 published, a designer makes v1 active; the next upload and the
   next scheduled run use v1; a job already running on v4 finishes on v4.
2. From job #48 (v3), "Run again with v1" starts a new job on the same file
   without uploading it again; Activity records who did it.
3. The Versions tab shows v3's changes from v2 and the jobs that ran on v3.

**Fix (2026-11-02, WS6)**

- **Active version** (migration 0030): `template_active_versions` (org +
  `template_key` → version, who, when, reason), back-filled to the latest
  published version. Publishing a version newer than the active one makes it
  active (trigger, so the API, imports and release activation all follow);
  `POST /rule-templates/{id}/activate {reason}` (admin, editor; published
  only; audited with the reason) makes any published version active.
  `rule_templates.published_at` is now recorded.
- **What follows it**: `GET /rule-templates?published=true` returns the
  active version per template (what Upload uses); plan steps' default
  templates (API manual runs and the orchestrator's plan routing) and package
  stages without a pinned version bind the active version
  (`activities.ActiveFirstOrderSQL`); schedules follow it by default
  (`schedules.follow_active_version`, true for existing schedules;
  `StartWatchObjectJob` binds it and the watch workflow starts the child with
  the job's binding behind the `watch-active-template-version`
  `GetVersion` gate); release export and activation use / set it. Jobs keep
  their version. One resolver for other code:
  `template_versions::active_for_key` / `active_for_template`.
- **Versions**: `GET /rule-templates/{id}/versions` returns every version
  with `published`, `active`, author, `published_at`, readable `summary` /
  `changes` from the previous version and `jobs_count`;
  `GET /rule-templates/{id}/jobs?scope=version|template` lists the jobs and
  their files.
- **Run again**: `POST /jobs/{id}/rerun {rule_template_id?, execution_mode}`
  creates a new job on the same `source_ref` (no re-upload) in the same
  campaign, with the job's own or another published version of the same
  template, audited (`job rerun`, linked from the original job's Activity),
  and returns the duplicate warning.
- **Web**: `/templates/{id}/versions` per `Versions.dc.html` (version list
  with Draft / Published / Active, author, summary, jobs; changes from the
  previous version; jobs that used it; Make vN active with a reason; Run
  again with vN using a file from an earlier job, test or full run, duplicate
  warning); **Run again…** on a finished job's page (`RunAgainDialog` in
  `components/run-again.tsx`: same file, the job's own or any published
  version, test or full run, duplicate warning); `TemplateTabs` (Design /
  Versions / Activity) in the designer header.

**Evidence** (2026-11-02): `cargo test --test activity -- --ignored`
(`template_versions_record_readable_diffs_and_the_active_version_rules`,
`run_again_reuses_the_source_in_a_new_audited_job`); Go `go test ./...` and
`TestPGScheduleJobsFollowTheActiveVersion` (`-tags integration` against
Postgres): a following schedule binds the active version, a pinned one keeps
its own, after a rollback the next file uses v1 while a redelivered file
keeps v2; `npm run lint && npm run build`.

---

### DEF-017 — Field pipelines were skipped when rows ran in chunks

| Field | Value |
|-------|--------|
| **Severity** | S1 |
| **Status** | `fixed` (2026-11-02) |
| **Found** | 2026-11-02, code review while merging the BL-005 branch (not seen in the browser) |

**What happened**

Row chunks (DEF-009/DEF-012) are on by default. A template whose fields use
transformation steps (`$steps`, DEF-006) still qualified for chunks, because
only `$py` payloads were excluded. `ProcessRowChunk` renders payloads in Go
only, so each pipeline was sent as its plain source value: no trim, no
format, no Python step. Nothing failed, so the job would have looked
successful while sending untransformed data.

**Fix**

`rowChunkPlan` keeps any template whose step payloads use `$steps` on the
per-row path, which evaluates pipelines on the Python tier. The decision is
behind a workflow version marker (`chunk-field-steps`), so histories
recorded before the change replay unchanged. Verified by
`TestRowChunksOnlyWhenEnabledAndEligible` and the workflow replay tests.

**Still open**

Pipeline templates do not get chunk throughput yet. Evaluating pipelines for
a whole chunk on the Python tier is the follow-up.

**Live-stack verification (P8, 2026-11-02):** a 60-row template with
built-in, inline Python and imported Python library steps ran with row chunks
on (the default); the job reported `execution.mode: workflow` and every value
reached the destination fixture transformed (trim, title, upper case, join,
Python, library `normalize_phone` / `initials`, `date_format`). See
[P8 qualification](evidence/P8_QUALIFICATION_2026-11-02.md), check (b).

---

### DEF-018 — Administrator sidebar "Credentials" opens a page that does not exist

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (a primary admin navigation item is a 404) |
| **Found** | 2026-11-02, P8 layout check in a real browser (`apps/web/e2e/layout.spec.ts`) |
| **Area** | `apps/web/lib/workspace.tsx` (`navFor("admin")`), `components/mapper/SettingsPanel.tsx` |

**What happened**

The Administrator sidebar's **Credentials** item and the designer's
**Manage credentials** link pointed at `/settings/credentials`. No such page
exists (the page is `/settings/destination-credentials`), so both opened
Next's "This page could not be found" (HTTP 404). The 404 page also scrolled.

**Fix**

The sidebar definitions moved to `apps/web/lib/nav.ts` (plain TypeScript,
re-exported by `workspace.tsx`); Credentials and Manage credentials link to
`/settings/destination-credentials` (`DESTINATION_CREDENTIALS_HREF`), which
also stays highlighted as Credentials, not Settings.

**Verification**

`apps/web/lib/nav.test.ts` (`npm test`): every sidebar link of every
workspace has an `app/<href>/page.tsx`, and the admin Credentials item opens
destination credentials. The P8 layout spec opens every sidebar link of every
workspace in Chromium and fails on a not-found page; it passes after the fix.

---

### DEF-019 — Harness CI scenario set fails: totals check rejects live-progress fields

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (the compose-smoke CI gate is red on every run) |
| **Found** | 2026-11-02, P8 `make harness-ci` on the integrated stack |
| **Area** | `tests/harness/harness.py` (`ingest-failure`, `terminated-workflow`, `batch-lifecycle-live`) |

**What happened**

`make harness-ci` (the scenario set the compose-smoke job runs) passed 11 of
13: `ingest-failure` and `terminated-workflow` failed "job totals agree with
persisted rows". The counters agreed (for example processed 3, failed 0,
unresolved 0, total 3), but the check compared the whole `totals_json` for
equality, and since WS5 (DEF-008/009) and R10 it also carries `expected`,
`execution` and `blocked`. Nothing merged since 22 Oct had run the harness,
so CI would have failed on the next push.

**Fix**

`totals_agree()` compares only the outcome counters (`processed`, `failed`,
`unresolved`, `total`) and, when the job reports blocked rows or the rows
include any, `blocked`. Used by the three scenarios that compared totals;
`two-schedules-redelivery` and `long-chain` compare `totals_counters()` the
same way (they failed the same check outside the CI set).

`continue-as-new` and `long-chain` assert that a job continues as new: with
row chunks (the default since WS5) a 1,250-row or 260-row job records one
activity per chunk and never needs to (the long-chain probe used 104 history
events). They exercise the per-row workflow path and are run with the
orchestrator's `ROW_CHUNKS=off` (tests/harness/README.md).

**Verification**

`tests/harness/test_reconcile.py` `TotalsAgreeTest` (progress fields ignored,
a wrong counter still fails, a stale `blocked` count fails); the two
scenarios pass on the live stack (`make harness-ci`: 13/13).

---

### DEF-020 — Upload auto-match ignores the active template version

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (a rollback does not apply to uploads; the job silently runs the newer version) |
| **Found** | 2026-11-02, P8 check (e) on the live stack |
| **Area** | `apps/api/src/routes/template_match.rs` (`candidate_templates`) |

**What happened**

With v1 and v2 of a template published and **Make v1 active** done,
`GET /rule-templates?published=true` correctly listed v1 (DEF-016), but
`POST /templates/match` ranked and preselected v2 (`best_template_id` = v2),
because its candidate query still took the latest published version. The
Upload dialog preselects `best_template_id`, so the next upload started on
v2 — the version the designer had just rolled back from (DEF-016
acceptance 1). Package files were suggested v2 the same way.

**Fix**

`candidate_templates` takes each template's active version
(`template_active_versions`), else its latest published version: the same
rule as the published list.

**Verification**

Route test `match_offers_the_active_version_not_the_latest`
(`cargo test --test jobs_ui -- --ignored`): v2 offered while active; after
`POST /rule-templates/{v1}/activate` the match and the published list agree
on v1, v2 is not offered, and a package file is suggested v1. Live stack:
check (e) passes (auto-match picks v1 after Make v1 active).

---

### DEF-021 — Releases page needs page scrolling

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S3 (product owner UI rule 3: no page scrolling) |
| **Found** | 2026-11-02, P8 layout check (designer and administrator workspaces) |
| **Area** | `apps/web/app/releases/page.tsx` |

**What happened**

`/releases` stacked Export, Import, Bindings, History and Exports cards in
one column: the document was 1,422–1,442 px tall at 1440×900 (light and dark)
and scrolled at 1280×800. Every other sidebar page fitted.

**Fix**

The page uses the `FitPage` / `Panel` frame with tabs (Releases, Export and
import, Bindings, Exports); each tab scrolls inside its panel.

**Verification**

P8 layout spec: `/releases` fits at 1440×900 and 1280×800 in both themes;
`npx tsc --noEmit`, `npm run lint`, `npm run build`.

---

### DEF-022 — Job page shows "Succeeded" next to a stale progress band

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S3 (momentary, but contradicts itself in front of the operator) |
| **Found** | 2026-11-02, P8 check (a) screenshot of a 400-row job |
| **Area** | `apps/web/app/jobs/[id]/page.tsx` |

**What happened**

The status chip (`GET /jobs/{id}`) and the progress band
(`GET /jobs/{id}/progress`) poll separately every 5 s. When the job finished
between the two polls the page showed **Succeeded** beside "345 of 400
records · 86.3%", 55 remaining and "measuring" for up to 5 s.

**Fix**

When the job's status changes, the page refetches progress, records, latest
failures and activity at once.

**Verification**

`apps/web/e2e/p8-live.spec.ts` (live stack, `P8_LIVE=1`): once the status is
succeeded the band reads "400 of 400" within 3 s.

---

### DEF-023 — Row chunks are cancelled and retried while waiting for destination quota

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S1 (throughput collapses exactly when a job reaches its destination limit, the normal case for DEF-009/012) |
| **Found** | 2026-11-02, P8 check (a): three jobs sharing a 30 rows/s quota |
| **Area** | `apps/orchestrator-go/internal/activities/destination_quota.go`, `chunk.go` |

**What happened**

Three 1,500-row independent-row jobs sharing one 30 rows/s destination quota
should take about 150 s. They took 202 s, and after the first minute their
rates fell to 0.0, 0.18 and 2.7 rows/s. Temporal showed every
`ProcessRowChunk` on attempt 7–8 with `activity Heartbeat timeout`, and the
worker logged `RecordActivityHeartbeat with error … context canceled`,
`row chunk stopped … canceled` and `unable to mark activity as canceled
without activity being request canceled first`. A 400-row probe at 5 rows/s
showed the server's last heartbeat frozen one second after each attempt
started.

Cause: while a row waits for quota, the quota wait calls
`activity.RecordHeartbeat` with the **row's** per-attempt context. The SDK
batches heartbeats and flushes the last one later with the context it was
given; by then the row had finished and cancelled that context, the flush
failed, and the SDK treats a failed heartbeat as a lost activity and
**cancels the whole chunk locally**. The chunk stopped, the server timed it
out 10 s later and retried it with growing backoff (up to a minute). Rows were
never sent twice (the ledger replays), but throughput and ETA collapsed and
the log filled with errors.

**Fix**

Rows of a chunk run on a context marked as the chunk's
(`withChunkHeartbeat`); the quota wait then leaves heartbeats to the chunk's
own ticker, which uses the activity's context (`quotaWaitHeartbeat`).
Per-row `CallEndpoint` activities still heartbeat while they wait.

**Verification**

Go `TestQuotaWaitHeartbeatsOnlyOutsideRowChunks`,
`TestChunkRowsLeaveHeartbeatsToTheChunk` and the existing chunk and
`CallEndpoint` tests. Live stack: the 400-row probe at 5 rows/s ran its chunk
in one attempt with no heartbeat errors; the three-job run is in the P8
record, check (a).

---

### DEF-024 — Upload dialog rewrites a version 2 package as version 1, dropping its prerequisites

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S1 (P4 gating silently bypassed through the UI) |
| **Found** | 2026-11-02, P8 check (f) on the live stack |
| **Area** | `apps/api/src/routes/template_match.rs` (`repack_package`) |

**What happened**

The Upload dialog always sends the operator's per-file template choices
(`POST /batches` with `stages`). The API kept the original archive only for
an unchanged **v1** manifest; any v2 package was rewritten into a `.zip`
with a v1 manifest. That dropped every file's pinned template version and
checksum and its `requires` / `provides`: a package that needs customers
from an earlier package ran at once with no prerequisite gate
(`manifest_version: 1`, `requires: []`), and a provider package recorded no
completion for later packages. Submitted through the API without `stages`,
the same package was gated correctly.

**Fix**

For a v2 manifest the original archive runs when the choices are exactly its
files with the templates it names (in any order: v2 runs by its graph);
other choices are refused with `400` ("this package has a version 2
manifest …") instead of a rewrite that would lose the pins.

**Verification**

Route test `v2_package_from_the_upload_dialog_keeps_its_manifest`
(`cargo test --test jobs_ui -- --ignored`). Live stack, check (f): the same
package submitted the dialog's way keeps `manifest_version: 2`, its
requirement and the claim on the earlier package's completion.

---

### DEF-025 — `docker compose up --scale orchestrator=N` fails

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (the documented way to add workers on Compose does not work) |
| **Found** | 2026-11-02, P8 check (c) |
| **Area** | `infra/docker-compose.yml` (orchestrator `ports`) |

**What happened**

The orchestrator published its metrics on the fixed host port 9465. A second
replica failed to start: `Bind for 0.0.0.0:9465 failed: port is already
allocated`, so one job could not be spread over several Compose workers
(DEF-012).

**Fix**

The orchestrator publishes a host port range, `9470-9479:9464`: each replica
gets the next free port (`docker compose ps` shows which). Prometheus scrapes
`orchestrator:9464` on the compose network and is unaffected.

**Verification**

`docker compose … up -d --scale orchestrator=4` starts four replicas
(9470–9473); the P8 throughput runs used 1, 2 and 4.

---

### DEF-026 — k6 smoke passes without running; `make smoke` runs a missing script

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (the CI smoke step gave false assurance) |
| **Found** | 2026-11-02, P8 k6 smoke run as in the compose-smoke job |
| **Area** | `tests/load/smoke_laptop.js`, `.github/workflows/ci.yml`, `Makefile`, `scripts/seed.sh` |

**What happened**

- `smoke_laptop.js` called `open()` inside the default function. k6 allows
  `open()` only in the init stage, so the iteration threw before any request
  or check; with zero checks the `checks: rate==1.0` threshold passed and k6
  exited 0. The CI step has never tested anything.
- Once it ran, it used the seed template, which posts to the external
  `httpbin.org`: 256 of 1,000 rows in 2.5 minutes, far over the 120 s limit.
- `make smoke` ran `tests/load/smoke-compose.js`, which does not exist.
- `scripts/seed.sh` printed `source_ref` as a Python dict, so the curl example
  it prints was not valid JSON.

**Fix**

The CSV is opened in the init stage; a `smoke_jobs_checked: count>=1`
threshold fails a run that never reached its checks; the wait is recorded in
milliseconds. With `DEST_URL` the script creates an independent-rows template
for the generated CSV that posts to that URL; CI and `make smoke` use the
harness destination fixture. The seed prints JSON.

**Verification**

Live stack: 1,000 rows, 7/7 checks, job succeeded in 32 s, k6 exit 0; with
the old script the same run printed `GoError: the "open" function is only
available in the init stage` and exited 0.

---

### DEF-027 — Executive overview scrolls 4 px at 1280×800

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S3 (product owner UI rule 3, Executive workspace) |
| **Found** | 2026-11-02, P8 layout check once the installation had a week of committed rows |
| **Area** | `apps/web/app/page.tsx` (`TrendBars`) |

**What happened**

At 1280×800 the Executive overview's document was 804 px tall in both
themes. The layout check's overflow report named the last two cells of the
screen-reader table behind "Records migrated per day" ("Today", "12816").
The table carried `sr-only` itself; Chromium does not clip a table's rows
with the table's `overflow: hidden`, so the rows hung 4 px below the window.

**Fix**

The table sits inside an `sr-only` `<div>`, which clips it.

**Verification**

P8 layout spec (which now names the elements that end below the window when
a page scrolls): Executive at 1280×800 and 1440×900, light and dark, fits.

---

### DEF-028 — Playwright e2e suite fails on the current UI

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S2 (the compose-smoke CI job runs this suite) |
| **Found** | 2026-11-02, P8 `npx playwright test` against the live stack |
| **Area** | `apps/web/e2e/login.spec.ts`, `template.spec.ts`, `schedule.spec.ts` |

**What happened**

Three of the five existing specs failed with Playwright strict-mode
violations: `getByRole("heading", { name: /templates/i })` matched both the
page title "Templates" and the panel title "47 templates", and
`getByRole("link", { name: /new schedule/i })` matched the header button and
the empty-state link. The UI redesign (WS1) added the second elements; the
suite had not run since.

**Fix**

The specs look for the level-1 heading by its exact name and the first New
schedule link.

**Verification**

`npx playwright test` on the live stack: every spec passes (P8 record).

---

### DEF-029 — Two orchestrator replicas exhaust Postgres connections; the job fails

| Field | Value |
|-------|--------|
| **Status** | `fixed` for Compose; `open` for the Helm chart's bundled Postgres |
| **Severity** | S1 (scaling out, the documented way to go faster, breaks a running job) |
| **Found** | 2026-11-02, P8 check (c): `--scale orchestrator=2` and `=4` |
| **Area** | `apps/orchestrator-go/internal/db/db.go`, `infra/docker-compose.yml`, `infra/k8s/helm/values.yaml` |

**What happened**

A 20,000-row job with 2 replicas failed after 14 s, and with 4 after 16 s:
2,765 and 2,822 rows done, 24 and 12 rows failed ("open operation attempt:
failed to connect … FATAL: sorry, too many clients already (SQLSTATE
53300)"), 7 unresolved ("another attempt is sending this operation"), and
the job failed with "persist row 3031 outcome: failed to connect …
RowChunkFailed, retryable: false". The Compose Postgres (one server for the
platform and Temporal, `max_connections` 100) had 41 platform and 42
Temporal connections with one idle replica; each orchestrator replica opens
up to 32 more (`db.NewPool` set `MaxConns = 32` unconditionally, ignoring
`pool_max_conns` in `DATABASE_URL`). No records were sent twice (the rows
that failed sent nothing).

The Helm chart has the same arithmetic at its defaults (orchestrator 4 ×
32 + API 3 × 16 = 176 > 100) and far more at the HPA maximums (40 and 20
replicas).

**Fix**

- The orchestrator pool honours `pool_max_conns` in `DATABASE_URL`, then
  `DB_MAX_CONNECTIONS` (1–1000), else 32 as before.
- Compose runs Postgres with `max_connections=300` (room for
  `--scale orchestrator=4`).
- `docs/operations.md` "Database connections" gives the sizing rule; the
  Helm values carry an OPEN note. The chart's Postgres is not changed here:
  it needs sizing (or PgBouncer) tested on a cluster.

**Verification**

Go `TestPoolConfigSizesThePool`. Live stack: the same 20,000-row job on 1, 2
and 4 replicas succeeded with every row exactly once (P8 check (c)).

---

### DEF-030 — A transient database error marks rows failed and fails the whole job

| Field | Value |
|-------|--------|
| **Status** | `open` |
| **Severity** | S2 (no duplicate or lost effect, but a short database outage fails a large job and leaves records to retry by hand) |
| **Found** | 2026-11-02, P8 check (c), same runs as DEF-029 |
| **Area** | `apps/orchestrator-go/internal/activities/chunk.go` (`runChunk`, `processChunkRow`), `call_endpoint.go` |

**What happened**

While Postgres refused new connections, a chunk row whose ledger attempt
could not be opened was recorded as **failed** ("open operation attempt:
failed to connect …"), although nothing had been sent and the cause was the
platform's own database, not the record. When a row's outcome could not be
written, the chunk returned a non-retryable `RowChunkFailed` and the whole
20,000-row job failed after 2,800 rows. Rows whose attempt was in flight
became unresolved (`OperationBusy`).

**Expected**

A database-unavailable error is retried (with backoff) like a destination
outage, rows are not failed for it, and the job keeps running or pauses with
a clear reason instead of failing.

**Why open**

Changing which chunk errors are retryable touches the ledger and the
row-outcome contract (ADR 0003, `TestChunkStopsWhenAnOutcomeCannotBeRecorded`)
and needs its own fault-injection tests. Mitigation: size connections
(DEF-029); retry the failed rows (`retry-failed`).

---

### DEF-031 — Adding orchestrator replicas does not make one job faster

| Field | Value |
|-------|--------|
| **Status** | `open` |
| **Severity** | S2 (DEF-012 acceptance 1 not met; one job is capped near 140 rows/s on this machine) |
| **Found** | 2026-11-02, P8 check (c) |
| **Area** | per-row outcome writes (`job_rows` trigger updating the job's `jobs` row, migration 0027), Postgres commit latency |

**What happened**

One 20,000-row independent-rows job, destination quota 5,000/s: **140.2,
146.3 and 138.2 rows/s** (wall clock) on 1, 2 and 4 replicas; chunks ran on
1, 2 and 4 workers. The DEF-009 evidence already named the cause: every
row's outcome commit updates the job's single `jobs` row through the
`job_rows` trigger (live totals), so commits of one job serialise however
many workers send.

**Why open**

Removing that serialisation (batched or sharded live counters) changes the
live-progress design (DEF-008) and the outcome-revision fence; it is the P5
load-test work. Several jobs in parallel do use several replicas.

---

### DEF-032 — Jobs status chip counts queued jobs as "Running"

| Field | Value |
|-------|--------|
| **Status** | `open` |
| **Severity** | S3 (wording; the queue itself is shown correctly) |
| **Found** | 2026-11-02, P8 check (i), `jobs-waiting-to-start.png` |
| **Area** | `apps/api/src/routes/jobs.rs` (status counts), `apps/web/app/jobs/page.tsx` |

**What happened**

With `ADMISSION_MAX_RUNNING=1`, one job running and six waiting, Running now
said "1 in parallel · 6 waiting" but the All jobs chip said **Running 7**:
the count adds `pending` jobs, and queued jobs are `pending`. The
destination capacity bar likewise said "shared by 7 jobs".

**Expected**

A Queued chip (or Running excluding `queue_state = 'queued'`), and capacity
shares only for jobs that run.

---

### DEF-033 — Settings → Notifications scrolls once there are several channels

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S3 (product owner UI rule 3) |
| **Found** | 2026-11-02, P8 layout check after the notifications check had added channels |
| **Area** | `apps/web/app/globals.css` (all `sr-only` content) |

**What happened**

With four webhook channels the page was 973 px tall at 1440×900 and
1280×800. The channel list scrolls inside its panel, but the last channel's
`<legend className="sr-only">` (absolutely positioned, with no positioned
ancestor inside the scrolling list) escaped the panel's clipping and
lengthened the document — the same mechanism as DEF-027, which had been
fixed only where it was seen.

**Fix**

`.sr-only` is `position: fixed` application-wide (fixed boxes never add to
the document's scroll height; `focus:not-sr-only` still shows the skip link
on focus). Covers the 24 `sr-only` uses, not only these two.

**Verification**

P8 layout spec on the live stack with the channels present: every page of
every workspace fits at 1440×900 and 1280×800 in both themes.

---

### DEF-034 — Restore runbook: swap refused while the exporter is connected; storage and Compose not covered

| Field | Value |
|-------|--------|
| **Status** | `fixed` (documentation) |
| **Severity** | S3 (the procedure stops halfway in a real restore) |
| **Found** | 2026-11-02, P8 backup and restore following `docs/runbooks/restore.md` |
| **Area** | `docs/runbooks/restore.md` |

**What happened**

Step 5's `ALTER DATABASE migration RENAME TO migration_old` failed with
"database "migration" is being accessed by other users": step 3 stops the
app, but the Postgres exporter keeps a session on `migration`. The runbook
also restores only the platform database (uploads, results and exports in
object storage, and Temporal's own databases, are not mentioned), and it is
written for Kubernetes only, while Compose has no backup job at all.

**Fix**

Step 5 lists the sessions to stop first; a paragraph says what the dump
does not contain and what a restore onto empty object storage loses; a
Compose section gives the equivalent of every step, as exercised.

**Verification**

The P8 restore (section 5 of the qualification record) followed the
corrected steps end to end.

---

### DEF-035 — A finished job from before the upgrade says "total not known yet"

| Field | Value |
|-------|--------|
| **Status** | `open` |
| **Severity** | S3 (wording on old jobs only) |
| **Found** | 2026-11-02, P8 upgrade check (`upgrade-old-job.png`) |
| **Area** | `apps/api/src/routes/jobs_live.rs` (`expected`), job page progress band |

**What happened**

Jobs that finished on `1cb02cf` have no `expected_rows`; after the upgrade
their page reads "20 records processed · total not known yet" and Remaining
"—", although the job is finished and its total (20) is in `totals_json`.

**Expected**

For a finished job without a counted total, use the final `total` ("20 of
20 · 100 %").

---

### DEF-036 — Uploads over 2 MB fail

| Field | Value |
|-------|--------|
| **Status** | `fixed` |
| **Severity** | S1 (a 100,000-row file cannot be uploaded; the product targets a million rows per run) |
| **Found** | 2026-11-02, P8, creating demo data: a 100,000-row CSV (4.4 MB) |
| **Area** | `apps/api/src/routes/files.rs`, `infra/k8s/helm/values.yaml` (ingress) |

**What happened**

`POST /files` answered `400 bad request: read: Error parsing
multipart/form-data request` for any file over 2 MB: the route had axum's
default request-body limit. The Upload a file dialog and the MCP server use
the same route. The 20,000-row throughput file (0.8 MB) had fitted under it.
Behind the Helm chart's ingress-nginx the default limit is lower still
(1 MB).

**Fix**

`POST /files` accepts up to `MAX_UPLOAD_MB` (default 512, 1–16384); the
file is held in memory while it is hashed and stored, so the setting is the
API's memory budget per upload. The Helm ingress gets
`nginx.ingress.kubernetes.io/proxy-body-size: 512m`.

**Verification**

Unit test `upload_limit_defaults_and_bounds`; route test
`uploads_larger_than_two_megabytes_are_accepted` (4.4 MB through
`POST /files`); on the live stack the same 100,000-row file uploads and runs
(the demo job in the P8 record).

---

### DEF-037 — The install.md quick start installs the 13 August 2026 build

| Field | Value |
|-------|--------|
| **Status** | `open` (the warning in install.md is fixed; publishing images needs the owner) |
| **Severity** | S1 for a release (the documented customer install is not the release) |
| **Found** | 2026-11-02, P8 fresh install following `docs/install.md` |
| **Area** | Docker Hub `rajivravindran/migration-*:demo`, `infra/migration-demo-pack.zip` |

**What happened**

Following the Quick start exactly (`unzip migration-demo-pack.zip`,
`cd demo-pack`, `./up.sh`) worked in 2 min 32 s and signed in as
`admin@example.com`, but it installed the `:demo` images built on
**13 August 2026** (amd64 only): 6 database migrations against the release
candidate's 31; `/activity`, `/reports/executive`, `/service-accounts`,
`/crypto-keys`, `/dependencies` answer 404 and the Data keys and
Dependencies pages do not exist. `up.sh` also seeds whatever answers on
`localhost:8080`, so on a machine with another stack it would seed that one.
The "compose sketch" for licensed installs refers to a vendor pack and
release images (`ghcr.io/<org>/…:vX.Y.Z`) that do not exist yet.

**Needed**

`make hub-push` (multi-arch) of the release candidate and `make demo-pack`,
or a versioned install pack with released images; then repeat the
quick start. install.md now warns about both points.

---

### DEF-038 — Edit & retry preview shows the pipeline JSON and untransformed values

| Field | Value |
|-------|--------|
| **Severity** | S3 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

The payload preview in the row inspector's Edit & retry tab shows the template's `$from` / `$steps` nodes and the untransformed source values. The retry itself sends correctly transformed values (checked at the destination fixture), so only the preview is wrong.

---

### DEF-039 — A quota wait that times out marks rows failed instead of retrying

| Field | Value |
|-------|--------|
| **Severity** | S2 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

Job 223 on the P8 stack has rows marked failed with "destination quota: no capacity after waiting 1m15s". Nothing was sent. The architecture says a quota wait is retried, so these rows should stay pending or retry, not fail.

---

### DEF-040 — Provisioned Grafana dashboards query metrics that are not exported

| Field | Value |
|-------|--------|
| **Severity** | S2 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

All four provisioned dashboards query names such as `migration_job_rows_processed_total` and `python_sandbox_*` that no service exports, so most panels show "No data". Explore with `rows_committed_total` works.

---

### DEF-041 — Template list and pickers stop at 100 templates

| Field | Value |
|-------|--------|
| **Severity** | S2 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

`GET /rule-templates` returns at most 100 templates and does not page. With 159 templates the Templates page says "100 templates" and the SLA target, release export and schedule pickers miss the rest.

---

### DEF-042 — Release detail page needs page scrolling at 1440×900

| Field | Value |
|-------|--------|
| **Severity** | S3 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

`/releases/{id}` scrolls the page at 1440×900, against the no-scroll rule. The layout spec does not cover it yet.

---

### DEF-043 — Activity hides most entries until "All campaigns" is chosen

| Field | Value |
|-------|--------|
| **Severity** | S3 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

The Activity page's Campaign filter defaults to the top-bar campaign, which hides template, credential, release and sign-in entries that have no campaign.

---

### DEF-044 — Operator overview names an older template version by number

| Field | Value |
|-------|--------|
| **Severity** | S3 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

A job that ran an older template version is listed as "Template #162" instead of the template's name and version.

---

### DEF-045 — A job that finished in seconds shows "measuring" and no rate

| Field | Value |
|-------|--------|
| **Severity** | S3 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

Job #228 finished in 6 seconds and its page shows "measuring · left", "— current rate" and "No samples for this job" instead of the final duration and average rate.

---

### DEF-046 — The sign-in page shows the Executive sidebar and the read-only pill

| Field | Value |
|-------|--------|
| **Severity** | S3 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

When signed out, the sign-in page renders the Executive workspace sidebar and the "Read-only view" pill around the form.

---

### DEF-047 — Release bundle may not list a data key the template needs as a binding

| Field | Value |
|-------|--------|
| **Severity** | S2 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

Not verified. A release bundle's "Needs bindings" list did not include the `guest-pii` data key that its template's Protect step uses. If confirmed, importing the release elsewhere would fail at run time rather than at import.

---

### DEF-048 — Dependency graph shows "In progress" for a package waiting on a prerequisite

| Field | Value |
|-------|--------|
| **Severity** | S3 |
| **Status** | `open` |
| **Found** | 2026-11-02, while capturing README screenshots on the P8 stack |

`spa-offers@1` is shown as "In progress" while its package is waiting for a prerequisite nobody provides; it should say it is waiting and why.

---

### DEF-049 — Python library search keeps only the first letter typed

| Field | Value |
|-------|--------|
| **Severity** | S2 |
| **Status** | `fixed` |
| **Found** | 2026-11-04, while recording the feature video on the release-candidate stack |

Typing "hotel_helpers" key by key into **Search name or function** left "h" in the box. Each new search made `useModules` start a new query with no data, so the page swapped the module list (and the search box with it) for a loading state; the box came back without focus and the rest of the typing went nowhere. Pasting the whole word worked.

Fix: `useModules` (`apps/web/components/mapper/library.ts`) keeps the current list while the next search loads (`placeholderData: keepPreviousData`). Regression test: `apps/web/e2e/python-library.spec.ts` types at human speed and checks the box keeps the text and focus.
