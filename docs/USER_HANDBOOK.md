# Migration Platform — user handbook

This handbook is the operator’s guide: what the product does, how a job
actually runs, how to configure templates/connectors/schedules, and how to
run the sample files in `examples/handbook/`.

It describes **what the software does today**, not an aspirational
architecture. Limits are called out in [§14](#14-what-this-is-not).

---

## Contents

1. [What this product is](#1-what-this-product-is)
2. [Start the stack and log in](#2-start-the-stack-and-log-in)
3. [How a click becomes a migration](#3-how-a-click-becomes-a-migration)
4. [Screens and roles](#4-screens-and-roles)
    - 4a. [Service accounts and agents](#4a-service-accounts-and-agents)
5. [First job (CSV → HTTP)](#5-first-job-csv--http)
6. [JSON and XML sources](#6-json-and-xml-sources)
7. [Templates — the mapping contract](#7-templates--the-mapping-contract)
8. [Preprocess builtins and `$py`](#8-preprocess-builtins-and-py)
    - 8a. [Field pipelines and the Python library](#8a-field-pipelines-and-the-python-library)
    - 8b. [Protecting field values with data keys](#8b-protecting-field-values-with-data-keys)
9. [Destinations, auth, retries, idempotency](#9-destinations-auth-retries-idempotency)
10. [Multi-step chains](#10-multi-step-chains)
    - 10a. [Relationships between records (parents and children)](#10a-relationships-between-records-parents-and-children)
11. [Jobs — watch, pause, retry, export](#11-jobs--watch-pause-retry-export)
    - 11a. [Reconciliation, evidence and exceptions](#11a-reconciliation-evidence-and-exceptions)
    - 11b. [Activity (audit trail)](#11b-activity-audit-trail)
12. [Connectors](#12-connectors)
13. [Schedules, watches, and batches](#13-schedules-watches-and-batches)
14. [License](#14-license)
15. [What this is not](#15-what-this-is-not)
16. [Troubleshooting](#16-troubleshooting)
17. [Reference](#17-reference)

Sample files live in [`examples/handbook/`](../examples/handbook/).

---

## 1. What this product is

A **self-hosted tool** that takes rows from a file (or a watched folder /
SFTP / Salesforce), transforms them, and posts them to **HTTP APIs** — for
example a hotel PMS or CRS.

Typical hospitality story:

1. Export guests from the old PMS as CSV.
2. Design a **template**: lowercase emails, map country codes, POST guest,
   then POST reservation using the first API’s response.
3. Start a **job**. The platform calls the target once per row, stores
   request/response, and lets you retry only the failures.

It is good for **pilots, demos, and small-to-medium cutovers**. It is not
yet reliable for a single job of millions of rows ([§15](#15-what-this-is-not)).

### Pieces you will see

| Piece | URL (local) | Job |
|-------|-------------|-----|
| Web UI | http://localhost:3000 | Design templates, start/watch jobs |
| API | http://localhost:8080 | Auth, templates, files, jobs |
| Temporal UI | http://localhost:8233 | Workflow history (engineers) |
| MinIO | http://localhost:9001 | Uploaded files (`minio` / `minio123`) |
| Grafana | http://localhost:3001 | Metrics (anonymous admin, no login) — full `make up` only |

The UI is a remote control. It does **not** migrate rows. The Rust API
accepts commands; Temporal + Go workers do the work; Python runs
preprocess / `$py` snippets.

```
You (browser)
    → Next.js UI (:3000)
        → Rust API (:8080)     auth, save template, start job
            → Postgres          jobs, templates, row outcomes
            → MinIO             uploaded CSV/JSON/XML
            → Temporal          durable workflow
                → Go worker     ingest → HTTP call → persist
                → Python worker preprocess / $py
            → Redis             live progress → UI stream
```

---

## 2. Start the stack and log in

### From this repo (developers)

```bash
cd /path/to/MigrationPlatform
make up          # first time: builds images (slow)
make seed        # demo org + admin + published template
```

### From the demo pack (no source build)

```bash
cd infra/demo-pack
./up.sh
```

### Login

| Field | Value |
|-------|--------|
| URL | http://localhost:3000/login |
| Email | `admin@example.com` |
| Password | `admin123` |

`make seed` creates that user. Change it before any shared host.

If **Start job** returns `402` / “license required”, open
**Settings → License** and start a trial, or set
`LICENSE_ENFORCE=false` for local development (compose default is off
unless you exported it).

### Other useful URLs

- API health: http://localhost:8080/healthz
- OpenAPI (partial; [api.md](api.md) is the reference): http://localhost:8080/openapi.json

Stop the stack: `make down` (keeps data) or `make nuke` (wipes volumes).

---

## 3. How a click becomes a migration

This is the path you will use 90% of the time.

### Login

1. UI `POST /auth/login` with email/password.
2. API returns a JWT.
3. Browser stores it in `localStorage` as `migration.jwt`.
4. Every later call sends `Authorization: Bearer <token>`.
5. `GET /auth/me` tells the UI your role.

### Start job

1. **Jobs → Upload a file**. The dialog accepts CSV, TSV, JSON, NDJSON,
   XML, or a `.tar.gz` / `.zip` package with a `manifest.json`.
2. Choose or drop the file. The browser posts multipart to the Next.js
   proxy `POST /api/files`, which forwards to `POST /files` on the API; the
   API writes the object to MinIO and returns a `source_ref` (`type=minio`,
   bucket, key, sha256, filename).
3. The dialog asks `POST /templates/match` and preselects the published
   template whose declared columns (CSV), keys (JSON) or record tag and
   fields (XML) best fit the file, saying why ("3 of 3 columns match; 1
   column not used by the template (phone)"). Change it from the dropdown
   if the file is something else. A package lists each file with its own
   template, in run order.
4. Preflight runs automatically for the chosen template (`POST /preflight`,
   see [§7](#preview-fixtures-and-preflight)): records, errors and warnings
   appear in the dialog without calling the destination. The same uploaded
   source is reused for the job.
5. Pick **Test run** (the first 100 records, marked as a test) or **Full
   run**. The footer shows the estimated time from the template's recent
   runs or its settings.
6. **Start job**: UI `POST /jobs` with `{ rule_template_id, source_ref,
   execution_mode, limit_records? }` (a package: `POST /batches` with the
   per-file `stages`).
7. API inserts a `jobs` row and starts Temporal `MigrationWorkflow`.
8. UI opens `/jobs/{id}`.

### While the job runs

For each batch of rows the Go worker:

1. **Ingest** — stream CSV/JSON/XML from MinIO.
2. **Preprocess** — Python sandbox (`builtin.lowercase`, `$py`, …).
3. **Render payload** — `$from` / `$fromResponse` / `$py`.
4. **CallEndpoint** — HTTP to the destination (retries 5xx/429).
5. **PersistOutcome** — upsert `job_rows` (and `job_row_steps` if multi-step).
6. **PublishProgress** — Redis → `GET /jobs/{id}/stream` (SSE) → live counters.

The job page polls `GET /jobs/{id}/progress` every 5 seconds and shows, from
the first seconds of the run, **x of y records · %**, a progress bar, the
ETA (with the clock time it completes), the current rate, elapsed time and
five counters: succeeded, failed, unresolved, in flight and remaining. The
total comes from a count of the file at start; the counts move as rows
settle, not per 500-row chunk. The side column shows records per second
against the destination's limit, the latest failures as they happen and the
run details. Records are paged (10–20 per screen) with filter chips and a
search box, so the page stays the same size for a million-row job.

You can **Pause / Resume / Cancel** from the job page. Those hit
`POST /jobs/{id}/pause|resume|cancel` and become Temporal signals.

When the run ends, however it ends, the worker records the job outcome and
then uploads the results files. See [§11](#how-a-job-reaches-its-final-status).

---

## 4. Screens and roles

The sidebar depends on the **workspace** you pick at the bottom of the
sidebar (your role decides which workspaces you can open). Runs are called
**Jobs** everywhere: the sidebar item **Jobs**, the **Upload a file** button,
and **Job #N** on detail pages. Every workspace that shows Templates also
shows Jobs, so a template you just published is one click from a run.

| Workspace | Sidebar |
|-----------|---------|
| Operator | Overview · Plans · Jobs · Exceptions · Packages · Schedules |
| Coordinator | Overview · Dependencies · Plans · Packages · Jobs · Exceptions |
| Designer | Overview · Templates · Python library · Jobs · Sources · Releases |
| Executive (read-only) | Overview · Campaigns |
| Administrator | Overview · Connections · Credentials · Templates · Jobs · Releases · Activity · Settings |

| Screen | What you do |
|--------|-------------|
| **Overview** | What needs you now in this workspace: counts and recent jobs, paged to the screen |
| **Templates** | Create, edit mapping, publish a version; **Run** opens Upload a file with the template chosen |
| **Jobs** | Running jobs first, then history; **Upload a file** starts one |
| **Packages** | Multi-file archive runs (manifest + stages, `/batches`) |
| **Plans** | Dependency trees designed up front; files run against their steps |
| **Dependencies** | Coordinator: the campaign's dependency graph across packages and plans, what blocks what, and the history behind each dependency |
| **Connections / Sources** | Salesforce / S3 prefix / SFTP / custom HTTP source connections |
| **Schedules** | Cron + connection → recurring or watched-folder runs |
| **Campaigns** | Executive: progress of each campaign; open one to see its overview |
| **Settings** | Optional AI mapping provider; license status / start trial; notifications |

Pages fit one screen at 1280×800 and larger: long lists are split into pages
(Previous / Next at the bottom of the panel) or tabs instead of scrolling the
page. On a phone the page scrolls normally.

### Executive overview

The Executive workspace is **read-only status**; the top bar shows a
**Read-only view** pill and no page offers a button that changes data. The
overview, for the campaign chosen in the top bar, shows:

- **Records planned**, **Migrated** (accepted by the destination),
  **Reconciled**, **Needs attention** (failed + unresolved records) and the
  **Forecast finish**.
- **Reconciled** counts only records a reconciliation confirmed: the
  `matched` rows of each job's current, completed reconciliation run (see
  11a). A job that finished cleanly but was never reconciled counts as
  migrated, *not yet reconciled*, so the figure stays at 0% until someone
  runs a reconciliation.
- **What is being migrated**: one row per business object (template), with
  its source file or file pattern, destination host, planned records,
  migrated and reconciled percentages, status (Complete, Running, Waiting,
  Scheduled, Failed) and when it finished or its ETA. Open a row to see that
  template's jobs.
- **Needs attention**: blocked or failed plan steps and packages with their
  reason, records awaiting correction and stalled or at-risk jobs.
- **Records migrated per day** for the last 7 days (or per hour for the last
  24 hours). Every committed record is counted in the hour it was committed,
  including jobs that finish between two progress samples.

### Roles

| Role | Typical rights |
|------|----------------|
| `admin` | Everything, including users and license trial |
| `editor` | Templates, connectors, start jobs |
| `operator` | Run/pause/retry jobs; not template design |
| `viewer` | Read-only: the Executive workspace only, with no action buttons |

Buttons for actions your role cannot take are hidden (the API refuses them
anyway). The seed user is `admin`.

---

## 4a. Service accounts and agents

An AI agent, a CI pipeline or the MCP server should not sign in as a
person. Give it a **service account** instead: **Settings → Service
accounts** (administrators only).

1. **New service account**: a name (it appears in Activity as the actor of
   everything the account does), a role (same roles as people; agents that
   design and test templates need `editor`, agents that only run approved
   templates `operator`), and a description of who owns it.
2. **Issue key**: a key name (where it will live), an expiry, and the
   **scopes** — which parts of the API the key may call, on top of the
   role. Prefer specific scopes to `*`.
3. Copy the key from the green box and store it in the agent's secret
   store. It starts with `mpk_` and is **shown only once**; afterwards the
   page shows only its prefix (`mpk_AbC123xYz9…`).

The account list shows each account's role, how many keys are active and
when it was last used. Select an account to change its role, see its keys
(scopes, expiry, last used) and:

- **Revoke** a key: anything using it fails on its next request.
- **Disable** the account: all its keys stop at once. **Enable** restores
  them.

Rules the platform enforces for keys:

- A key cannot manage service accounts or keys, whatever its role.
- A key can start a **live** job only on a template version a **person**
  published or activated. Agents run **test** executions; you review the
  version (its JSON, the agent's dry-run and test results) and publish it
  yourself when it is ready for live work.
- Everything a key does is in **Activity**, under the service account's
  name, like a person's actions; issuing and revoking keys are recorded too
  (by prefix — the key itself is never shown or stored).

The agent side — the MCP server, its tools, and the playbook agents
follow (dry-run before a job, test before live, how to read progress and
exceptions, what they must never do) — is in [agents.md](agents.md);
running the MCP server is in [install.md](install.md#mcp-server-for-agents-bl-009).

---

## 5. First job (CSV → HTTP)

Sample file: [`examples/handbook/guests.csv`](../examples/handbook/guests.csv)

```
email,first_name,last_name,country,loyalty_id,check_in,amount
alice@acme.com,Alice,Ng,usa,LOY-1001,2026-09-01,240
...
```

### Option A — use the seeded demo template

After `make seed` there is already a published template
**Demo customer upload** (`email`, `country`, `amount` → `httpbin.org/post`).

That template’s columns are **email, country, amount**. Either:

- upload a 3-column CSV, or
- use `guests.csv` only after you create the handbook template below
  (extra columns are ignored if not in the mapping, but the source schema
  should match what you designed).

### Option B — create the handbook template in the UI

1. **Templates → New**.
2. Name: `Handbook guest → HTTP echo`.
3. Source type: **CSV**, header on, delimiter `,`.
4. Fields: `email` (string), `first_name`, `last_name`, `country`,
   `loyalty_id`, `check_in` (string), `amount` (number).
5. Preprocess:
   - field `email`, function `builtin.lowercase`
   - field `country`, function `builtin.lowercase`
   - field `country`, function `builtin.lookup` with args:

     ```json
     {
       "table": { "usa": "US", "canada": "CA", "uk": "GB", "india": "IN" },
       "default": "XX"
     }
     ```

6. Mapping / payload:

   | Payload key | From |
   |-------------|------|
   | `email` | `email` |
   | `firstName` | `first_name` |
   | `lastName` | `last_name` |
   | `country` | `country` |
   | `loyaltyId` | `loyalty_id` |
   | `checkIn` | `check_in` |
   | `total` | `amount` |

   Dots in a payload key nest it: `guest.email` is sent as
   `{"guest": {"email": …}}`.

7. Destination: method `POST`, URL `https://httpbin.org/post`
   (needs outbound internet from Docker). Optional:
   Idempotency header `Idempotency-Key`.
8. **Save**, then **Publish**. Unpublished templates cannot start jobs.

### Option C — create the template via API

```bash
TOKEN=$(curl -s -X POST http://localhost:8080/auth/login \
  -H 'content-type: application/json' \
  -d '{"email":"admin@example.com","password":"admin123"}' \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')

TID=$(curl -s -X POST http://localhost:8080/rule-templates \
  -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' \
  --data-binary @examples/handbook/templates/guest-httpbin.json \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')

curl -s -X POST "http://localhost:8080/rule-templates/$TID/publish" \
  -H "authorization: Bearer $TOKEN"
echo "published template id=$TID key=guest-httpbin"
```

`template_key` `guest-httpbin` is what a batch `manifest.json` would
resolve (see [§13](#13-schedules-watches-and-batches)).

### Run it

1. **Jobs → Start a job**.
2. Select the published template.
3. Upload `examples/handbook/guests.csv`.
4. **Start job**.
5. On the job page you should see 5 rows **succeeded**, each with a
   request JSON and httpbin’s echoed response.

What you should observe for Alice after preprocess:

```json
{
  "email": "alice@acme.com",
  "firstName": "Alice",
  "lastName": "Ng",
  "country": "US",
  "loyaltyId": "LOY-1001",
  "checkIn": "2026-09-01",
  "total": 240
}
```

`usa` became `US` because of `builtin.lookup` after lowercase.

### Partial failure drill

Upload [`guests-with-errors.csv`](../examples/handbook/guests-with-errors.csv)
against a template that POSTs to an API which rejects `not-an-email`.
httpbin accepts anything, so to *see* a row fail use a destination that
validates, or temporarily point the URL at `https://httpbin.org/status/400`
for a one-off test (every row will fail — useful to practise
**Retry failed**).

---

## 6. JSON and XML sources

### JSON

File: [`examples/handbook/guests.json`](../examples/handbook/guests.json)

- Must be a **top-level array** of objects. An object `{ "guests": [...] }`
  is rejected (`connector.json.expected_array`).
- Create a template with `source.type = json` and the same field names. In the
  designer, **Source file → File type: JSON**, or use **Sample file** on the
  `.json` file, which sets the file type and the fields together.
- **Jobs → Start a job**, upload the `.json` file.

### XML

File: [`examples/handbook/guests.xml`](../examples/handbook/guests.xml)

- Each `<record>...</record>` is one row (default `recordTag` is `record`).
- Child tags become fields (`email`, `first_name`, …).
- Attributes appear as `@attr`; element text as `$text` when mixed.
- Template `source.type = xml` (designer: **File type: XML**, or **Sample file**
  on the `.xml`). Set **Record tag** when rows are not `<record>` elements.

Upload the `.xml` file the same way as CSV.

---

## 7. Templates — the mapping contract

A **rule template** is the versioned JSON document that says: source shape,
preprocess, payload mapping, destination(s), retry.

Only a **published** version can run. Editing creates a new draft; publish
again to cut over new jobs (in-flight jobs keep the version they started
with).

Saving from the designer keeps every destination setting it does not show
(idempotency key and header, quota, delivery policy, lookup, step
description): it merges the canvas onto the loaded template instead of
rebuilding it. The Destination card lists what it is keeping.

### Source

```json
"source": {
  "type": "csv",
  "schema": [
    { "name": "email", "type": "string" },
    { "name": "amount", "type": "number" }
  ],
  "options": { "header": true, "delimiter": "," }
}
```

`type` is one of: `csv`, `json`, `xml`, `salesforce`, `watchedPrefix`.

`options.required` (optional) lists fields that must be present and
non-empty in every record, for example `"required": ["email"]`. Only
preflight checks it; a job does not reject rows for it.

### Mapping expressions

| Expression | Meaning |
|------------|---------|
| `{ "$from": "email" }` | Value from the (preprocessed) row |
| `{ "$literal": "walk-in" }` | Constant |
| `{ "$py": "row['country'][:2]" }` | Python, row in scope |
| `{ "$fromResponse": "createGuest", "path": "$.id" }` | JSONPath into a **previous step** response of the same record |
| `{ "$lookup": { "entity": "customer", "key": { "$from": "customer_number" } } }` | The destination id of a **parent record** another row or job migrated, see §10a |
| `{ "$from": "phone", "$steps": [ … ] }` | A **field pipeline**: the value after each transformation step, see §8a |
| `"plain string"` | Literal (URLs/headers) |

Nested objects are allowed:

```json
"address": {
  "country": { "$from": "country" }
}
```

### Preview, fixtures and preflight

None of these send anything to the destination.

- **Preview** (designer, right column): renders up to 20 sample rows exactly
  as a job would. Preprocessing and `$py` run in the isolated Python worker
  with the same limits as a job, so you see real results and real Python
  errors. For multi-step chains, paste a representative **step response
  fixture** for earlier steps; later `$fromResponse` values read from it. A
  value whose step has no fixture shows as
  `<placeholder: response of STEP at PATH>` with a **placeholder** badge. A
  JSONPath that matches nothing in a fixture is an error, as it would be in a
  job. Steps a job would never reach (an earlier step failed) are marked.
- **Fixtures**: save the current rows and step responses under a name. Tick
  *Use the last preview’s payloads as the expected output* to turn it into a
  test; **Run saved test** renders the saved template version and lists every
  payload path that differs. Fixtures belong to the template, so they can be
  re-run on later versions.
- **Preflight** (Start a job page): scans every record of the uploaded file
  and reports parse errors (record and line), missing or unmapped columns,
  ragged rows, required values that are empty, values that do not match the
  declared field types, preprocessing/Python errors, mapping errors and the
  record count. The summary says what was **not** validated (destination
  acceptance, rows beyond an evaluation limit, response placeholders). A job
  stops reading a file at its first parse error, so preflight says where.
  It runs as an orchestrator workflow; large files take a while and the page
  polls until it finishes.

### Publish checklist

- Source fields match the file header / JSON keys.
- Every `$from` names a real field.
- A preview shows the payloads you expect, with no errors or unexpected
  placeholders, and saved fixtures pass.
- Destination URL is reachable **from the orchestrator container**
  (not “from your laptop”). `localhost` inside Docker is the container
  itself. Use `host.docker.internal` (Desktop) or a public URL.
- Template is **published**.

### Versions and the active version

Every save is a new version (v1, v2, …); a published version never changes.
Each template has one **active version**: the one new uploads, schedules and
plan steps use. Jobs keep the version they started with.

Open a template and choose **Versions** (`/templates/{id}/versions`):

- The list shows each version as **Draft**, **Published** or **Active**,
  who saved it, a one-line summary and how many jobs ran it.
- Select a version to see **what changed from the version before it**
  (mappings added, removed or changed, each field's transformation steps,
  destination address and sign-in type, speed) and the jobs that used it.
- **Make vN active** (editors, admins) asks for a reason; the change and the
  reason appear in Activity. Use it to roll back: make v1 active and the
  next upload and the next scheduled file use v1, while a job already
  running on v4 finishes on v4.
- Publishing a version newer than the active one makes it active.
  Publishing an older draft later does not take over.
- **Run again with vN…** starts a new job on a file from an earlier job of
  this template (see [Run again](#run-again)).

Schedules follow the active version by default. A schedule only keeps the
version it was created with when it is set to pin it
(`schedules.follow_active_version = false`).

---

## 8. Preprocess builtins and `$py`

Preprocess runs **before** mapping. Each step has `id`, `field`, `fn`.

**Always use the `builtin.` prefix.** `fn: "lowercase"` fails in the
worker (`unknown preprocess fn`).

| `fn` | What it does | Useful `args` |
|------|----------------|---------------|
| `builtin.lowercase` / `uppercase` | Case fold | — |
| `builtin.trim` | Strip whitespace | `chars` |
| `builtin.regex_replace` | Regex replace | `pattern`, `replacement`, `ignore_case` |
| `builtin.date_format` | Reformat dates | `input`, `output` (`%Y-%m-%d`) |
| `builtin.lookup` | Map codes | `table`, `default` |
| `builtin.concat` | Join strings | `values`, `separator`, `include_value` |
| `builtin.split` | Split to list | `separator` |
| `builtin.default` | Empty → fallback | `value` |
| `builtin.coerce` | Cast | `to`: `string` / `integer` / `number` / `boolean` |
| `builtin.null_if` | Sentinel → null | `equals` |
| `builtin.hash` | Hash | `algorithm`: md5/sha1/sha256/sha512 |
| `builtin.substring` | Slice | `start`, `end` |
| `python` | Custom | `code` (sandboxed) |

Python preprocess example:

```json
{
  "id": "upper_country",
  "field": "country",
  "fn": "python",
  "code": "result = value.upper() if value else ''"
}
```

The snippet sees `value` (this field) and `row`, and must assign `result`;
a bare `return` is a syntax error.

`$py` in the **payload** is evaluated later, with `row` in scope. Use it
when a builtin is not enough. Keep snippets small; this is not a place
for network I/O.

---

## 8a. Field pipelines and the Python library

The designer shows each destination field as a row: the source value on the
left, the transformations in order with the **value after each step**, and
what is sent on the right. The values come from the sample file (use ‹ › in
the header to walk through the records) and the preview re-runs by itself
after every change; the footer says how many sample records pass.

**Add a step.** Click **+ Step** on a field, then a transformation:

- **Built-in** — Trim spaces, Upper/Lower/Title case, Format date, Map
  values, Join fields, Default if empty, Convert type, Find and replace, Part
  of text, Split text, Empty if equal, Hash. Settings (for example Format
  date *From* and *To*) are in the **Step** panel.
- **Python from the library** — functions of the `.py` files your
  organization imported, with their settings taken from the function's
  parameters.
- **Write Python here** — a snippet for this field only: `value` is the
  value so far, `row` the whole record; assign `result`.

The **Step** panel also shows the step tested on your sample (before → after
for each record, errors in red), and lets you **Move earlier**, **Move
later** or **Remove** the step. A field can read several source fields
(Field panel → *Several fields*): the value is a list, which **Join fields**
turns into one text.

**Import a `.py` file** (designer **Import .py file**, or the **Python
library** page). Write ordinary functions that take `value` and `row` first;
every other parameter becomes a setting with its default:

```python
import re

DIAL_CODES = {"PT": "+351", "JP": "+81"}


def normalize_phone(value, row, default_country="PT"):
    """Phone number in E.164, e.g. +351912345678."""
    digits = re.sub(r"[^0-9+]", "", value or "")
    if not digits.startswith("+"):
        digits = DIAL_CODES[row.get("country") or default_country] + digits.lstrip("0")
    return digits
```

Rules: only `re`, `datetime`, `math`, `decimal`, `json` and `string` can be
imported; no classes, decorators, `global`, names starting with `_`, or
`eval`/`open`/`print`; only imports, constants and functions at the top
level. The upload lists every problem with its line. Each import is a new
**version** that never changes; a template pins the version it uses, so an
updated module never changes a published template until you pick the new
version in the Step panel. The **Python library** page shows each module's
versions, its steps and which templates use it. Releases carry the module
versions their templates use, and an installation that imports the release
gets the same code.

In JSON a pipeline is:

```json
"contact": {"phone": {"$from": "phone", "$steps": [
  {"fn": "builtin.trim"},
  {"lib": {"module": "hotel_helpers", "version": "1.2.0", "function": "normalize_phone"},
   "args": {"default_country": "PT"}}
]}}
```

**Sample file types.** Sampling guesses each column's type. Values with a
leading `+` or `0`, or ten or more digits (phone numbers, zero-padded codes,
account numbers) are `string`, never `integer`. The Field panel shows the
guess and lets you change it.

## 8b. Protecting field values with data keys

Some values must not travel or be stored in the clear: an Aadhaar or
national id going to a downstream API, or an encrypted account id that one
system returns and the next needs in plaintext. A **Protect** step does
this with a **data key** of your organization. The platform generates and
stores the key; nobody, not even an administrator, can read it.

**Create a key (admins).** **Settings → Data keys**
(`/settings/data-keys`) → **Create key**: a name such as `pii-field-key`
and an optional label. The list shows each key's current version, when it
last changed and by whom, which templates use it and whether it is
active. Editors can see the list but not change it.

- **Rotate** makes a new version current. New values use it; values
  protected with earlier versions still decrypt, because every ciphertext
  and token remembers its version.
- **Revoke** stops every use of the key: calls that need it fail with
  "data key … is revoked" and nothing is sent. A revoked name cannot be
  reused. Revoking cannot be undone from the page.

**Add a Protect step.** In the designer click **+ Step** on a body field
and pick one of **Protect · data keys**:

| Step | Use it to | Sends |
|---|---|---|
| **Encrypt** | send a source value encrypted | `mpenc1:2:…` |
| **Tokenize** | send a stable stand-in for a value (the same value always gets the same token for a key) | `tok1_…` |
| **Decrypt** | turn a ciphertext from an earlier call's response back into the value | the value |
| **Detokenize** | turn a token back into the value | the value |

Choose the key in the **Step** panel. The Protect step is always the
last step of the field (other steps you add go before it). For **Decrypt**
or **Detokenize** the value usually comes from an earlier call: in the
**Field** panel choose *The response of an earlier call* and the JSONPath.
For a path parameter, query parameter or header, open the value and use
**Protect with a data key** in the Field panel.

**What you see.** The preview never runs a Protect step: the field shows
`<encrypted with pii-field-key>` (or *tokenized*, *decrypted*,
*detokenized*), and steps before it still show their values. Job records
(the request, the payload and the response) show the same placeholders.
A decrypted value is also removed from the recorded response and from
error messages; tick **Keep in records** on a Decrypt or Detokenize step
only if you need the destination's response exactly as it came.

**Good to know.**

- The key is used only inside the orchestrator at the moment the call is
  sent. It never reaches the browser, the Python sandbox or the job
  history.
- The source record kept for retries (`job_rows.row_json`) still holds the
  source value as read, just like your uploaded file.
- A value that is not a ciphertext or token of the chosen key, or a key
  that is missing or revoked, fails the row before anything is sent.
- In JSON the steps are `{"$crypto": {"op": "encrypt", "keyRef": "pii-field-key", "$from": "aadhaar"}}`;
  see [url-templating.md](url-templating.md#crypto-values-bl-005) and
  [security.md](security.md#field-level-data-keys-crypto-bl-005).

---

## 9. Destinations, auth, retries, idempotency

Destinations today are **HTTP only**.

```json
"destination": {
  "type": "http",
  "method": "POST",
  "url": "https://pms.example.com/v1/guests/{loyaltyId}",
  "pathParams": { "loyaltyId": { "$from": "loyalty_id" } },
  "queryParams": { "region": { "$from": "country" } },
  "headers": { "X-Property": { "$from": "property_code" } },
  "auth": { "type": "bearer", "secretRef": "pms_token" },
  "idempotencyHeader": "Idempotency-Key"
}
```

See [url-templating.md](url-templating.md) for path/query/header rules.
Missing path params **fail the row** (no retry). Missing query/headers
are omitted.

### Auth and destination secrets

`auth.secretRef` names a **destination secret** of your organization.
Nobody can read a value back.

**In the UI (admins):** **Settings → Destination credentials**
(`/settings/destination-credentials`).

- The list shows each credential's name, an optional type hint, when it
  was last rotated and by whom, and which templates use it. It is paged
  and searchable.
- **Add credential**: a name (letters, digits, `_ . -`), an optional type
  hint such as "CRM bearer token", and the value. For Basic auth the value
  is `user:password`; for OAuth2 it is the client secret.
- **Rotate** replaces the value. The next call uses the new one, even in a
  running job.
- **Revoke** (after a confirmation) erases the value. Calls that use it
  fail with "not available" and nothing is sent. Rotating in a new value
  makes it active again.
- Select a credential, then **Test** next to a template that uses it, or
  open **Test with a destination**, to check it before a job runs (see
  *Test connection* below).

Editors can see the list (the designer's credential dropdown uses it) but
cannot change it.

**In the designer (editors and admins):** open the template, pick a step
and use **Destination → Authentication**: *None*, *Bearer token*, *Basic
(user:password)*, *API key header* (with the header name) or *OAuth2 client
credentials* (token URL, client id, optional scope and audience, client
authentication). Pick the credential from the dropdown; a credential the
template names that no longer exists shows as "missing or revoked".
**Test connection** checks the URL and credential without creating
anything. The card also lists the settings it keeps but does not show
("Also kept on save: idempotencyHeader, quota, …"), and a save that would
remove a step's authentication asks first.

**With the API:**

```bash
curl -s -X PUT http://localhost:8080/secrets/pms_token \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"value":"<token from your PMS>", "label":"PMS bearer token"}'
curl -s http://localhost:8080/secrets -H "Authorization: Bearer $TOKEN"   # metadata + used_by, never values
curl -s -X DELETE http://localhost:8080/secrets/pms_token -H "Authorization: Bearer $TOKEN"  # revoke
```

| `auth.type` | What is sent |
|---|---|
| `bearer` | `Authorization: Bearer <value>` |
| `basic` | `Authorization: Basic …`; the value must be `user:password` |
| `api_key` | `X-API-Key: <value>`, or the header named by `headerName` |
| `oauth2_client` | `Authorization: Bearer <access token>` fetched from `tokenUrl` (see below) |

The secret is looked up on every call, so a rotation applies to the next
request, even in a running job. If the secret is missing, revoked or
belongs to another organization, the row fails with "not available" and
nothing is sent. Connector and LLM credentials can't be referenced from a
template. Never paste tokens into the URL or headers.

### OAuth2 client credentials

Many enterprise APIs (Salesforce, Dynamics, Oracle Hospitality OHIP,
Amadeus) issue short-lived tokens from a token endpoint. Store the
**client secret** as a destination credential, then:

```json
"auth": {
  "type": "oauth2_client",
  "tokenUrl": "https://login.example.com/oauth/token",
  "clientId": "migration-platform",
  "secretRef": "crm_client_secret",
  "scope": "contacts.write",
  "audience": "https://api.example.com"
}
```

- `tokenUrl`, `clientId` and `secretRef` are required. `scope` and
  `audience` are optional.
- `tokenUrl` must be `https`. `http` is accepted only when
  `ALLOW_PRIVATE_DESTINATIONS=true` is set on both the API and the
  orchestrator (development only). It must not contain a user or password.
- The token request is a form-encoded `POST` with
  `grant_type=client_credentials`, plus `scope` and `audience` when set.
- The client authenticates with HTTP Basic by default
  (`client_secret_basic`). Set `"clientAuth": "post"` to send `client_id`
  and `client_secret` in the form body instead.
- Each worker caches the token per organization, token URL, client,
  scope and audience until one minute before `expires_in`. When a
  response has no `expires_in`, the token is kept for 5 minutes.
  Concurrent calls share one token request.
- When the destination answers `401`, the token is refreshed once and the
  call is sent once more. A second `401` fails the row. A `401` means the
  destination applied nothing, so this retry is safe.
- When the token request fails, nothing is sent to the destination:
  - A wrong client id or secret fails the row with a clear message, for
    example `OAuth2 token request failed: 401 invalid_client`.
  - A token endpoint that is down (timeout, `408`, `429` or `5xx`) is
    retried like any other call.
- Rotating the client secret takes effect on the next call: a new secret
  fetches a new token.
- The client secret and access tokens are never written to logs,
  workflow history, job rows, results, errors or the audit log. If a
  destination echoes a credential back in a response, it is replaced with
  `[redacted]` before the response is stored.

### Test connection

`POST /destinations/test` (admin or editor) checks a destination and its
credentials before a job runs. It **never creates data**:

- **OAuth2:** only the token request runs, and its result is reported
  (`OAuth2 token request succeeded (status 200); token valid for 3600 s`,
  or `OAuth2 token request failed: 401 invalid_client`).
- **Other auth types (or none):** a `HEAD` is sent to the URL with the
  auth header and the static headers. When `HEAD` is answered `405` or
  `501`, a `GET` is sent instead.
  - `2xx`, `3xx`, `404` or `405`: *Reachable, credentials accepted
    (status N)*.
  - `401` or `403`: *Credentials rejected (status N)*.
  - Anything else: *Destination responded with status N*.

The check runs in the orchestrator, with the same egress client as real
calls, so the private-address guard applies. Redirects are reported, not
followed. Each test is audited (`destination` / `test_connection`) with
the target host and path, the auth type, the credential name and the
verdict. Values are never audited.

### Retries

Template-level:

```json
"retry": {
  "maxAttempts": 5,
  "backoff": "exponential",
  "initialIntervalMs": 1000
}
```

A **4xx** (except 408 and 429) fails the row. It uses no retry budget. A
**429**, or a connection that failed before the request was sent, is
retried. After retries are used up the row is `failed`, and you can
**Retry failed** later.

A **5xx**, a **408**, a timeout, or a connection dropped after the request
was sent means the outcome is unknown: the destination may already have
applied it. What happens next depends on `destination.delivery`.

### Idempotency and delivery policy

The platform computes a stable key from job + row + step + payload and
sends it if you set `idempotencyHeader` (e.g. `Idempotency-Key`).
Setting the header doesn't make re-sending safe. Only the destination's
own behaviour does. Declare that behaviour:

```json
"delivery": { "mode": "idempotent", "idempotencyRetentionHours": 24 }
```

```json
"delivery": { "mode": "lookup", "lookup": {
  "url": "https://pms.example.com/v1/guests",
  "queryParams": { "loyaltyId": { "$from": "loyalty_id" } },
  "foundPath": "$.data[0].id" } }
```

| Mode | When the outcome is unknown | Use when |
|---|---|---|
| `idempotent` | Re-send with the same key, within the retention window | The API documents idempotency-key support (requires `idempotencyHeader`) |
| `lookup` | GET the lookup URL first. A match is the result; otherwise re-send | Records have a business key you can search by |
| `manual` | Stop. The row becomes `unresolved` | Anything else |

Without `delivery`, GET/PUT/DELETE use `idempotent` and POST/PATCH use
`manual`. A create is never re-sent on a guess.

An **`unresolved`** row may or may not exist at the destination. Its chain
stops, the job finishes `failed`, and `totals.unresolved` counts it. Check
the destination. If the record is not there, use **Confirm & retry** on
the row. That sends `{"confirm_not_applied": true}`, and the decision is
audited. A retry without the confirmation returns `409`. **Retry failed**
skips unresolved rows.

---

## 10. Multi-step chains

Hospitality pattern: create guest → create reservation with the guest id.

Ready-made template:
[`examples/handbook/templates/guest-two-step.json`](../examples/handbook/templates/guest-two-step.json)

POST it the same way as [§5 Option C](#option-c--create-the-template-via-api),
then publish, then run `guests.csv`.

The second step reads the first response:

```json
"guestEmail": {
  "$fromResponse": "createGuest",
  "path": "$.json.email"
}
```

httpbin echoes the body under `json`, so that path works for the sample.
A real PMS would be something like `$.data.id`.

### `onFailure`

Per step: `stop` (default) or `continue`.

- `stop` — do not run later steps for that row.
- `continue` — run later steps anyway; the **row** is still `failed` if
  any step failed.

On **Retry** (default): succeeded steps are skipped and their responses
are replayed into `$fromResponse`. **Retry from start** re-fires every
step (dangerous if step 1 is a non-idempotent create).

---

## 10a. Relationships between records (parents and children)

`$fromResponse` (above) passes a value between the calls of **one** record.
When a record must point at a record created by **another** row — a
subscription at its customer, an invoice at its subscription — whether in
the same file, another file of the package or an earlier job, use a record
identity on the parent template and `$lookup` on the child.

**1. Parent template: declare the record identity.** In the designer,
**Settings → Record identity → + Record identity**: the entity name
(`customer`), the business-key field(s) (`customer_number`), the call whose
response carries the new id (default: the last call) and the JSONPath of
that id (`$.id`). In JSON:

```json
"identity": { "entity": "customer", "key": { "$from": "customer_number" }, "idPath": "$.id" }
```

A record is mapped **only after the destination confirmed it** — the call
succeeded and its response was recorded. Rejected or unknown calls never
map a key.

**2. Child template: read the parent.** Select the field (or path
parameter, query value or header), then **Value comes from → A migrated
parent record ($lookup)**: the parent entity, the field(s) of this file
holding the parent's business key, and whether you want the parent's id or
a value from its confirmed response. Tick *A record may have no parent*
when the key can be empty (the top of a hierarchy). In JSON:

```json
"customerId": { "$lookup": { "entity": "customer", "key": { "$from": "customer_number" } } }
```

**What happens when the parent is not there.** The child is **blocked**:
nothing is sent, its status is *Blocked*, and its error says which parent
and why (`parent customer "C-7" has not been migrated in this campaign
(absent)`, `… is failed: status 422: …`, `… is unresolved`). Blocked
records count as not done: the job finishes *failed* until they are
retried. They are retried

- automatically at the end of the job, when their parent was confirmed
  meanwhile (for example a manager later in the same file, or a parent job
  running in parallel);
- with **Retry** on the row, **Retry failed rows** on the job, or
  **Retry** on the *Waiting for a parent record* cause in **Exceptions**.

Order the work so parents come first — put the customers file in an earlier
stage of the package or plan — and children rarely block. If the order is
wrong, a file is re-run or a worker restarts, the links still come out
right: a child is only ever sent with its parent's confirmed id.

**Scope.** Lookups read only parents migrated in the **same organization
and campaign**. Development, UAT and Production are separate installations,
so their keys never mix. Start a new campaign for a fresh migration of the
same data.

**The same key twice** (`identity.onDuplicate`, *Same key twice* in the
designer):

| Setting | A second record with an already migrated key |
|---|---|
| Refuse (default, `fail`) | Not sent; the row fails with `duplicate business key: …` naming the first record. |
| Skip (`first_wins`) | Not sent; the row is *skipped* and the first record stands for it. Use it to re-run a file into the same campaign. |
| Send (`latest_wins`) | Sent; its record replaces the mapping. Children written earlier keep the old link, and reconciliation reports them (below). |

**Checking the links.** Each record keeps the parent ids it was written
with. A reconciliation flags a record whose parent link no longer matches
the confirmed parent as **mismatched** (basis *Parent link*). With a
read-back, add `{"path": "$.customerId", "expect": {"$lookup": {…}}}` to
`verify.compare` to compare the parent id the destination actually holds.

**Inspect the map.** `GET /business-keys?entity=customer&key=C-7` shows a
key's state, destination id and reason; `GET /business-keys/entities`
counts entries per entity (see the API reference).

Previews and preflight do not read the map: a `$lookup` shows as
`<placeholder: destination id of the migrated customer record>`.

---

## 11. Jobs — watch, pause, retry, export

**Jobs** (`/jobs`) opens with **Running now**: every running, starting or
paused job with its destination, progress ("12,480 of 20,000 · 62.4%"),
rate, failures and ETA, refreshed every 5 seconds, and under it a capacity
bar per destination showing how the running jobs share its limit ("mock-crs
· limit 50/s · 97% used — shared by 2 jobs", one colour per job). When one
job slows down because another started, this is where it shows. The limit
is the template's `destination.quota.requestsPerSecond` (the lowest when
several steps share a `quota.key`), or the orchestrator default marked
"(default)". **All jobs** below is history: paged, with status chips that
carry counts, a search box (template, file or `#id`) and a template filter
(`/jobs?template=`).

When the installation limits how many jobs run at once (an operator sets
`ADMISSION_MAX_RUNNING`), jobs that cannot start yet are listed under
**Waiting to start** in the same panel, in the order they will start: their
place ("No. 2"), band (**P0**, **P1**, **P2**), where the band came from,
why, and how long they have waited. Higher bands start first, oldest first
within a band, and every few starts the longest-waiting lower-band job gets
its turn, so nothing waits forever. Running jobs are never stopped to make
room. In **All jobs** a waiting job shows as **Queued**, and every job has
its band in the **Priority** column. On the job page the status reads
"Queued · No. N", the progress band says where it is in the queue, and
**Run details → Priority** says why it has its band and, once started, how
long it waited. See [§13](#priority-of-watched-files) for how a band is
chosen.

Job page (`/jobs/{id}`), one screen with no scrolling:

| Control | API | Effect |
|---------|-----|--------|
| Progress band and counters | `GET /jobs/{id}/progress` | x of y, %, ETA, rate, elapsed; succeeded / failed / unresolved / in flight / remaining |
| Records tab | `GET /jobs/{id}/rows?page=` | Paged; filter chips with counts; search by row number, value or error; a row opens the inspector |
| Activity tab | `GET /jobs/{id}/timeline` | What happened to the job, in words: start, pauses, retries, resolutions, reconciliation |
| Reconciliation tab | see [§11a](#11a-reconciliation-evidence-and-exceptions) | Runs and evidence |
| Records per second | `GET /jobs/{id}/progress` (`series`, `capacity`) | Last 5 minutes against the destination's limit; names the other jobs sharing it |
| Latest failures | `GET /jobs/{id}/rows?status=failed&sort=recent` | Newest failures as they happen; links to Exceptions |
| Live counters (API) | `GET /jobs/{id}/stream` | Redis SSE |
| Step trail | `GET /jobs/{id}/rows/{n}/steps` | Multi-step request/response |
| Pause / Resume | `POST .../pause` / `resume` | Temporal signals; pause needs `running`, resume needs `paused`, otherwise `409` |
| Cancel | `POST .../cancel` | Cancel workflow; allowed while `pending`, `running` or `paused`, otherwise `409` |
| Retry failed | `POST .../retry-failed` | `RetryFailedRowsWorkflow` (failed rows only) |
| Retry one row | `POST .../rows/{n}/retry` | Optional `{ "from_start": true }`; `{ "confirm_not_applied": true }` for an unresolved row |
| Download results | `GET .../results` | CSV of outcomes |
| Download failures | `GET .../results?failed=true` | Failed and unresolved rows |
| Retry export | `POST .../export` | Rebuilds the results files only; no destination calls (`202`) |

Statuses: `pending`, `running`, `paused`, `succeeded`, `failed`,
`cancelled`. A job can finish with some failed or unresolved rows. Inspect
the table; the totals show `failed` and `unresolved`. Row statuses add
`unresolved` (see [§9](#idempotency-and-delivery-policy)).

You can run one retry per job at a time. A retry is refused with `409`
while the job is still pending, running or paused, or while another retry
of the same job is running.

### Run again

**Run again…** on a job (or **Run again with vN…** on a template's Versions
page) starts a **new job on the same file**, without uploading it again, in
the same campaign. Choose the template version (the job's own by default, or
any published version of the same template) and **Test run** or **Full
run**. Operators, editors and admins can do this, the same people who can
start a job. API: `POST /jobs/{id}/rerun`.

Records the earlier job already sent **are sent again**: each job has its own
idempotency keys, so the destination ignores the duplicates only if it
de-duplicates them itself. Run a test first. The new job's Activity records
who ran it again and links to the original job.

### How a job reaches its final status

The worker that runs the job records its outcome. That happens on every
exit: success, a failed ingest or preprocess, a license refusal, and
cancellation. Cleanup still runs after a cancel.

| Final status | Meaning |
|--------------|---------|
| `succeeded` | Every source record has a row and every row succeeded |
| `failed` | At least one row failed or is unresolved, no rows were read, or the job stopped early. When it stopped early, the job page shows the cause in red (`last_error` in the API) |
| `cancelled` | An operator cancelled it. Rows already delivered stay delivered |

A job that stopped early stays `failed` even after you retry its rows.
Row retries cannot cover source records that were never read. Fix the
cause and start a new job.

The API never overwrites a finished job. A very fast job that finishes
before the start request returns keeps its final status.

**Repair.** The orchestrator runs a reconciler every minute. It looks for
jobs that are still `pending`, `running` or `paused` and haven't changed
for 5 minutes, then asks Temporal about their workflow:

| Workflow | Job becomes |
|----------|-------------|
| Running | Unchanged (a `pending` job is marked `running`) |
| Completed without recording the outcome | Status from its rows |
| Cancelled | `cancelled` |
| Failed, terminated or timed out | `failed`, with the reason |
| Not found (never started, or history expired) | `failed` |

Tune it with `RECONCILE_INTERVAL` and `RECONCILE_STALE_AFTER` on the
orchestrator. Repairs show up in the orchestrator log as `job reconciled`
and in the metric `jobs_reconciled_total`.

If a start request times out, the job stays `pending` until the reconciler
learns from Temporal whether the workflow exists. The API does not guess.

Cancel works even if the workflow is already gone: nothing is running, so
the job becomes `cancelled` straight away.

**Results export.** Export is tracked separately from the job outcome
(`export_status`: `pending`, `succeeded` or `failed`). If the upload
fails, the job keeps its status and the page offers **Retry export**,
which rebuilds the files without calling the destination. Until an export
succeeds, downloads are built from the database, so they are never stale.

---

## 11a. Reconciliation, evidence and exceptions

Status: implemented-unverified (R11, R12). Covered by API, Go and database
integration tests; not yet exercised against the live stack or a real
destination.

A finished migration says what the platform *sent*. Reconciliation says what
the destination *holds*: for every source record the job admitted, it
records one verdict.

| Verdict | Meaning |
|---------|---------|
| `matched` | The record is at the destination as expected |
| `missing` | Expected, but rejected, never processed, or not found on read-back |
| `mismatched` | Found, but a compared field differs; a later chain step failed after the record was created; or two records report the same destination id |
| `unverifiable` | The outcome cannot be established (unknown outcome, receipt without an id, read-back error) |

Each verdict also states its **basis**: *receipt only* (the destination's
recorded response; nothing was read back), *read back* (the template's
verification call), or *recorded outcome* (the record has no destination
effect to check). A record retried five times is still one record.

### Run a reconciliation

Open the migration and choose the **Reconciliation** tab (link:
`/jobs/{id}?tab=reconciliation`). The job must be finished.

- **Reconcile receipts** classifies from what the run recorded. It sends
  nothing.
- **Reconcile with read-back** also reads each succeeded or unresolved
  record from the destination with the template's verification call. It is
  available when the template version the job ran declares one. Requests
  are `GET` or `HEAD` only, never carry a body or idempotency key, and are
  rate limited (template `ratePerSecond`, default 2/s, maximum 50/s, and the
  worker's destination budget). Read-back can show that an unresolved
  record was in fact applied, or was not. It does not change the row: the
  decision to retry stays with you.

The result is **Clean** only when every admitted record matched and the
whole source was read. Unresolved or unverifiable records always leave it
at **Discrepancies**.

Each run gets the next **revision**. If a row is retried while a run is in
progress, the run finishes as **Stale** and is not published. After a later
retry, the published run shows **Outdated**: reconcile again.

### Declare identity and verification in the template

```json
"reconciliation": {
  "step": "createContact",
  "idPath": "$.data.id",
  "verify": {
    "method": "GET",
    "url": "https://api.example.com/v1/contacts/{id}",
    "pathParams": { "id": { "$fromResponse": "createContact", "path": "$.data.id" } },
    "foundPath": "$.data.id",
    "compare": [ { "path": "$.data.email", "expect": { "$from": "email" } } ],
    "ratePerSecond": 2
  }
}
```

- `step` is the step whose receipt identifies the record (default: the last
  step); `idPath` extracts its destination id.
- `verify` renders like a destination: `$from` reads the source record (for
  a lookup by business key, use `queryParams`), `$fromResponse` reads a
  step's receipt (lookup by returned id). It reuses that step's `auth`.
- `404`/`410`, or a `foundPath` with no value, means **missing**. Each
  `compare` entry must match its `expect` value as text.

### Evidence

**Evidence CSV** and **Evidence bundle (JSON)** download the selected
revision. The CSV has one line per admitted record, unresolved ones
included. The bundle adds the job and source inventory, the counts, the
frozen reconciliation config, the exception-queue decisions, and SHA-256
checksums. The first download of a completed run *seals* its CSV checksum;
every later download must reproduce it byte for byte, or the platform
refuses it. Checksums detect change; they are not a signature.
`GET /jobs/{id}/evidence` serves only the current revision, and refuses
when rows changed after it ran.

### Exception queue

**Exceptions** (operator and coordinator workspaces, `/exceptions`) lists,
across jobs, every record that needs a decision: `failed`, `unresolved`,
`blocked` (waiting for a parent record, §10a), and the `missing`,
`mismatched` and `unverifiable` records of each job's current
reconciliation. Records are **grouped by cause** — the kind of
exception plus the destination's message with identifiers, e-mail addresses
and numbers replaced, so "422 · email <email> already registered" is one
cause however many records hit it. The causes are on the left, largest
first, each saying which jobs it comes from; the selected cause's records
are on the right, paged, with a **suggested fix** and the actions that fit
it. Scopes: **Open**, **Assigned to me**, **Resolved**. From a job page,
"All N in Exceptions" opens the queue filtered to that job.

- A record's name opens it in the job's row inspector (request, response,
  source and attempts). Correct and retry the record there.
- **Retry all / Retry selected** (failed and blocked records) sends the
  records again with their idempotency keys; a blocked record looks its
  parent up again and stays blocked if the parent is still missing. When every failed row of a job is
  selected, the job retries them in one run; otherwise they are queued and
  sent one row per job at a time. Unresolved records are skipped: check the
  destination and use "Not applied — retry" in the row inspector.
- **Open template** / **Open job** when the fix is in the mapping, the
  credentials or the destination path.
- **Assign to…** gives the records to an admin, editor or operator.
- **Resolve with a reason…** needs a reason. It records your decision in
  the audit log and the evidence bundle. It does **not** retry the records,
  does not confirm that an unresolved call was not applied, and does not
  change the destination.
- Actions apply to the selected records (tick the rows), or to the whole
  cause when none are selected. **Download CSV** exports the cause.
- If someone acted on the record after you loaded the page, your action is
  refused with a conflict; reload and decide again.
- A resolution holds for the evidence it was made against. A new attempt on
  the record, or a different kind of exception, reopens it. **Reopen**
  (with a reason) does so by hand.

Viewers can see the queue and download evidence but cannot assign or
resolve.

---

## 11b. Activity (audit trail)

**Activity** (`/activity`, administrators) answers "who did what, when, and
what changed":

- Filter by person (**Who**), item (**Jobs**, **Templates**, **Credentials**,
  **Releases**, **Sign-ins**, **Users**), period (**When**: today, last 7 or
  30 days, all time, or custom dates) and free text (for example `#48` or a
  credential name). The chips **All · Jobs · Templates · Access** are
  shortcuts.
- The list is paged to fit the screen. Select an entry to see who (name,
  role and email as they were then), when, the item (with a link), where it
  came from (web/API with the IP address, the `migration-admin` CLI, or the
  platform itself) and **what changed**, as before/after pairs: a job's
  status change, a template's mapping changes ("`last_name →
  profile.lastName`: no transformation → Upper case"), the reason given for
  making a version active.
- **Export CSV** downloads the entries that match the filters, e.g. last
  month's activity for an auditor, without database access.
- **Check integrity** re-checks the tamper-evident chain.

Each job, template and release also has its own Activity view that anyone
who can see the item can open (API: `GET /jobs/{id}/activity`,
`/rule-templates/{id}/activity`, `/releases/{id}/activity`; the template's
is at `/templates/{id}/activity`).

Recorded in addition to every create/change/delete: job pause and resume,
sign-ins and failed sign-ins (never the password), file uploads (name, size,
sha256), users created or changed with `migration-admin create-user`,
active-version changes and Run again.

The trail is **append-only**: the database refuses to change or delete
entries, and each entry is hash-chained to the one before it, so an edit
made by bypassing the database rules is detected (`migration-admin
audit-verify --org <id>`). Entries are kept for `AUDIT_RETENTION_DAYS`
(default 7 years) and are only removed when an operator runs `migration-admin
audit-prune --org <id>`, which records that it did.

---

## 12. Connectors

Connectors store **how to reach a source**, not the mapping. Create them
under **Connectors**.

| Kind | When to use | Config highlights |
|------|-------------|-------------------|
| **watched_prefix** | New files land in MinIO/S3 | `bucket`, `prefix` (must start with `orgs/<org id>/`), `glob` (`*.csv` or `*`), `sort` |
| **watched_sftp** | Hotel drops files on SFTP | host, user, path, **staging bucket** (files land in `orgs/<org id>/sftp-landing/`), host key (or insecure flag in dev) |
| **salesforce** | CRM extract | instance URL, OAuth consumer, SOQL; Bulk API for large queries |
| **custom** | HTTP list APIs | base URL + pagination (limited; UI test is SFTP-only today) |

Secrets (SFTP password / private key, Salesforce refresh token) are
encrypted at rest. The **Test** button performs a real connection only
for SFTP today.

A connector is useless until a **Schedule** (or advanced `source_ref`)
points at it. One-off uploads do **not** need a connector.

### Advanced source on Start job

The “Advanced source reference” box sends a JSON `source_ref` that must name
a source your organization owns, e.g. a stored Salesforce connector:

```json
{
  "type": "connector",
  "connector_id": 3,
  "extra": { "soql": "SELECT Id, Email FROM Account" }
}
```

`extra` may only set `soql`, `cursorField` and `cursor`; the endpoint and
credentials come from the connector. `{"source_id": N}` from an upload also
works. File paths, URLs and inline secrets are refused with `400`.

---

## 13. Schedules, watches, and batches

**Schedules** = Temporal cron + a published template + usually a connector.

| Field | Example |
|-------|---------|
| Cron | `*/5 * * * *` (every 5 min), `0 2 * * *` (02:00) |
| Timezone | `Asia/Kolkata`, `UTC` |
| Overlap | `skip` (default), `buffer_one`, `buffer_all`, `cancel_other`, `allow_all` |
| Catch-up | seconds to backfill after downtime (default 3600) |

Watched-prefix / SFTP schedules do **not** start a single
`MigrationWorkflow`. They run `WatchPrefixWorkflow`: list objects, skip
already-seen keys, start **one job per new file**, or **one batch per
archive**.

### Priority of watched files

Each new file or package gets a band: **P0** (first), **P1** (normal) or
**P2** (last). The first of these that applies decides:

1. the schedule's **priority** (`"priority": "P0"` on `POST /schedules`
   or `PUT /schedules/{id}`; `null` clears it);
2. the connector's `priority` (everything it picks up);
3. the connector's `priority_rules`, for example
   `[{"pattern": "*.vip.csv", "priority": "P0"}, {"pattern": "bulk-*", "priority": "P2"}]`
   (first match wins, matched on the file name, then the full path);
4. the file's object metadata `priority` (upload with
   `x-amz-meta-priority: P0`) or an object tag `priority` (MinIO/S3 only);
5. otherwise **P1**.

The band is fixed when the job is recorded. Changing a setting affects
files picked up afterwards. A package's stage jobs take the package's band.
Files you upload yourself take the **priority** you send with `POST /jobs`
(default P1); **Run again** keeps the original job's band unless you send
another. The band only decides which waiting job starts next when the
installation is at its running-job limit; it does not speed up a running
job or change its SLA target (a template's SLA clock starts when the job is
created, so queue time counts). Full rule:
[scheduling](scheduling.md#intake-priority-and-the-admission-queue-bl-007).

### Batch archives

Folder: [`examples/handbook/batch/`](../examples/handbook/batch/)

```
manifest.json
properties.csv
room-types.csv
```

Zip **the files at the zip root** (not a parent folder):

```bash
cd examples/handbook/batch
zip handbook-batch.zip manifest.json properties.csv room-types.csv
```

`manifest.json`:

- `templateKey` must match a **published** `template_key`
  (`property-upsert`, `room-type-upsert` in the sample). Create those
  templates via API with `"template_key": "property-upsert"` — the UI
  otherwise generates `rt_<uuid>`. An archive run against a **plan** may
  leave `templateKey` out; each file then uses its step's default template.
- `dependsOn` → DAG: `room-types` waits for `properties`.
- No `dependsOn` anywhere → stages run in array order.
- `onStageFailure`: `stop` or `continue`.

Drop the zip into the watched prefix (MinIO console → bucket
`migration` → `orgs/<org id>/incoming/`) or configure a schedule on that
prefix with `glob: *` or `*.zip`. Watched prefixes outside your
organization's `orgs/<org id>/` namespace are refused.

Bad archives go to `{prefix}/failed/yyyy/mm/dd/` and show as
**quarantined** on **Packages**.

### Prerequisites from earlier packages (manifest v2)

A version 2 manifest can say what each file **provides** and **requires**
as dependency keys at versions:

```json
{"id": "orders", "path": "orders.csv", "sha256": "…",
 "template": {"key": "orders", "version": 2},
 "requires": [{"key": "customers", "version": "1"}],
 "provides": [{"key": "orders", "version": "1"}]}
```

When another file of the same package provides `customers@1`, the files run
in that order. When none does, the requirement is satisfied by an **earlier
package or plan run in the same campaign and environment** that completed
`customers@1`:

- Only a **qualified** completion counts: the execution succeeded with every
  record succeeded, and no reconciliation of it found discrepancies. If the
  manifest names a plan whose completion policy is *reconciled*, the
  completion also needs a clean reconciliation. Failed, cancelled, partial
  and unresolved executions never count. UAT completions never count in
  Production (separate installations).
- Re-running the same package file supersedes its earlier completion. If two
  *different* packages completed `customers@1`, the file is **blocked** as
  ambiguous until a coordinator reopens the one that must not count.
- A file waiting for a prerequisite shows the reason on the package page
  (Stages and **Prerequisites** tabs). It waits up to an hour, then fails
  with the reason; resubmit the package once the prerequisite is complete.
- The package page's **Prerequisites** tab shows, per file, which completion
  (job and evidence revision) it started on.
- The package is refused at upload when it requires a key the campaign
  provides only at another version (`version mismatch`), or when its
  requirements would form a loop with packages or plans still in progress
  (`cross-package dependency cycle`).

### Dependencies page (coordinator)

**Dependencies** in the Coordinator workspace shows the selected campaign as
a graph — one box per dependency (`customers@1`), arrows from what a file or
plan step requires to what it provides — and the same list as a table for
keyboard use. Every box says its state in words with an icon: *Satisfied*,
*In progress*, *Waiting*, *Blocked*, *Not started*, plus *N affected* when
work started on evidence that was later withdrawn. Search by key, package or
plan; filter by state; tick **Only the path of …** to see what a dependency
waits for and what waits for it.

Selecting a dependency opens its panel:

- **Summary** — required version, why it is (not) satisfied, the qualifying
  completion with links to its job, package or plan run, its reconciliation,
  other versions and errors.
- **Attempts** — every execution that provided it, failed ones too, newest
  first; each link opens that exact job, package or plan.
- **Dependents** — what required it and the evidence each started on.
  **Record investigation** closes an *affected* dependent with a note.
- **Evidence** — each completion and whether it qualifies. **Reopen…**
  (with a reason) stops a completion from counting: waiting work is blocked
  and work that already started on it is marked affected. Nothing already
  written to a destination is changed.

---

## 14. License

Commercial installs set `LICENSE_ENFORCE=true`. Then mutating work
(jobs, schedules, batches) needs a valid trial or commercial file.

| Item | Behaviour |
|------|-----------|
| Trial | 10 days, email-gated, **Settings → License** |
| Binding | Install fingerprint (from durable `installation-id`) |
| Heartbeat | Every 24h; 72h offline grace |
| Commercial | Vendor-signed file → `LICENSE_FILE` or store path; adopted within ~1 minute |

Local `make up` defaults enforcement **off** unless you exported
`LICENSE_ENFORCE`. Details: [install.md](install.md).

---

## 15. What this is not

Be accurate with stakeholders:

| Claim | Reality |
|-------|---------|
| Warehouse / ELT | Destinations are HTTP APIs, not Snowflake/BigQuery |
| Millions of rows in one job | Sequential per-row Temporal activities; history limits bite around low tens of thousands |
| Event-driven S3 | Watches **poll**; object-created events are deferred |
| Exactly-once into any PMS | Only as strong as the target’s idempotency / natural keys |
| High-availability license server | Single SQLite process |
| “Shard fan-out” / circuit breaker | Not implemented. One job is one sequential workflow; retries follow the template policy |
| Isolated `$py` sandbox | RestrictedPython plus a killed child process; no seccomp, no `NPROC=0`. See `docs/security.md` |
| High throughput / 10M-row jobs | Not measured. Sequential HTTP calls; history bounds a single run to low tens of thousands of rows |

Realistic: demos, POCs, and carefully watched hotel cutovers of thousands
of rows. The bottleneck is usually the **target API rate limit**, not the
UI.

---

## 16. Troubleshooting

| Symptom | What to check |
|---------|----------------|
| Cannot log in | `make seed` ran; API http://localhost:8080/healthz |
| No published templates | Publish on the template page |
| `402 license required` | Settings → License, or unset `LICENSE_ENFORCE` |
| Job failed, error `unknown preprocess fn 'lowercase'` | Use `builtin.lowercase` |
| Job stuck `running` or `pending` | The reconciler settles it within `RECONCILE_STALE_AFTER` plus one interval (about 6 minutes by default). Check the orchestrator log for `job reconciled` |
| `400 source_ref must be a JSON object` | Send the object returned by upload, not a string |
| `400 source not found for this organization` | Upload the file again with your own login; uploads are per organization |
| Job failed with `SourceChanged` | The stored object changed after upload, or was re-uploaded to the same name while the job was reading it; upload it again and start a new job |
| Job stopped with `InvalidCheckpoint` | The job could not prove where to resume reading (for example a Salesforce read saved by an older version). It stops rather than skip or repeat rows. Rows already delivered are listed on the job; a new job reads the source from the first row again |
| Rows `unresolved` with "outcome unknown" | The destination may have applied them. Check it, then **Confirm & retry** rows that are missing. To let the platform retry on its own, declare `delivery` ([§9](#idempotency-and-delivery-policy)) |
| Rows fail with "secret … is not available" | Create the destination secret with `PUT /secrets/{name}` (admin), or fix `auth.secretRef`. A revoked secret has to be set again |
| Retry returns `409` | The job is still running, another retry of the job is running, or the row is unresolved and needs `confirm_not_applied` |
| Pause, resume or cancel returns `409` | The job is no longer in a state that allows it; the message says which state it is in |
| Job page says the results export failed | The job's outcome is unaffected. Fix storage (MinIO) and click **Retry export**, or `POST /jobs/{id}/export` |
| All rows fail connection | URL must be reachable from **orchestrator** container; httpbin needs egress |
| `localhost` destination fails | That is the container, not your laptop |
| JSON ingest error `expected_array` | File must start with `[` |
| XML no rows | Use `<record>` or set `recordTag` |
| Upload CORS / huge file | UI already proxies via `/api/files` |
| SSE counters stale | Refresh; Redis down → counters update on next GET `/jobs/{id}` |

Orchestrator logs:

```bash
make logs s=orchestrator
make logs s=api
make logs s=transform-worker
```

Temporal UI (http://localhost:8233) shows workflow id `mig-…` and
activity failures.

---

## 17. Reference

### Sample files

| Path | Purpose |
|------|---------|
| [`examples/handbook/guests.csv`](../examples/handbook/guests.csv) | 5 guests |
| [`examples/handbook/guests.json`](../examples/handbook/guests.json) | Same, JSON array |
| [`examples/handbook/guests.xml`](../examples/handbook/guests.xml) | Same, XML records |
| [`examples/handbook/guests-with-errors.csv`](../examples/handbook/guests-with-errors.csv) | One bad row |
| [`examples/handbook/templates/guest-httpbin.json`](../examples/handbook/templates/guest-httpbin.json) | Create+publish via API |
| [`examples/handbook/templates/guest-two-step.json`](../examples/handbook/templates/guest-two-step.json) | Two-step chain |
| [`examples/handbook/batch/`](../examples/handbook/batch/) | Manifest + two CSVs |

### Related docs

| Doc | Audience |
|-----|----------|
| [install.md](install.md) | Trial / commercial deploy |
| [api.md](api.md) | REST surface |
| [agents.md](agents.md) | AI agents: MCP server tools and the agent playbook |
| [connectors.md](connectors.md) | Connector internals |
| [scheduling.md](scheduling.md) | Cron, overlap, cursors |
| [url-templating.md](url-templating.md) | Path/query/header grammar |
| [architecture.md](architecture.md) | Component diagram (some items are design-intent) |
| [development.md](development.md) | Tests, Makefile |
| [operations.md](operations.md) | Backup / upgrade |
| [security.md](security.md) | JWT, secrets, sandbox |

### Default demo credentials

`admin@example.com` / `admin123` — local only.
