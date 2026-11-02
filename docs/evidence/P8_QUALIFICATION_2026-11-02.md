# P8 whole-product qualification on the live stack (2 November 2026)

First run of everything merged since 22 October on the integrated Compose
stack (Temporal, orchestrator workers, transform worker, MinIO, Postgres,
Redis, web) and in a real browser. Status vocabulary as in
`R07_INTEGRITY.md`: **verified on the live stack** only where the check below
was executed here and passed. This is a local qualification of a release
candidate; it does not approve production use (see "What still needs the
product owner").

## Environment and code under test

| Item | Value |
|---|---|
| Release candidate | branch `worktree-agent-a9501f627eaed5af8`: `plans-dependency-graph` at `b500545` (P8 hygiene merge) merged with this run's fixes in `2241651`, then three more fixes found on it: `fe81919` (DEF-029, orchestrator pool, Compose Postgres), `29be63d` (DEF-033, web CSS), `2b4a4da` (DEF-036, API upload limit). Application code is final at `2b4a4da`; later commits are evidence and docs only |
| Started from | `80ea3c3` (integration commit); fixes committed as `401f486`, `8a8ce7d`, `7285506`, `e697fc5`, merged with `b500545` in `2241651` |
| Which checks ran on which code | P8 checks a, b, d–k and `jobs-live` on `2241651`; throughput, harness CI (second run), P0 scenarios, continuations, k6 on `fe81919`; Playwright suite and the P8 UI spec on `29be63d`; backup/restore and the upgrade on `29be63d`; the DEF-036 upload and the demo data on `2b4a4da`. The later fixes touch only the pool size, `.sr-only` CSS and the upload body limit |
| Machine | 12-core x86-64 laptop, 31 GiB RAM, Linux 5.15, Docker 27.3.1, Compose v2.29.7 |
| Stack | `docker compose -f infra/docker-compose.yml -f infra/docker-compose.harness.yml`, project `mpp8` (`COMPOSE_PROJECT_NAME`, so the owner's own `migration-platform` volumes were not touched); images built from the tree above (`mpp8-api 7447437a6174`, `mpp8-orchestrator d000e17dee07`, `mpp8-web d50cdc44d3a1`, `mpp8-transform-worker 2b9e28fe426e`); Temporal `temporalio/auto-setup:1.25.2`, Postgres 16, MinIO `RELEASE.2024-10-13T13-34-11Z` |
| Seed | `./scripts/seed.sh` then `python3 tests/harness/harness.py setup`, as the compose-smoke CI job |
| Tools | Python 3.10, Node 24.11, Go 1.24.7, Rust 1.92, Playwright 1.59.1 (Chromium 147 headless), k6 v0.54.0 (installed user-locally in `~/.local/bin`) |
| Destination | the harness destination fixture (`tests/harness/destination`), `http://destination-fixture:8099` |
| Drivers | `tests/harness/harness.py` (integrity scenarios), `tests/harness/p8_live.py` (this record's checks a–k), `apps/web/e2e/layout.spec.ts` and `apps/web/e2e/p8-live.spec.ts` (browser), `apps/mcp-server/scripts/live-check.mjs` (MCP over stdio and HTTP), `tests/load/smoke_laptop.js` (k6) |
| Raw evidence | `docs/evidence/raw/P8_2026-11-02/` (every scenario and check as JSON, logs); screenshots in `docs/evidence/p8/` |

## Summary

| # | Check | Result |
|---|---|---|
| 1 | Harness CI scenario set (`make harness-ci`, 13 scenarios) | **pass 13/13** on the release candidate (first run on `80ea3c3`: 11/13, DEF-019) |
| 1 | `destination-oauth2` | **pass** |
| 1 | Remaining harness scenarios (`continue-as-new` and the eight P0 live scenarios) | **pass** (continuation scenarios with `ROW_CHUNKS=off`) |
| 1 | k6 smoke (as the CI step) | **pass** after DEF-026 (the old script never ran and exited 0) |
| 1 | Playwright e2e suite | **pass** after DEF-028 |
| 2 | Browser layout: every sidebar page of every workspace + job page, designer, Python library, dependencies, data keys, service accounts, destination credentials; 1440×900 and 1280×800; light and dark; Executive read-only | **pass** after DEF-018, DEF-021, DEF-027 |
| 3a | Jobs: upload CSV/JSON/XML/.tar.gz with auto-match; live x of y, %, rate, ETA; Running now + capacity; exceptions by cause + bulk retry | **pass** (after DEF-022, DEF-023) |
| 3b | Designer: builtin + inline Python + imported library steps arrive transformed with row chunks on (DEF-017); phone sampled as text (DEF-007) | **pass** |
| 3c | Throughput, 20,000 independent rows on 1, 2 and 4 replicas | every row exactly once; 140 / 146 / 138 rows/s — no gain from replicas (**DEF-031 open**); needed DEF-025, DEF-029 |
| 3d | OAuth2 client credentials, expiry and refresh, Test connection; designer save keeps auth, idempotency header and quota (DEF-013/014) | **pass** |
| 3e | Activity with before/after; versions, make active, Run again (DEF-015/016); Executive numbers (DEF-003/004/005) | **pass** after DEF-020 |
| 3f | P4 cross-package prerequisites; ambiguous and missing providers; invalidation | **pass** after DEF-024 |
| 3g | R10 `$lookup`: children blocked, released when the parent lands; moved parent link flagged | **pass** |
| 3h | BL-005 data keys: ciphertext at the destination, no plaintext in job views, decrypt later, tokens stable across rotation | **pass** |
| 3i | BL-007 admission queue, `ADMISSION_MAX_RUNNING=1`, P0/P1/P2 | **pass** |
| 3j | BL-009 service account key; MCP over stdio and HTTP; live job refused on an unapproved version | **pass** |
| 3k | Notifications (signed webhook) and reconciliation evidence download | **pass** |
| 4 | Fresh install per `docs/install.md` | works, but installs the 13 Aug 2026 Hub images, not this release (**DEF-037 open**); the release candidate installs fresh from source |
| 4 | Upgrade `1cb02cf` → release candidate | **pass** (31 migrations; old data intact, viewable, re-runnable) |
| 5 | Backup and restore per `docs/runbooks/restore.md` | **pass** on Compose after DEF-034 (runbook) |

Defects found: DEF-018 to DEF-037 (section 6); all fixed except those marked
open there.

## 1. Stack bring-up, harness, k6 and the e2e suite

Brought up exactly as the compose-smoke job:
`docker compose -f infra/docker-compose.yml -f infra/docker-compose.harness.yml up -d --build`
(first build 13 min 47 s), `curl /healthz`, fixture `/_admin/healthz`,
`./scripts/seed.sh`, `python3 tests/harness/harness.py setup`.

| Suite | Result on the release candidate |
|---|---|
| `make harness-ci` (13 scenarios) | **13/13 pass** (run twice on the final images). First run on `80ea3c3`: 11/13 — `ingest-failure` and `terminated-workflow` failed only because the check compared the whole `totals_json` (DEF-019) |
| `destination-oauth2` | **pass** |
| P0 live scenarios `batch-stage-verdicts`, `batch-lifecycle-live`, `pause-live`, `two-schedules-redelivery`, `archive-overwrite`, `export-race`, `from-start-redelivery` | **pass** (`two-schedules-redelivery` after the same counter-only fix) |
| `continue-as-new` | **pass** with `ROW_CHUNKS=off` (252 s). With row chunks on (default) it fails its "continued as new" check: a 1,250-row job needs no continuation any more (DEF-019 note) |
| `long-chain` (F4) | **pass** with `ROW_CHUNKS=off` (987 s: 10-step chain, two continuations, input ending exactly at the boundary). With row chunks the 260-row probe used 104 history events and never continued (the scenario's premise; DEF-019 note) |
| k6 `smoke_laptop.js` as the CI step | **pass** (7/7 checks, 1,000 rows, job 19.1 s) after DEF-026; the script on `80ea3c3` threw `open() is only available in the init stage`, ran no check and exited 0 |
| Playwright, all specs (`npx playwright test`, as CI) | **25/25 pass** (5 existing specs after DEF-028, 20 layout tests); `p8-live.spec.ts` with `P8_LIVE=1`: **4/4 pass**, queue test **pass** with `P8_QUEUE=1` |

Unit and route suites after every fix: Rust `cargo test` (lib + schema) and
`cargo test --test jobs_ui -- --ignored` (8/8, includes the two new route
tests), `cargo fmt --check`, `cargo clippy --all-targets -D warnings`; Go
`go vet ./...`, `go test ./...` (all packages); web `npm test` (11),
`npm run test:unit` (23), `npm run lint`, `npm run build`, `tsc --noEmit`;
harness `test_reconcile.py` (19). The full Rust Docker route suite
(`cargo test --tests -- --ignored`) is in section 7.

## 2. Browser layout check (`apps/web/e2e/layout.spec.ts`)

For each workspace (operator, designer, coordinator, executive,
administrator) the spec reads the sidebar's links from the page and opens
every one, plus the job page, template designer, its Versions and Activity
views, Python library, dependency graph, data keys, service accounts,
destination credentials and notification settings; at 1440×900 and
1280×800, light and dark (20 tests, 210 page loads). It asserts no vertical
or horizontal page scroll (`scrollHeight ≤ innerHeight`,
`scrollWidth ≤ innerWidth`), no "page could not be found", the chosen theme
applied, and in the Executive workspace no button or link with a
data-changing verb plus the Read-only pill. When a page scrolls it names the
elements that end below the window.

| Run | Result |
|---|---|
| First run on `80ea3c3` | operator, coordinator, executive pass; designer and admin fail: `/releases` 1,422–1,442 px tall (DEF-021); admin **Credentials** → 404 (DEF-018) |
| After those fixes | Executive 1280×800 804 px (DEF-027, screen-reader table) |
| Final (with 4 notification channels present) | Settings → Notifications 973 px (DEF-033, same cause) → fixed application-wide → **20/20 pass** |

Executive workspace: no action buttons on Overview or Campaigns in any
viewport or theme; the Read-only pill is shown. Screenshots (256-colour PNG,
1.6 MB in all): `docs/evidence/p8/layout-*.png` (22 pages) and
`docs/evidence/p8/live-*.png` (11 live-check screens, including `live-job-running.png`: 124 of 100,000 · 0.1 %, ETA 2 d 2 h, 0.58/s).

## 3. End-to-end checks on the live stack (`tests/harness/p8_live.py`)

Each check creates its own templates, files and tenant on the destination
fixture, and compares what the fixture durably received with what the
platform reports. Final runs on the release candidate; job and template ids
are in the raw JSON.

### 3a. Jobs

| What | Result |
|---|---|
| Upload a file, in Chromium (`p8-live.spec.ts`): a CSV, a JSON array and an XML file (record tag `rate…`, attribute `@code`) are each matched to their own template automatically ("Matched automatically"), the template can be changed; a `.tar.gz` package with a v1 manifest lists each file with its own template (`guests.csv` → CSV template, `bookings.json` → JSON template) and starts as a package | **pass** — screenshots `upload-automatch-{csv,json,xml}.png`, `upload-package.png` |
| A 400-row CSV started from the dialog: the job page shows "x of 400 · %", ETA and rate while running; with DEF-022 fixed the band reads 400 of 400 within 3 s of the Succeeded chip | **pass** — `job-live-progress.png`, `job-finished.png` |
| Three 1,500-row independent-row jobs sharing one 30 rows/s destination quota (`jobs-live`): the total ("x of 1,500") was known after **2.0 s**; rate and ETA first shown at **26 s** (earlier runs: 24 s and 35 s; the DEF-008 target is 30 s); ETA at 30–38 s predicted the finish within **4.2 %**; finished in **145.5 s** (ideal 150 s at 30 rows/s; 4,500 receipts, each record exactly once) | **pass** |
| Running now listed the three jobs side by side; destination capacity showed the declared 30/s limit shared by the three jobs with each one's share (`jobs-running-now.png`: "p8-live-… · limit 30/s · 99 % used — shared by 3 jobs", 9.88 / 9.56 / 10.1 rows/s) | **pass** |
| Before DEF-023 the same run took 202 s; after the first minute the jobs' rates fell to 0.0, 0.18 and 2.7 rows/s with chunks on attempt 7–8 ("activity Heartbeat timeout") | fixed, DEF-023 |
| Exceptions: a 30-record job with 6 records rejected 422, 8 rejected 409 and 3 answered 503. Exceptions grouped them by cause (422, 409, 503, each across the jobs that had it, with a suggested fix); bulk retry of the 409 cause after the cause was removed succeeded all 8 with exactly one receipt each; the 422 records stayed failed; the 503 records are **unresolved** (the destination may have applied them) and bulk retry refused them with that reason, sending nothing | **pass** |

### 3b. Designer pipelines (DEF-006, DEF-017) and sampling (DEF-007)

A Python module was imported (`POST /python-modules`, two functions
`normalize_phone(value, row, default_country="PT")` and `initials`), and a
template mapped 60 rows with `builtin.trim`, `title`, `uppercase`, `join`,
inline Python (`result = ' '.join(value.split()).title()`), the two library
functions and `builtin.date_format`. Row chunks were on (the default). The
job ran on the per-row workflow path (`execution.mode: workflow`, the DEF-017
rule) and **every value arrived transformed**: for example
`{"first_name": "Ana Maria1", "last_name": "SILVA1", "display": "Ana Maria1 Silva1", "initials": "AMS", "phone": "+351912345001", "arrival": "02/11/2026", "source": "crs"}`
from `"  ana maria1 "`, `"silva1 "`, `"0912345001"`, `"2026-11-02"`. 60
receipts, one per record. Sampling a CSV with `+351912345678`, `0912345678`,
`007` / `012` and `2, 1, 3` typed phone **string**, code **string**, adults
**integer**.

### 3c. Throughput

One 20,000-row CSV, a template with `execution.rows: independent`,
`maxParallelRows: 64` and a destination quota of 5,000/s (so the engine, not
the quota, is the limit), `ROW_CHUNKS` on (default), destination fixture
answering at once. Replicas set with `docker compose up -d --scale
orchestrator=N` (needed DEF-025). Each run's every record was checked at the
fixture: 20,000 receipts, 20,000 distinct external ids, no duplicates.

| Replicas | Wall time | Rows/s (wall) | Rows/s (first to last receipt) | Workers that ran chunks | Result |
|---|---|---|---|---|---|
| 1 | 142.7 s | **140.2** | 141.9 | 1 | succeeded, every row exactly once |
| 2 | 136.7 s | **146.3** | 147.3 | 2 | succeeded, every row exactly once |
| 4 | 144.7 s | **138.2** | 140.1 | 4 | succeeded, every row exactly once |

- One job now uses every replica (the DEF-012 symptom is gone) and runs 5–6×
  faster than the 25 rows/s first reported, but **more replicas do not make
  one job faster**: the limit is the per-row outcome commit on the job's row
  in Postgres (DEF-009's analysis). DEF-012 acceptance 1 is not met: logged
  as **DEF-031 (open)**.
- First attempt at 2 and 4 replicas: the jobs **failed** after 14–16 s with
  "FATAL: sorry, too many clients already" (2,765 and 2,822 of 20,000 rows
  done, 24 and 12 rows failed, 7 unresolved; no duplicates): Compose
  Postgres' 100 connections were shared with Temporal and each replica opens
  32 (**DEF-029**, fixed for Compose; open for the Helm chart). How a
  transient database error fails rows and the job is **DEF-030 (open)**.
- With a destination quota the jobs run at the quota: three jobs sharing
  30/s finished 4,500 rows in 145.5 s (check 3a), a 400-row job at 5/s in
  61.5 s; before DEF-023 the shared-quota run collapsed (202 s, rates down to
  0.0 rows/s).
- k6 smoke (CI step): 1,000 rows in 19.1 s.

Not measured: 100,000 or 1,000,000-row runs, worker loss during a live run
(covered by `TestPGChunkRetryAfterWorkerLossSendsNothingTwice` on the real
ledger), Kubernetes pods.

### 3d. Destination credentials (DEF-013, DEF-014)

- `destination-oauth2` harness scenario: one cached token per job, tokens
  expiring mid-job refreshed (one refused request each), wrong client secret
  fails rows with `OAuth2 token request failed: 401 invalid_client`, revoked
  secret "not available", nothing sent; Test connection never writes; client
  secrets and issued tokens absent from history, rows and logs — **pass**.
- In Chromium (`p8-live.spec.ts`): a template with `oauth2_client` auth, an
  `Idempotency-Key` header and a quota opened in the designer; Settings showed
  "Also kept on save: idempotencyHeader … quota …"; **Test connection → Passed**
  against the fixture's token endpoint (`designer-oauth-test-connection.png`);
  an edit (On failure → Continue) and **Save version** produced a new version
  whose destination still has the same `auth`, `idempotencyHeader` and
  `quota`; published, it ran 5 records through OAuth2 to the fixture
  (5 receipts, token issued to the template's client id) — **pass**.

### 3e. Activity, versions, Run again (DEF-015, DEF-016) and Executive numbers (DEF-003/004/005)

- v1 published, job on v1 (8 records), v2 saved with one mapping change and
  published: Versions shows v1 and v2, v2 **active**, summary "1 mapping
  change", change `name → name: no transformation → Upper case`; the
  template's Activity has the same before/after and "now the active version".
- **Make v1 active** (with a reason): the published list returns v1, and
  after DEF-020 so does Upload's auto-match (`best_template_id` = v1; v2 not
  offered).
- **Run again** of the v1 job with v2: a new job on the same `source_ref`
  (no upload), succeeded, with the duplicate warning ("Records already sent by
  job #135 will be sent again …"); the original job's Activity: "Ran job #135
  again as job #136 with … v2 (full run)".
- Executive overview scoped to the check's campaign: the object row names the
  template, last file `crm-customers-….csv`, destination host
  `destination-fixture:8099`, planned 16, migrated 100 %, finished time;
  **reconciled 0 / not yet reconciled 16** before any reconciliation; after a
  clean reconciliation of the first job **reconciled 8 (50 %)**; the hourly and
  daily committed-rows series include the 16 rows of these few-second jobs.

### 3f. P4 cross-package prerequisites (ADR 0008)

In one new campaign, with v2 manifests (checksums, pinned templates):

| Step | Result |
|---|---|
| Package A provides `customers@1`; package B requires it | B **succeeded** on A's completion: claim `source: history`, provider `package:p8-a-…/customers`, provider job and evidence revision recorded |
| The same B submitted the Upload dialog's way (`stages` sent) | before DEF-024: rewritten to a v1 `.zip`, `requires` dropped, ran ungated; after: `manifest_version 2`, requirement and claim kept |
| A package requiring a key nobody provides | not dispatched; stage reason "waiting: nothing has completed nobody-…@1 in this campaign and environment yet" |
| A second package (D) also provides `customers@1`; package E requires it | not dispatched; "blocked: customers-…@1 is provided by more than one qualified completion in this campaign: package p8-d-…/customers (job …) …; package p8-a-…/customers (job …) … Retire the completions that must not count …" |
| Provider F's records disappear; F's reconciliation (read-back) finds 4 missing → discrepancies; package G requires F's key | not dispatched; "blocked: inv-…@1 has no qualified completion: package p8-f-…/customers (job …): its reconciliation (run …) found discrepancies …" |
| A's reconciliation then finds discrepancies too | B's existing claim on A becomes **affected** |
| `GET /dependencies?campaign_id=` | lists the keys with providers, completions and affected counts |

Waiting stages give up after `BatchGateMaxPolls` × 15 s (one hour); the check
terminated them.

### 3g. R10 business-key relationships (ADR 0009)

12 subscriptions run before their 5 customers: every row **blocked**, nothing
sent ("parent customer-… "CN0" has not been migrated in this campaign
(absent)"), job failed with `blocked: 12`; Exceptions grouped them under the
parent cause (retryable). After the customers job, a bulk retry of that group
released all 12, each sent once with its parent's destination id. A
`latest_wins` customer job then re-pointed `CN0`; a reconciliation of the
subscriptions job reported 3 **mismatched, basis relationship** ("parent …
"CN0" links cust_000001 but the confirmed parent is now cust_000018").

### 3h. BL-005 field crypto

Two data keys created (no key material in any response). A 3-step template:
`register` (ssn `$crypto encrypt`, mrn trimmed then `tokenize`), `readBack`
(GET the record), `link` (ssn `decrypt` and mrn `detokenize` from the
read-back). At the fixture: `patients.ssn = mpenc1:1:…` (never the
plaintext), `mrn_token = tok1_…`; `patient_links` has the decrypted ssn and
mrn. The job's row payloads, step requests/responses and attempts show
`<encrypted with KEY>`, `<tokenized with …>`, `<decrypted with …>`,
`<detokenized with …>` and no plaintext ssn. After rotating both keys, a
second job produced **the same tokens** for the same values, ciphertext
`mpenc1:2:…` (new key version), and decryption still worked. (The record as
read, `job_rows.row_json`, still holds the source values: documented as not
built in BL-005.)

### 3i. BL-007 admission queue

Orchestrator recreated with `ADMISSION_MAX_RUNNING=1`,
`ADMISSION_FAIR_SHARE_EVERY=4`, `ADMISSION_POLL_INTERVAL=2s`. A 1,500-row job
held the slot; ten 5-row jobs were submitted ~1.2 s apart with bands P2, P2,
P1, P0, P0, P1, P0, P0, P0, P2. All ten were listed under **Waiting to start**
with places (`jobs-waiting-to-start.png`: "No. 1 … P0 chosen at submission",
the rule in words above the list). Start order (by id 138–147):
**141, 142, 144, 145, 138, 146, 140, 143, 139, 147** — exactly the order the
documented rule (`priority.PickNext`) gives for that queue: the four P0 jobs,
then after four bypasses the oldest P2 (138), then P1 (146), P1 (140), P0
(143), P2 (139), P2 (147).

### 3j. BL-009 service accounts and MCP

An editor service account and a scoped key (`mpk_…`, shown once). The key
created and published its own template; it was refused managing service
accounts (403). `apps/mcp-server/scripts/live-check.mjs` started the built
server over **stdio** and over **streamable HTTP** (caller's own key) and
drove: list tools (22), `whoami` (the service account), `dry_run_template`
(payload returned, nothing sent), `start_job` test execution with an inline
CSV, `get_job_progress` until succeeded, and a **live** `start_job` on the
version the key had published itself — **refused** (403, no person approved
it). Anonymous HTTP calls are refused. Activity names the service account as
the actor. 17/17 checks.

### 3k. Notifications and evidence

A signed webhook channel to a receiver on the host
(`http://host.docker.internal:18555`): **Send test** delivered; a job whose
records were all rejected produced `job.failed`, delivered once with
`X-MP-Event-Id`, `X-MP-Event-Type`, `X-MP-Signature: t=…,v1=…`; deliveries
listed as delivered. Reconciliation evidence of a clean job: the CSV
downloaded (200, `X-Evidence-Sha256`), the first download sealed the rows
section and the stored `evidence_sha256` equals the SHA-256 of the
downloaded bytes, a second download reproduced them byte for byte, and the
JSON bundle (4,420 bytes) carries the same checksum.

## 4. Fresh install and upgrade

### Fresh install following `docs/install.md`

Followed the **Quick start (Docker Hub demo — no git)** exactly, in an empty
directory (the qualification stack stopped, not removed, to free its ports):
`unzip infra/migration-demo-pack.zip`, `cd demo-pack`, `./up.sh`.

| Step | Result |
|---|---|
| `./up.sh` (keys, pull `rajivravindran/migration-*:demo`, `docker compose up -d`, wait for health, seed) | exit 0 in **2 min 32 s**; prints the URLs and `admin@example.com / admin123` |
| Sign in, `/rule-templates`, `/jobs`, web `/`, `/jobs`, `/templates` | 200 |
| What was installed | the **13 August 2026** images (amd64 only): **6** database migrations against the release candidate's 31; `/activity`, `/reports/executive`, `/service-accounts`, `/crypto-keys`, `/dependencies` → 404; web `/settings/data-keys`, `/dependencies` → 404 |

So the documented install works mechanically but **does not install the
release candidate** (**DEF-037, open**: the images must be republished,
`make hub-push` then `make demo-pack`; install.md now warns). Other notes on
the document: `up.sh` seeds whatever answers on `localhost:8080`; the
"compose sketch" for licensed installs refers to a vendor pack and
`ghcr.io/<org>/…:vX.Y.Z` images that do not exist yet; the demo pack's own
`seed.sh` still prints `source_ref` as a Python dict (fixed only in
`scripts/seed.sh`, DEF-026).

The release candidate itself was installed fresh from source at the start of
this run: project `mpp8` on new, empty volumes, all 31 migrations from zero,
`./scripts/seed.sh` and `harness.py setup` as in CI (section 1).

### Upgrade from `1cb02cf` (origin/main, the last released state)

A separate Compose project (`mpup`, its own volumes; host ports reset except
API 28080 and web 23000, so it ran beside the qualification stack) built from
`git archive 1cb02cf`:

1. `1cb02cf` stack up: 10 migrations (`0001`–`0010`). Created with that
   version's own tools and API: organization and admin
   (`migration-admin create-org` / `create-user`), template "Upgrade
   customers (made on 1cb02cf)" with a `builtin.uppercase` preprocess,
   published; job 1 (20 records, **succeeded**) and job 2 (5 records, one
   without an external id, **failed** 4/1) to the destination fixture.
2. `docker compose stop` (volumes kept), then the release candidate's
   compose file and images on the same project: `migrate` printed
   "migrations applied"; `_sqlx_migrations` now has **31 rows, versions 1–36,
   all successful** (every migration file of the release candidate).
3. Checks (`upgrade_after.json`), all **pass**: the 1cb02cf admin signs in;
   the template is intact (published, preprocess kept) and its Versions
   view shows v1 as the active version (back-filled by migration 0030);
   jobs 1 and 2 keep status and counts (20/0, 4/1); the new progress
   endpoint, records page and Activity tab answer for both; the results CSV
   written by 1cb02cf downloads; the Jobs list, default campaign and
   Executive overview include them; **Run again** of job 1 on the old
   template and file succeeded on the new engine; a reconciliation of job 1
   starts.
4. In Chromium against the upgraded web (`live-upgrade-old-job.png`,
   `live-upgrade-jobs-list.png`): the old job's page and the Jobs list render
   with meaningful names. Old jobs say "20 records processed · total not
   known yet" — truthful for data without a counted total, but wrong for a
   finished job (**DEF-035, open, S3**).

## 5. Backup and restore following `docs/runbooks/restore.md`

The runbook is written for Kubernetes and the Helm backup CronJob; Compose
has neither. Each step was translated one to one (the translation is now in
the runbook, DEF-034):

| Runbook step | What was done | Result |
|---|---|---|
| Backup (CronJob) | `pg_dump --format=custom migration` in the Postgres container (2.8 s, 22.5 MiB), uploaded to `s3://migration-backups/pg/migration-20261102T130925Z.dump` with `mc` | ok; sha256 `05d581db…ec36` |
| — | after the backup: one schedule enabled; then a template (143) and a job (197) created **after** the backup | |
| 2. Pause schedules | the runbook's `curl … /schedules | jq` loop | schedule 1 paused, list kept |
| 3. Scale down | `docker compose stop api orchestrator transform-worker` | ok |
| 4. Fetch the dump | `mc cp` from the bucket, `docker cp` into Postgres | same sha256 |
| 5. Restore | `createdb migration_restore`, `pg_restore --clean --if-exists --no-owner --jobs=4` (8.2 s), the runbook's three verify queries (196 jobs, 133,120 rows), rename swap | **the swap was refused** ("database is being accessed by other users": the Postgres exporter); stopping it and repeating the rename worked (DEF-034) |
| 6. Re-run migrations | `docker compose run --rm --no-deps migrate` | "migrations applied" |
| 7. Temporal reset | not needed (same Temporal; workflows after the backup are closed) | — |
| 8. Scale up, resume | `docker compose start …`, the runbook's resume loop | schedule 1 enabled again |
| 9. Validate | below | **pass** |

Validation of the restored installation: jobs **196**, job rows **133,120**,
templates **142**, reconciliation runs **15**, packages **26**, schedules
**1 (enabled)**, highest job id **196** — identical to the snapshot taken at
the backup; audit 1,049 against 1,047 (the runbook's own pause and resume).
Job 197 and template 143, created after the backup, are gone (404). Job 129's
sealed reconciliation evidence downloads with the **same SHA-256** as before
(`c9895a10…0675`), its results file downloads, the activity hash chain
verifies (`ok: true`, 1,034 entries), and an end-to-end job (harness
`ordinary`, 40 records) succeeded on the restored installation.

Not covered by the runbook and not exercised: restoring onto **empty object
storage** or a new machine (uploads, results and exports are not in the
dump; the runbook now says so), Temporal's databases, and the license volume
(`installation-id`; a new one changes the install fingerprint).

## 6. Defects found (details in `docs/DEFECTS.md`)

| ID | Sev | What | Status |
|---|---|---|---|
| DEF-018 | S2 | Admin sidebar **Credentials** (and designer "Manage credentials") opened a 404 | fixed |
| DEF-019 | S2 | Harness CI set red since WS5/R10 (whole-`totals_json` comparison); continue-as-new scenarios assume the per-row path | fixed |
| DEF-020 | S2 | Upload auto-match ran v2 after **Make v1 active** | fixed |
| DEF-021 | S3 | Releases page scrolled | fixed |
| DEF-022 | S3 | Job page showed Succeeded beside a stale 86 % band | fixed |
| DEF-023 | S1 | Row chunks cancelled and retried during destination-quota waits (heartbeat with a row's context); throughput collapsed | fixed |
| DEF-024 | S1 | Upload dialog rewrote a v2 package as v1, dropping its prerequisites (P4 gate bypassed) | fixed |
| DEF-025 | S2 | `--scale orchestrator=N` impossible (fixed host port) | fixed |
| DEF-026 | S2 | k6 smoke never ran yet passed; `make smoke` ran a missing script; seed printed invalid JSON | fixed |
| DEF-027 | S3 | Executive overview scrolled 4 px at 1280×800 | fixed |
| DEF-028 | S2 | Existing Playwright specs failed on the redesigned UI | fixed |
| DEF-029 | S1 | Two replicas exhausted Postgres connections; the job failed | fixed for Compose; **open** for Helm sizing |
| DEF-030 | S2 | A transient database error marks rows failed and fails the job | **open** |
| DEF-031 | S2 | More replicas do not make one job faster (~140 rows/s) | **open** |
| DEF-032 | S3 | "Running" chip counts queued jobs | **open** |
| DEF-033 | S3 | Notifications settings scrolled with several channels | fixed |
| DEF-034 | S3 | Restore runbook: swap blocked by the exporter; storage and Compose missing | fixed (docs) |
| DEF-035 | S3 | Old finished jobs say "total not known yet" | **open** |
| DEF-036 | S1 | Uploads over 2 MB failed (axum default body limit); Helm ingress 1 MB | fixed |
| DEF-037 | S1 | install.md quick start installs the 13 Aug 2026 Hub build | **open** (image push) |

Each fix has a regression test at the level it broke: Rust route tests
(`match_offers_the_active_version_not_the_latest`,
`v2_package_from_the_upload_dialog_keeps_its_manifest`,
`uploads_larger_than_two_megabytes_are_accepted`), Go unit tests
(`TestQuotaWaitHeartbeatsOnlyOutsideRowChunks`,
`TestChunkRowsLeaveHeartbeatsToTheChunk`, `TestPoolConfigSizesThePool`), web
unit test (`lib/nav.test.ts`), harness unit tests (`TotalsAgreeTest`), the
layout and P8 live Playwright specs, and the k6 guard threshold.

## 7. What could not be run, and why

- Run, for completeness: the full Rust Docker route suite
  (`cargo test --tests -- --ignored`, testcontainers Postgres) on the
  release candidate: **90 passed, 0 failed** in 22 test files
  (`raw/P8_2026-11-02/rust-route-suite.txt`), plus the DEF-036 route test
  added afterwards (`jobs_ui`: 9/9).

- **GitHub**: exact-commit CI, the `images.yml` promotion gate and GitHub
  release promotion (P3 bundle round trip between installations via GitHub)
  need a push; this branch is not pushed. Every CI job's commands were run
  locally instead (sections 1 and 7).
- **Kubernetes / Helm**: no cluster here; `helm lint` was not available.
  Multi-pod behaviour, the backup CronJob and Helm upgrade hooks are
  unexercised; the Helm Postgres connection sizing is open (DEF-029).
- **Scale**: no 100,000- or 1,000,000-row run, no worker kill during a live
  run, no long soak; one machine.
- **External integrations**: SMTP email channels, Slack, SFTP, Salesforce,
  real S3/KMS, the optional LLM provider and the vendor license server
  (trial, heartbeat, revocation) were not exercised; licensing ran in the
  default non-enforcing development mode.
- **Retention**: `migration-admin audit-prune` and object-storage lifecycle
  were not exercised.
- **Not a person**: a product owner has not yet used this release candidate
  hands-on (section 8).

## 8. What still needs the product owner

1. **User acceptance on this release candidate** (the same commit): designer,
   operator, coordinator and executive journeys hands-on, in particular the
   upload dialog with real files, the designer's pipelines and Python
   library, the Executive overview, and the open S3 items DEF-032/035.
2. **Push and exact-commit CI on GitHub**, then the image promotion and a
   GitHub release-bundle round trip (Dev → UAT → Prod) between separate
   installations.
3. **Decisions on the open items**: DEF-030 (retry policy for platform
   database errors), DEF-031 (single-job throughput beyond ~140 rows/s:
   batched live counters, a P5 change), DEF-029 Helm sizing (raise
   `max_connections`, smaller pools or PgBouncer), and a numerical
   throughput/SLO target (the production gate still has none).
4. A supported-profile install (Helm on a cluster, or the vendor install
   pack with released images) and its backup/restore, which this Compose run
   cannot stand in for.

## 9. Stack left running

At the coordinator's request the qualification stack (Compose project
`mpp8`, `infra/docker-compose.yml` + `infra/docker-compose.harness.yml`) was
left running with its data for README screenshots, with demo data added by
`python3 tests/harness/p8_live.py run demo` (role users, a "CRS cutover wave
1" campaign, a pipeline template with a Python library step, a published
two-step plan, and a 100,000-row job running at 1 record/s next to a paused
and a cancelled one). Stop it with
`COMPOSE_PROJECT_NAME=mpp8 docker compose -f infra/docker-compose.yml -f infra/docker-compose.harness.yml down`
(add `-v` to delete its data).
