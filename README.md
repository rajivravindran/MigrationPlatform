# Migration Platform

A self-hosted tool for moving data from one system to another through HTTP
APIs: for example from one vendor's hotel PMS or CRS to another's, when the
new system has API endpoints for it. It reads the old system's data from
export files or a CRM connector and sends each record to the new system's API.

You design a mapping once, as a **template**: which columns to read, how to
clean each value, and which API calls to make. Then you upload files and the
platform runs them as **jobs**: one record at a time or many in parallel,
within the destination's rate limit, with retries, live progress, an
exception queue, reconciliation evidence and a full audit trail.

It is built for migration teams: operators who run and fix jobs, designers
who map fields, coordinators who order the work, and executives who want to
know how far along it is. A typical use is a hotel PMS/CRS cutover: guests
first, then their stays, then rate plans and offers.

![Jobs: three jobs running in parallel, sharing two destinations' rate limits](docs/images/readme/jobs-running-now.png)

> **Release status.** This README describes release candidate `f9effb1`
> (2 November 2026), qualified on a local Docker Compose stack
> ([evidence](docs/evidence/P8_QUALIFICATION_2026-11-02.md)). It is not yet
> approved for production; see [Current limits and known issues](#current-limits-and-known-issues).

## Contents

- [Quick start](#quick-start)
- [Your first migration](#your-first-migration)
- [Workspaces](#workspaces)
- [Feature tour](#feature-tour)
- [How it works](#how-it-works)
- [Configuration](#configuration)
- [Development and tests](#development-and-tests)
- [Documentation](#documentation)
- [Current limits and known issues](#current-limits-and-known-issues)
- [License](#license)

---

## Quick start

### From source (use this for the current release)

You need Docker 24+ with Compose v2, `make`, `openssl`, `curl` and `python3`.
Plan on 8 GB of RAM for the full stack. The first build takes a while
(about 15 minutes on a laptop).

```bash
git clone https://github.com/rajivravindran/MigrationPlatform.git
cd MigrationPlatform
make up      # generates dev JWT keys, builds the images, starts Compose
make seed    # demo organization, admin user and a published template
```

Open **http://localhost:3000** and sign in as `admin@example.com` /
`admin123`.

| What | URL | Notes |
|------|-----|-------|
| Web UI | http://localhost:3000 | `admin@example.com` / `admin123` |
| API | http://localhost:8080 | health: `/healthz`; partial OpenAPI: `/openapi.json` |
| Temporal UI | http://localhost:8233 | workflow history, for engineers |
| MinIO console | http://localhost:9001 | `minio` / `minio123` |
| Grafana | http://localhost:3001 | anonymous admin, local only |
| Prometheus | http://localhost:9090 | |

Stop with `make down` (keeps data) or `make nuke` (deletes the volumes).
`make logs s=api` tails one service; `make help` lists every target.

The stack publishes several local ports, mainly 3000, 3001, 7233, 8080,
8233, 9000, 9001 and 9090 (the full list is in `infra/docker-compose.yml`);
they must be free. The demo credentials are for local use only: change them
before anyone else can reach the machine.

### Docker Hub images (older build)

`infra/demo-pack/up.sh` and `make hub-up` pull
`rajivravindran/migration-*:demo` from Docker Hub instead of building.
**Those images are the 13 August 2026 build**, not this release: pages such
as Activity, Data keys and Dependencies do not exist there (DEF-037). Use them
only after the owner republishes (`make hub-push`, then `make demo-pack`).

```bash
cd infra/demo-pack && ./up.sh      # or, from the repository root: make hub-up && make seed
```

### Licensed installs

Commercial and trial installs set `LICENSE_ENFORCE=true` and a license file
or license server. See [docs/install.md](docs/install.md). Local `make up`
runs in development mode (no license needed).

---

## Your first migration

`make seed` publishes a template called **Demo customer upload**. It reads
`email,country,amount` and posts each record to `http://httpbin.org/post`, so
this walkthrough needs internet access from Docker.

1. Save this as `customers.csv`:

   ```csv
   email,country,amount
   alice@acme.com,usa,100
   bob@acme.com,usa,250
   carol@acme.com,canada,75
   ```

2. Sign in at http://localhost:3000. You land in the **Migration operator**
   workspace.
3. Open **Jobs** and click **Upload a file**. Choose `customers.csv`.
4. The template is matched by its columns (*Demo customer upload*). The
   dialog checks every record without calling the destination.
5. Pick **Test run**, then **Start test run**.
6. The job page shows progress live. When it finishes, click a row number to
   see the exact request and response, or **Download results** for a CSV.

Next steps: build your own template in the designer
([feature tour](#template-designer)), or read the
[user handbook](docs/USER_HANDBOOK.md) with ready-made sample files in
[`examples/handbook/`](examples/handbook/).

---

## Workspaces

The UI has one workspace per kind of user. A workspace changes what the
sidebar and home page lead with; your **role** decides what you may do (the
API checks every action).

| Workspace | For | Sidebar | Roles that can open it |
|-----------|-----|---------|------------------------|
| Migration operator | Run jobs, fix failures, reconcile | Overview · Plans · Jobs · Exceptions · Packages · Schedules | admin, operator |
| Mapping designer | Map fields, test, publish, release | Overview · Templates · Python library · Jobs · Sources · Releases | admin, editor |
| Migration coordinator | Order the work, watch dependencies | Overview · Dependencies · Plans · Packages · Jobs · Exceptions | admin, operator |
| Executive | Read-only progress and forecast | Overview · Campaigns | everyone (the only one for `viewer`) |
| Administrator | Connections, credentials, access, audit | Overview · Connections · Credentials · Templates · Python library · Jobs · Releases · Activity · Settings | admin |

The top bar holds the **campaign** (a named migration, such as "CRS cutover
wave 1"); lists, uploads and the executive numbers follow it.

---

## Feature tour

Every screenshot below was taken on the running release candidate with
synthetic demo data (a hotel CRS cutover; no real people). The steps are the
ones performed while capturing. For depth, follow the links to the
[user handbook](docs/USER_HANDBOOK.md).

- [Signing in, workspaces and themes](#signing-in-workspaces-and-themes)
- [Jobs](#jobs)
- [Upload a file](#upload-a-file)
- [The job page](#the-job-page)
- [Edit & retry a failed record](#edit--retry-a-failed-record)
- [Exceptions](#exceptions)
- [Template designer](#template-designer)
- [Python library](#python-library)
- [Template versions](#template-versions)
- [Packages, plans and dependencies](#packages-plans-and-dependencies)
- [Schedules and watched sources](#schedules-and-watched-sources)
- [Reconciliation, notifications and SLA targets](#reconciliation-notifications-and-sla-targets)
- [Executive overview](#executive-overview)
- [Activity (audit trail)](#activity-audit-trail)
- [Releases between installations](#releases-between-installations)
- [Administration](#administration)
- [Agents and automation (MCP)](#agents-and-automation-mcp)
- [Observability](#observability)

### Signing in, workspaces and themes

Sign in with email and password. You land in the first workspace your role
allows; switch from the account block at the bottom of the sidebar.

![Sign in page](docs/images/readme/sign-in.png)

1. Open http://localhost:3000, enter your email and password, **Sign in**.
2. To switch workspace, click the workspace name under your name (bottom
   left) and pick one.
3. To change the theme, use the toggle at the top right: **Light**, **Dark**
   or **Match system**.

![Workspace switcher open with the five workspaces](docs/images/readme/workspace-switcher.png)

| Light | Dark |
|-------|------|
| ![Operator overview, light theme](docs/images/readme/theme-light.png) | ![Operator overview, dark theme](docs/images/readme/theme-dark.png) |

Demo logins on the screenshot stack: `admin@example.com` / `admin123` (all
five workspaces); `designer@example.com`, `operator@example.com` and
`viewer@example.com` / `demo1234`. Users are created with the admin CLI (see
[Administration](#administration)).

### Jobs

**Jobs** shows what is running and everything that ran. Running work comes
first, live, so you can see parallel jobs share a destination.

The screenshot at the top of this page is **Running now**: each job's
*x of y · %*, rate, failures and ETA, refreshed every 5 seconds. Under it, one
capacity bar per destination shows its limit and how the running jobs share
it ("crs-inventory · limit 4/s · 100% used, shared by 2 jobs").

![All jobs, searched for "CRS" and filtered to Failed](docs/images/readme/jobs-history-filters.png)

1. Click **Jobs** in the sidebar.
2. Read **Running now** at the top; page through it with the arrows when
   more jobs run.
3. In **All jobs**, click a status chip (each shows its count) or type in
   **Template, file or #id** to filter the history.
4. Click a job number to open it.

**Waiting queue.** When an operator caps how many jobs run at once
(`ADMISSION_MAX_RUNNING` on the orchestrator), jobs that cannot start yet are
listed under **Waiting to start** with their band (**P0**, **P1**, **P2**),
their place in the queue and why. The screenshot stack runs without a cap, so
the queue is shown from the qualification run instead:
[jobs waiting to start](docs/evidence/p8/live-jobs-waiting-to-start.png).
How bands are chosen: [handbook §13](docs/USER_HANDBOOK.md#priority-of-watched-files).

### Upload a file

One dialog starts every job. It accepts CSV, TSV, JSON, NDJSON, XML, or a
`.tar.gz` / `.zip` package with a `manifest.json`, picks the template for
you, and checks the whole file before anything is sent.

![Upload a file: a CSV matched to "CRS guest profiles (v2)", 12 records, 0 errors, Test run selected](docs/images/readme/upload-csv-automatch.png)

1. **Jobs → Upload a file**, then **Choose a file** (or drop it).
2. The template is chosen automatically from the columns (CSV), keys (JSON)
   or record tag (XML): *"Matched automatically: 10 of 10 columns match"*.
   Change it in **What is this file?** if the file is something else.
3. The dialog checks every record against the template without calling the
   destination: records, errors and warnings.
4. Choose **Test run** (the first 100 records, marked as a test) or
   **Full run**, then **Start test run** / **Start job**.

The job is recorded in the campaign shown in the top bar.

**Packages.** Upload a `.tar.gz` and each file is listed with its own
template and its place in the run order:

![Upload a file: a package with room_types.csv and rate_plans.csv, each with its template](docs/images/readme/upload-package.png)

1. Choose the `.tar.gz` in the same dialog.
2. Check the template for each file (from the manifest, or matched); choose
   *Don't run this file* to leave one out.
3. **Start package**. The package page opens with its dependency graph.

### The job page

Everything about one job on one screen: live progress, every record with its
request and response, what happened, and reconciliation.

![Job #223: 1,420 of 100,000 records, ETA, rate, SLA at risk, records per second against the quota](docs/images/readme/job-live-progress.png)

- The band shows **x of y records · %**, time left with the clock time it
  finishes, the current rate, elapsed time and the **SLA** state.
- Five counters: succeeded, failed, unresolved, in flight, remaining.
- On the right: records per second against the destination's quota, the
  latest failures, and the run details (source, campaign, mode, priority,
  template version).
- While a job runs, the header offers **Pause** and **Cancel**; a paused job
  offers **Resume**.

**Records and the row inspector.** Click a row number to see exactly what was
sent and received:

![Row inspector: the request as sent, with the passport field shown as an encrypted placeholder](docs/images/readme/job-row-inspector.png)

1. In **Records**, use the chips (All, Succeeded, Failed, Unresolved,
   Blocked, In flight) or search by row number, value or error.
2. Click the row number. The inspector has **Request**, **Response**,
   **Source** and **Attempts** tabs.

**Activity** tells the job's story in words:

![Job Activity tab](docs/images/readme/job-activity.png)

**Reconciliation** checks what the destination actually holds, record by
record, and keeps sealed evidence:

![Reconciliation tab: Clean, 60 expected, 60 matched by read-back, sealed sha256](docs/images/readme/job-reconciliation.png)

1. Open the **Reconciliation** tab of a finished job.
2. **Reconcile receipts** (from what the run recorded) or **Reconcile with
   read-back** (reads each record back with the template's verification
   call).
3. **Evidence CSV** or **Evidence bundle (JSON)** downloads it. The first
   download seals the checksum (`sealed sha256 …`); later downloads must
   match it.
4. **Download results** in the header gives the outcome of every record as
   CSV; **Download failures** only the failed and unresolved ones.

**Run again** starts a new job on the same file, without uploading it again:

![Run job #228 again: file, run type and template version](docs/images/readme/job-run-again.png)

1. **Run again…** on a finished job.
2. Pick the file, **Test run** or **Full run**, and the template version.
3. **Start job with vN**. Records are sent again with new idempotency keys, so
   run a test first.

More: [handbook §11](docs/USER_HANDBOOK.md#11-jobs--watch-pause-retry-export).

### Edit & retry a failed record

In a **test run**, a failed record can be corrected and sent again without
touching the source file. Every revision is kept and audited.

![Edit & retry: the record as read, the corrected external_id, and the payload preview](docs/images/readme/edit-and-retry.png)

1. Run a file as a **Test run** (see [Upload a file](#upload-a-file)).
2. On the job page, click the **Failed** chip and open the failed row.
3. Click **Edit and retry**. Each column shows the value *as read* and the
   *value to send*; change what is wrong (here the missing `external_id`).
4. Optionally give a reason, check the payload preview, then
   **Retry this row**.
5. The **Attempts** tab lists the retry and the evidence it replaced.

![Attempts tab after the corrected retry](docs/images/readme/edit-and-retry-done.png)

Only test runs can be corrected this way; in a standard run use **Retry this
row** or fix the template. API: [api.md](docs/api.md#correcting-a-failed-row-in-a-test-execution-ux-04).

### Exceptions

Every record that needs a decision, across jobs, **grouped by cause**: fix a
cause once instead of record by record.

![Exceptions for job #230: causes 422, 409 and 503 (outcome unknown), with a suggested fix and actions](docs/images/readme/exceptions-by-cause.png)

1. Open **Exceptions** in the sidebar, or **All N in Exceptions** on a job
   page (filters the queue to that job).
2. Causes are on the left, largest first. Select one to see its records, a
   **suggested fix** and the actions that fit.
3. Act on the whole cause, or tick records first:
   **Retry all** / **Retry selected**, **Assign to…**, **Resolve with a
   reason…**, **Open template**, **Download CSV**.
4. Scopes at the top right: **Open**, **Assigned to me**, **Resolved**.

Unresolved records (the destination may or may not have applied them, such
as the 503s here) are never retried in bulk: check the destination, then use
**Not applied — retry** in the row inspector. More:
[handbook §11a](docs/USER_HANDBOOK.md#11a-reconciliation-evidence-and-exceptions).

### Template designer

A template says how each source record becomes API calls. In the designer,
every destination field is a **pipeline**: the source value on the left, the
steps in order with the value after each one, and what is sent on the right.

![Designer: each field as a pipeline with the value after every step, from a sampled file](docs/images/readme/designer-pipelines.png)

1. **Templates**, then a template name (or **New template**).
2. **Sample file** and choose a file: the designer offers to replace the
   source fields with the file's columns (**Replace**), then shows real values
   after every step. Walk through records with ‹ ›; the footer says how many
   sample records pass.
3. Change things, **Save version**, then **Publish** (it asks to confirm).
   Only published versions can run.

**Links view.** The **Links | Rows** toggle above the fields switches to a
canvas of the same template: file fields on the left, what is sent on the
right, and each field's steps on the link between them, with sample values on
every box. The browser remembers your choice.

![Links view: file fields linked to destination fields, with steps on the links and sample values](docs/images/readme/designer-links.png)

1. **Click a file field, then a destination field** to link them directly, with
   no step. Dragging from a dot does the same. The file field stays picked, so
   one field can feed several destinations; **Esc** or **Done** stops.
   **+ New destination field** adds a destination fed by the picked field.
2. Linking to a field that reads one file field replaces its input and keeps
   its steps; a field that combines several inputs gets one more
   (**Shift+click** adds one to any body field).
3. **Add a step on a link:** point at or select the link, then **+ Step**. The
   panel says where the step goes, and the step appears on the link.
4. **Remove a link:** select it, then **Remove link** (or **Delete**). The bar
   says what will happen first; the message offers **Undo**.
5. Keyboard: arrow keys move between boxes, **Enter** picks a file field and
   links it to a destination, **+** adds a step on the link into the focused
   box.

**Adding steps.** Click **+ Step** on a field. The panel offers built-in
steps, your Python library, inline Python and Protect steps:

![Add a transformation: Protect, Python library and built-in steps](docs/images/readme/designer-add-step.png)

![A built-in "Find and replace" step with its settings and before/after on every sample record](docs/images/readme/designer-builtin-step.png)

1. **+ Step** on a field (here `email`).
2. Search (for example *replace*) and click the step. It is added last.
3. Fill its settings in the **Step** panel and check *Tested on your sample*.
   **Move earlier**, **Move later** or **Remove step** as needed.

| Python library step | Inline Python | Protect (data key) |
|---|---|---|
| ![loyalty_tier from hotel_helpers 1.1.0, settings from the function's parameters](docs/images/readme/designer-library-step.png) | ![Inline Python step with its code and results](docs/images/readme/designer-inline-python.png) | ![Encrypt step with the guest-pii data key](docs/images/readme/designer-protect-step.png) |
| Settings come from the function's parameters (`gold_from=5000`); pick the module version. | **Write Python here**: `value` is the value so far, `row` the record; assign `result`. | **Encrypt**, **Tokenize**, **Decrypt** or **Detokenize** with a data key. Previews and records show `<encrypted with guest-pii>`. |

**Preview** renders sample records exactly as a job would, with Python run in
the isolated sandbox, and sends nothing:

![Preview tab: rendered payload for a sample row](docs/images/readme/designer-preview.png)

1. **Preview** tab, **Run preview**.
2. Errors and placeholders are listed per row. Save named **fixtures** to turn
   a preview into a test.

**Sampling and field types.** Sampling guesses each column's type; phone
numbers, zero-padded codes and long digit runs stay text. Change a type in the
**Field** panel.

**Destination settings** are on the **Settings** tab: method, URL, what to do
when a call fails, and authentication.

| Bearer token and Test connection | OAuth2 client credentials |
|---|---|
| ![Settings: Bearer token with crs_api_token, Test connection passed](docs/images/readme/designer-test-connection.png) | ![Settings: OAuth2 client credentials with token URL, client id and scope](docs/images/readme/designer-oauth2.png) |

1. **Settings → Authentication → Type**: *None*, *Bearer token*, *Basic*,
   *API key header* or *OAuth2 client credentials* (token URL, client id,
   scope, audience, client auth).
2. Pick the **Credential** (for OAuth2, the client secret). Values live in
   [destination credentials](#administration), never in the template.
3. **Test connection** checks the URL and credential without creating
   anything ("Passed · Reachable, credentials accepted (status 200)").

The **idempotency header** and the destination **quota** (requests per second
shared by every job and worker) are part of the template JSON
(`destination.idempotencyHeader`, `destination.quota`). The designer shows
them under *Also kept on save* and in the read-only **Template JSON** at the
bottom of Settings, and keeps them when you save; set them in the JSON you
create through the API or a release. See
[handbook §9](docs/USER_HANDBOOK.md#9-destinations-auth-retries-idempotency).

**Record identity and parent lookups.** A parent template declares which
records it creates; a child template looks the parent's destination id up by
business key (`$lookup`):

| Parent: record identity | Child: value from a migrated parent |
|---|---|
| ![Record identity: entity guest-profile, business key profile_number, id path $.id](docs/images/readme/designer-record-identity.png) | ![Field panel: guest_id comes from a migrated parent record ($lookup)](docs/images/readme/designer-lookup.png) |

1. Parent: **Settings → Record identity**: entity (`guest-profile`), business
   key field(s), the call that confirms it and the id path (`$.id`).
2. Child: select the field, then **Value comes from → A migrated parent
   record ($lookup)**: the parent entity and the field(s) holding its key.
3. A child whose parent is not migrated yet is **blocked** (nothing sent) and
   retried when the parent lands:

![Exceptions: "Waiting for a parent record", 6 blocked stays](docs/images/readme/exceptions-waiting-parent.png)

**OpenAPI import and AI mapping** are at the bottom of **Settings**:

![OpenAPI operation picker with "CRS API (synthetic)", and the AI mapping section](docs/images/readme/designer-openapi-ai.png)

1. **OpenAPI operation → Import…** takes the URL of a public OpenAPI 3.x JSON
   file (specs can also be posted to `POST /openapi-specs`). Pick the spec and
   an operation, then **Apply to "main"** to set the URL, method and matching
   fields.
2. **AI mapping → Suggest mapping** drafts a mapping from the sample rows
   (PII-redacted) with your organization's model. It needs an
   [AI mapping provider](#administration); none is configured on the
   screenshot stack, so no suggestion is shown.

More: [handbook §7–§10a](docs/USER_HANDBOOK.md#7-templates--the-mapping-contract).

### Python library

Plug-and-play Python: import a `.py` file once and each function becomes a
step any template can use, with its parameters as settings. Versions never
change once stored.

![Python library: hotel_helpers with versions 1.1.0 and 1.0.0](docs/images/readme/python-library.png)

1. **Python library** in the sidebar (designer or administrator).
2. **Import .py file → Choose .py file**, check the module name, leave the
   version empty for the next number, **Import**. Problems are listed with
   their line.
3. Select a module: **Steps**, **Versions**, **Used by** (which templates use
   which version) and **Source**.

| Import a module | Where it is used |
|---|---|
| ![Import a Python file dialog](docs/images/readme/python-import.png) | ![Used by: CRS guest profiles v2 and v1 with the functions and versions they pin](docs/images/readme/python-library-used-by.png) |

Functions look like `def normalize_phone(value, row, default_country="PT")`.
Allowed imports: `re`, `datetime`, `math`, `decimal`, `json`, `string`. A
template pins the version it uses, so a new import never changes a published
template. More: [handbook §8a](docs/USER_HANDBOOK.md#8a-field-pipelines-and-the-python-library).

### Template versions

Every save is a new version. One version is **active**: the one new uploads,
schedules and plan steps use. Jobs keep the version they started with.

![Versions: v2 active, with the changes from v1 and the jobs that used it](docs/images/readme/template-versions.png)

1. Open a template, then **Versions**.
2. Select a version to compare it with the one before (mappings, steps,
   destination, speed) and see the jobs that ran it.
3. **Make vN active** asks for a reason and switches new work to that version
   (a rollback). **Run again with vN…** runs an earlier job's file on it.

![Make v1 active, with a reason](docs/images/readme/template-make-active.png)

**Activity** (next to Versions) lists every change to the template, with
before/after and the reason:

![Template activity: made v2 the active version again, with the reason](docs/images/readme/template-activity.png)

### Packages, plans and dependencies

For migrations with several files that depend on each other.

**Packages** are archives with a `manifest.json` that names each file's
template and, in version 2, what each file **provides** and **requires**:

```json
{"version": 2, "packageKey": "crs-wave1-offers",
 "files": [{"id": "offers", "path": "offers.csv", "sha256": "…",
            "template": {"key": "crs_offers", "version": 1},
            "requires": [{"key": "rate-plans", "version": "1"}],
            "provides": [{"key": "offers", "version": "1"}]}]}
```

![Packages in the CRS campaign](docs/images/readme/packages.png)

![Package #36: room-types then rate-plans, both completed](docs/images/readme/package-detail.png)

1. Upload the archive with **Jobs → Upload a file** (or **Packages → Build
   package** to assemble one from files).
2. The package page shows the **Dependency graph**, the **Stages** and the
   **Prerequisites** each file waited for.

A requirement no file in the package provides is met by an **earlier package
or plan run in the same campaign**, but only by a qualified completion (every
record succeeded, no reconciliation discrepancies):

![Prerequisites: offers started on the evidence of rate-plans@1 from package #33](docs/images/readme/package-prerequisites.png)

**Plans** are designed up front, before files arrive: steps, arrows between
them, a default template and file-name pattern per step, and a completion
rule. Files that arrive early wait for their prerequisites.

![Plan "CRS cutover": guests completed, reservations pending](docs/images/readme/plan-progress.png)

1. **Plans → Design a plan**, add steps and draw the arrows; **Publish plan**.
2. On the plan page, the **Run a file** tab feeds a step; **Revise plan**
   creates the next version. Details: [docs/PLANS.md](docs/PLANS.md).

**Dependencies** (coordinator workspace) shows the campaign as one graph:
each box is a key at a version, with its state in words.

![Dependencies graph: satisfied, waiting, not started and in progress](docs/images/readme/dependencies-graph.png)

1. **Dependencies** in the coordinator sidebar. Filter by state, search by
   key, package or plan, or switch to **Table**.
2. Click a box. The side panel has **Summary** (why it is or is not
   satisfied, and the qualifying completion), **Attempts** (every execution
   that provided it, each linking to its job and package), **Dependents** and
   **Evidence**.
3. In **Evidence**, **Reopen…** (with a reason) withdraws a completion: waiting
   work is blocked and work that already started on it is marked *affected*.

| Summary | History (Attempts) |
|---|---|
| ![Side panel summary for rate-plans@1](docs/images/readme/dependencies-panel.png) | ![Attempts: two package runs, the selected evidence first](docs/images/readme/dependencies-history.png) |

More: [handbook §13](docs/USER_HANDBOOK.md#prerequisites-from-earlier-packages-manifest-v2).

### Schedules and watched sources

A **watched source** is a bucket prefix (S3/MinIO) or an SFTP folder; a
**schedule** checks it and starts one job per new file (or one package per
archive).

![Add a connection: S3 / MinIO watched prefix with priority rules in the advanced JSON](docs/images/readme/sources-watched-prefix.png)

1. **Connections** (administrator) or **Sources** (designer): choose
   **Connector type** (*S3 / MinIO watched prefix* or SFTP), a display name,
   the bucket and a prefix inside your organization (`orgs/1/…`), the file
   pattern.
2. Optional: under **Advanced JSON**, `priority_rules` give matching files a
   band, for example `{"pattern": "*.vip.csv", "priority": "P0"}`.
3. **Add connection** (or **Add source**).

![Create schedule: template, source connector, daily at 2:00 Europe/Lisbon](docs/images/readme/schedule-new.png)

4. **Schedules → New schedule**: a name, the published template, the source
   connector, optionally a plan to route files into; a preset or a cron
   expression and a timezone.
5. **Create enabled schedule**. The list offers **Pause** and **Run now**.

![Schedules list](docs/images/readme/schedules.png)

**Intake priority.** Each picked-up file gets a band, **P0** (first), **P1**
(normal) or **P2** (last), from the schedule, the connector, its
`priority_rules`, or the object's metadata. Bands only matter when the
installation caps running jobs. More: [docs/scheduling.md](docs/scheduling.md)
and [handbook §13](docs/USER_HANDBOOK.md#13-schedules-watches-and-batches).

### Reconciliation, notifications and SLA targets

Reconciliation is on each [job page](#the-job-page). Notifications tell
people when work needs them; SLA targets say how long a template's jobs may
take.

![Notifications: the CRS on-call webhook, signed, with its events and 7-day delivery health](docs/images/readme/notifications-channels.png)

1. **Settings → Manage notifications** (administrator).
2. **Add channel**: a webhook (optionally HMAC-signed), a Slack-compatible
   incoming webhook, or email (needs `SMTP_HOST` and `SMTP_FROM` on the API).
3. Tick the events: a job failed, finished with unknown outcomes, stalled,
   is at risk of missing its SLA; a package failed; a plan run failed or is
   blocked.
4. **Send test** checks the channel. **Recent deliveries** shows every
   delivery and its attempts.

![Stall and SLA thresholds: SLA targets per template](docs/images/readme/notifications-sla.png)

5. **Stall and SLA thresholds**: the stall threshold in minutes, and
   **Template SLA targets**: pick a **Template**, enter **Target (minutes)**,
   **Set target**. A job is *at risk* when its ETA lands after the deadline
   (see the SLA chip on the [job page](#the-job-page)).

![Recent deliveries](docs/images/readme/notifications-deliveries.png)

Messages carry identifiers, counts and a link, never record data or
credentials. More: [docs/operations.md](docs/operations.md#notifications-bl-006--r14-and-throughput-sampling).

### Executive overview

Read-only status for one campaign: what is being migrated, how much is
migrated and **reconciled** (confirmed at the destination), what needs
attention, and when it will finish. No page in this workspace changes data.

![Executive overview for "CRS cutover wave 1"](docs/images/readme/executive-overview.png)

1. Sign in as any user (a `viewer` sees only this workspace) and pick the
   campaign in the top bar.
2. Open a business object row to see its jobs; **Campaigns** lists every
   campaign's progress.

![Campaigns](docs/images/readme/executive-campaigns.png)

### Activity (audit trail)

Who did what, when, and what changed. Append-only and hash-chained.

![Activity: template change with before/after per field](docs/images/readme/activity.png)

1. **Activity** (administrator).
2. Filter by **Who**, **Item**, **Campaign**, **When** or text; the chips
   **All · Jobs · Templates · Access** are shortcuts. Templates, credentials
   and sign-ins belong to no campaign: pick **All campaigns** to see them.
3. Select an entry: who (name, role, email), when, the item, where from, and
   **What changed** as before/after.
4. **Export CSV** downloads the filtered entries; **Check integrity**
   re-checks the chain.

Every job, template and release also has its own Activity tab. More:
[handbook §11b](docs/USER_HANDBOOK.md#11b-activity-audit-trail).

### Releases between installations

Development, UAT and Production are separate installations. They exchange
templates and plans as **release bundles**: digest-addressed JSON files that
carry definitions and Python transforms, never credentials, data or history.

![Bindings: the logical destination crs-api and secret crs-token mapped to local values](docs/images/readme/releases-bindings.png)

1. **Releases → Bindings**: map logical names (`crs-api`, `crs-token`) to
   this installation's base URL and credential names.
2. **Export and import → Export a release**: tick templates and plans, add
   a label and the commit, **Export and download**.

![Export a release: CRS guest profiles and CRS stays selected](docs/images/readme/releases-export.png)

3. On the target installation (administrator): **Import a release →
   Choose File**. The bundle is verified before anything is stored
   (*ready to import*). **Import**.

![Import a release: bundle verified, ready to import](docs/images/readme/releases-import-verify.png)

4. Open the release. In UAT and Production an administrator **Approve**s it
   first (in Production a different admin from the importer, with UAT
   evidence). Then **Activate**: its versions become the active ones for new
   work. Activating an earlier release again is how you revert.

![Release page: ready, activated, provenance and contents](docs/images/readme/release-detail.png)

The screenshot stack is a Development installation, so its release page says
*Approvals: not required*. The approval step is described in
[docs/promotion.md](docs/promotion.md).

### Administration

Credentials, data keys, machine identities, the AI provider and the license
are under **Settings** (administrators).

**Destination credentials** hold the tokens, API keys and OAuth2 client
secrets templates use. Values are write-only.

![Destination credentials: crs_api_token selected, value hidden, used by CRS guest profiles](docs/images/readme/admin-credentials.png)

1. **Credentials** in the sidebar (or **Settings → Manage credentials**).
2. Select a credential: when it was rotated and by whom, which templates use
   it (**Test** next to each), **Rotate** and **Revoke**.
3. **Add credential**: a name (templates refer to it), an optional type hint
   and the value (for Basic `user:password`, for OAuth2 the client secret).

![Add credential form, value empty](docs/images/readme/admin-credential-add.png)

**Data keys** encrypt, decrypt and tokenize field values (Protect steps). The
platform generates them; nobody can read them.

![Data keys: guest-pii at v2, versions and the template that uses it](docs/images/readme/admin-data-keys.png)

1. **Settings → Manage data keys → Create key** (a name and a label).
2. **Rotate** makes a new current version; older values still decrypt.
   **Revoke** stops every use of the key.

**Service accounts** are identities for agents, the MCP server and CI: a role
plus scoped, expiring API keys.

![Service accounts: an editor account with one key, shown by prefix only](docs/images/readme/admin-service-accounts.png)

1. **Settings → Manage service accounts → New service account**: name, role,
   owner.
2. **Issue key**: a name, an expiry and scopes. The key (`mpk_…`) is shown
   **once**; afterwards only its prefix.
3. **Revoke** a key or **Disable** the account to stop it at once.

**Settings** also holds the **AI mapping provider** (any OpenAI-compatible
endpoint; the key is encrypted, sample rows are PII-redacted) and the
**License** state:

![Settings: notifications, credentials, data keys, service accounts, AI mapping provider, license](docs/images/readme/admin-settings.png)

**Users and roles.** There is no users page yet. Create people with the admin
CLI inside the API container (roles: `admin`, `editor`, `operator`,
`viewer`):

```bash
docker compose -f infra/docker-compose.yml exec -T api /app/migration-admin \
  create-user --org 1 --email dana@example.com --role editor --password '<a strong password>'
```

### Agents and automation (MCP)

AI agents and CI pipelines use the same API as people, as a **service
account** with a scoped key, usually through the optional MCP server in
`apps/mcp-server` (stdio or streamable HTTP). It has no UI.

1. Create a service account and issue a key (see
   [Administration](#administration)), or from a shell:

   ```bash
   docker compose -f infra/docker-compose.yml exec -T api /app/migration-admin \
     create-service-account --org 1 --name mcp-agent --role editor \
     --scopes templates:write,python:read,dry_run,files:write,preflight:write,jobs:write,exceptions:read,batches:read \
     --expires-days 90
   ```

2. Build the server (Node.js 20.10+):

   ```bash
   cd apps/mcp-server && npm ci && npm run build
   ```

3. Point your agent host at it (Claude Desktop / Claude Code style):

   ```json
   {
     "mcpServers": {
       "migration-platform": {
         "command": "node",
         "args": ["/path/to/MigrationPlatform/apps/mcp-server/dist/apps/mcp-server/src/index.js"],
         "env": {
           "MIGRATION_API_URL": "http://localhost:8080",
           "MIGRATION_API_KEY": "mpk_…"
         }
       }
     }
   }
   ```

   Or run it as a shared HTTP service:
   `docker compose -f infra/docker-compose.yml --profile mcp up -d mcp`.

Agents can design and validate templates, dry-run, upload, preflight, start
**test** jobs, watch progress and read exceptions. A key can start a **live**
job only on a template version a person published, and everything it does is
in Activity under the service account's name. The tools and the playbook
agents follow: [docs/agents.md](docs/agents.md); running the server:
[docs/install.md](docs/install.md#mcp-server-for-agents-bl-009).

### Observability

The full stack ships metrics, logs and traces.

- **Metrics**: every service exposes Prometheus metrics on port `9464`
  (`/metrics`); Prometheus scrapes them (http://localhost:9090). Useful series:
  `rows_committed_total` (records the destination accepted),
  `destination_quota_*`, `row_chunks_total`.
- **Logs**: structured JSON; Promtail ships container logs to **Loki**.
- **Traces**: OTLP to the OpenTelemetry collector, then **Tempo**.
- **Grafana** (http://localhost:3001) has all three as data sources and four
  provisioned dashboards (Overview, Job Throughput, Python Sandbox,
  Schedules).

![Grafana "Migration Platform — Overview" dashboard](docs/images/readme/grafana-overview.png)

Most dashboard panels currently show *No data*: they query metric names the
services do not export (see [known issues](#current-limits-and-known-issues)).
Until they are fixed, use **Explore** with the exported series:

![Grafana Explore: records committed per second](docs/images/readme/grafana-explore.png)

1. Open Grafana, **Explore**, data source **Prometheus**.
2. Query `sum(rate(rows_committed_total[1m]))` for records committed per
   second; switch the data source to Loki for logs or Tempo for traces.

More: [docs/observability.md](docs/observability.md).

---

## How it works

```mermaid
flowchart LR
  browser["Browser"] --> web["Web UI<br/>Next.js :3000"]
  agent["AI agent / CI"] -.-> mcp["MCP server<br/>(optional)"]
  web --> api["API<br/>Rust :8080"]
  mcp --> api
  api --> pg[("Postgres")]
  api --> minio[("MinIO / S3")]
  api --> redis[("Redis")]
  api --> temporal["Temporal"]
  temporal --> orch["Orchestrator workers<br/>Go"]
  temporal --> tw["Transform worker<br/>Python sandbox"]
  orch --> pg
  orch --> minio
  orch --> redis
  orch --> dest["Destination<br/>HTTP APIs"]
  api -.-> obs["Observability<br/>Prometheus · Loki · Tempo<br/>Grafana :3001"]
  orch -.-> obs
  tw -.-> obs
```

| Component | Path | Job |
|-----------|------|-----|
| Web UI | `apps/web` | Next.js workspaces: jobs, designer, plans, dependencies, settings |
| API | `apps/api` | Rust (axum): auth, templates, files, jobs, plans, releases, audit; admin CLI `migration-admin` |
| Orchestrator | `apps/orchestrator-go` | Go Temporal workers: ingest, row chunks, HTTP calls, packages, plans, watched sources, reconciler |
| Transform worker | `apps/transform-worker` | Python: field pipelines, `$py` and the Python library, in a restricted sandbox |
| MCP server | `apps/mcp-server` | Optional TypeScript server for AI agents |
| Rule schema | `packages/rule-schema` | JSON Schema and validator for templates and release bundles |
| Infra | `infra/` | Compose files, Helm chart (`infra/k8s/helm`), Grafana, Prometheus, Loki, Tempo |

**How a job flows**

1. **Upload.** The browser posts the file to the API, which stores it in
   MinIO by content hash. The API matches it to a template, and a preflight
   checks every record without calling the destination.
2. **Start.** `POST /jobs` records the job and starts a Temporal workflow.
3. **Ingest.** The orchestrator reads the file in batches of 500 and hands
   each batch to a row-chunk activity that any orchestrator replica can run.
4. **Transform.** Field pipelines and Python steps run on the transform
   worker; Protect steps run inside the orchestrator when the call is sent.
5. **Send.** Each call takes a token from the destination's shared quota
   (Redis), goes out with an idempotency key, and its outcome is written to
   Postgres (the operation ledger and the record's row) before the next step.
6. **Watch.** Counts, rate and ETA come from Postgres samples; the job page
   polls them every few seconds.
7. **Finish.** The worker records the final status on every exit and exports
   the results CSV to MinIO; a failed job raises a notification.
   Reconciliation can then check the destination.

More: [docs/architecture.md](docs/architecture.md) and
[ADRs](docs/adr/).

---

## Configuration

Local defaults live in [`infra/docker-compose.yml`](infra/docker-compose.yml);
production settings, upgrades, backups and runbooks are in
[docs/operations.md](docs/operations.md) (Helm chart: `infra/k8s/helm`).
The settings you are most likely to change:

| Variable | Service | What it does |
|----------|---------|--------------|
| `MASTER_KEY` | API, orchestrator | Encrypts stored credentials and data keys. Keep it; change it from the dev value |
| `BRIDGE_TOKEN` | API, orchestrator | Shared secret for the API → orchestrator bridge |
| `DATABASE_URL`, `REDIS_URL`, `TEMPORAL_ADDRESS` | all | Where Postgres, Redis and Temporal are |
| `MINIO_ENDPOINT`, `MINIO_BUCKET`, `MINIO_ACCESS_KEY`, `MINIO_SECRET_KEY` | API, orchestrator | Object storage for uploads and results |
| `LICENSE_ENFORCE`, `LICENSE_FILE`, `LICENSE_SERVER_URL` | API | Licensing ([docs/install.md](docs/install.md)) |
| `INSTALLATION_ENVIRONMENT` | API | `development`, `uat` or `production` (release approval rules) |
| `MAX_UPLOAD_MB` | API | Largest upload (default 512) |
| `SMTP_HOST`, `SMTP_FROM` | API | Enable email notification channels |
| `ADMISSION_MAX_RUNNING` | orchestrator | Cap on running jobs; the rest wait in the priority queue |
| `ROW_CHUNKS`, `ROW_CHUNKS_MAX_ACTIVE` | orchestrator | Spread one job's rows over every replica |
| `DESTINATION_QUOTA_DEFAULT_RPS` | orchestrator | Default destination rate when a template sets none (50/s) |
| `DB_MAX_CONNECTIONS` | orchestrator | Postgres pool size per replica |
| `ALLOW_PRIVATE_DESTINATIONS` | API, orchestrator | Development only: allow private-network destinations |

Security model (auth, secrets, sandbox): [docs/security.md](docs/security.md).

---

## Development and tests

Toolchains for running tests outside Docker: Rust 1.92, Go 1.22+, Python
3.12, Node 20 (web unit tests need 22.18+). Details:
[docs/development.md](docs/development.md).

```bash
make test         # Rust, Go, Python, web, rule schema and MCP server tests
make lint         # the CI linters
make fmt          # format Rust, Go and Python
make harness-up   # stack + test-only destination fixture
make harness-setup && make harness   # end-to-end integrity scenarios
make smoke        # k6 smoke (needs the harness stack and k6)
cd apps/web && npx playwright test   # browser tests against a running stack
```

**Regenerating these screenshots.** On a stack started with
`make harness-up`:

```bash
make seed && make harness-setup
python3 tests/harness/p8_live.py run demo     # role users, CRS jobs and plan
python3 scripts/readme_demo_data.py           # the rest of the synthetic demo data
cd apps/web && README_SHOTS=1 npx playwright test e2e/readme-screenshots.spec.ts
cd ../.. && python3 scripts/compress_png.py docs/images/readme
```

The capture script is
[`apps/web/e2e/readme-screenshots.spec.ts`](apps/web/e2e/readme-screenshots.spec.ts);
it is skipped unless `README_SHOTS=1` is set.

---

## Documentation

| Doc | What it covers |
|-----|----------------|
| [docs/USER_HANDBOOK.md](docs/USER_HANDBOOK.md) | The full user guide: every screen, templates, destinations, jobs, exceptions, schedules, with sample files |
| [docs/PLANS.md](docs/PLANS.md) | Plans: steps, completion rules, how files arrive |
| [docs/scheduling.md](docs/scheduling.md) | Schedules, watched folders, intake priority |
| [docs/connectors.md](docs/connectors.md) | CSV, JSON, XML, Salesforce, watched prefix, SFTP |
| [docs/url-templating.md](docs/url-templating.md) | Path, query, header and `$crypto` values |
| [docs/sampling.md](docs/sampling.md) | Sampling files and type inference |
| [docs/promotion.md](docs/promotion.md) | Release bundles between installations |
| [docs/agents.md](docs/agents.md) | Agents and the MCP server |
| [docs/api.md](docs/api.md) | REST API reference |
| [docs/install.md](docs/install.md) | Licensed installs, trial, MCP server setup |
| [docs/operations.md](docs/operations.md) | Kubernetes, upgrades, backups, day-2 runbooks |
| [docs/runbooks/restore.md](docs/runbooks/restore.md) | Restore from backup |
| [docs/security.md](docs/security.md) | Auth, secrets, data keys, sandbox |
| [docs/observability.md](docs/observability.md) | Metrics, logs, traces, alerts |
| [docs/architecture.md](docs/architecture.md) | Components, job data flow, scaling knobs |
| [docs/adr/](docs/adr/) | Architecture decision records |
| [docs/development.md](docs/development.md) | Toolchain, tests, running services natively |
| [docs/ui/designs/2026-10-30/README.md](docs/ui/designs/2026-10-30/README.md) | Approved UI designs and the owner's UI rules |
| [docs/DEFECTS.md](docs/DEFECTS.md) | Defect log |
| [docs/evidence/P8_QUALIFICATION_2026-11-02.md](docs/evidence/P8_QUALIFICATION_2026-11-02.md) | Live-stack qualification of this release candidate |

---

## Current limits and known issues

Open items from the [defect log](docs/DEFECTS.md), in plain words:

- **Docker Hub images are old (DEF-037).** `rajivravindran/migration-*:demo`
  and `infra/migration-demo-pack.zip` are the 13 August 2026 build. Install
  from source until they are republished.
- **One job tops out near 140 records/s (DEF-031).** Adding orchestrator
  replicas does not make a single job faster; several jobs in parallel do use
  them.
- **A short database outage can fail a large job (DEF-030).** Records whose
  outcome could not be written are marked failed and the job stops. Nothing
  is sent twice; retry the failed records.
- **Helm: Postgres connections are not sized (DEF-029).** At the chart's
  defaults the orchestrator and API pools can exceed the bundled Postgres's
  connection limit. Compose is fixed; for Helm raise `max_connections`, lower
  the pools (`DB_MAX_CONNECTIONS`) or add PgBouncer
  ([operations.md](docs/operations.md#database-connections)).
- **Queued jobs counted as running (DEF-032).** With a running-job cap, the
  All jobs *Running* chip and the capacity bar include jobs still waiting in
  the queue. The queue itself is shown correctly.
- **Old finished jobs say "total not known yet" (DEF-035).** Jobs that
  finished before the upgrade show no total on their page.
- **Grafana dashboards show "No data".** The provisioned dashboards query
  metric names the services do not export (for example
  `migration_job_rows_processed_total`); use Explore with `rows_committed_total`
  meanwhile.

Also by design, today: destinations are HTTP APIs only; watched folders are
polled, not event-driven; exactly-once delivery is only as strong as the
destination's idempotency or lookups; the Python sandbox is RestrictedPython
in a killed child process, not a container. See
[handbook §15](docs/USER_HANDBOOK.md#15-what-this-is-not).

---

## License

Internal. There is no `LICENSE` file in the repository yet; ask the owner
before sharing the code.
