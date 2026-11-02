# Integrity harness

Deterministic, local-only checks that a migration actually reached the
destination exactly as the platform claims. Test-only: nothing here may be
deployed, pointed at real services, or fed real customer data.

| Piece | Path | Purpose |
|---|---|---|
| Destination fixture | `destination/` (Go, stdlib only) | HTTP destination with a durable receipt ledger and deterministic fault switches |
| Synthetic sources | `data/` | Immutable billing CSVs for two tenants (`org-a`, `org-b`), pinned by `SHA256SUMS` |
| Runner | `harness.py` (Python stdlib) | Drives the real API, then reconciles source ↔ platform rows ↔ destination receipts |
| Compose overlay | `../../infra/docker-compose.harness.yml` | Adds `destination-fixture` to the stack network |

## Entry point

```bash
make harness-up      # stack + destination fixture (builds images)
make harness-setup   # idempotent: org A (seed admin) + org B (harness-b@example.test)
make harness         # run every scenario; non-zero exit on any failure
make harness-unit    # fixture + reconciler unit tests, no stack required
```

Single scenarios: `python3 tests/harness/harness.py run forced-failure`.
`python3 tests/harness/harness.py list` prints the catalogue. Evidence for each
scenario (job, checks, per-record dispositions, receipt counts, git SHA) is
written to `tests/harness/out/<scenario>.json` (git-ignored).

Prerequisites: Docker with Compose, Python ≥ 3.10, and a license state that
permits job creation (the local dev stack). If Docker, Temporal or the license
are unavailable, record the scenario as **blocked**; never as passed.

## What the reconciler proves

For each run it compares three independent views: source records (by
`external_id`), persisted platform rows (`GET /jobs/:id/rows`, keyed by the
`external_id` inside `row_json`, not by counters) and the destination's receipt
ledger (`GET /_admin/receipts`). Checks:

- every source record has exactly one platform row (row zero included)
- succeeded ⇒ exactly one destination receipt; failed ⇒ none, unless the
  scenario declares the record ambiguous (then at most one)
- no receipt without a source record; no receipt in another tenant
- job terminal status and `totals_json` agree with persisted rows

Equal counts with wrong identities fail (see `test_reconcile.py`).

## Destination fixture

Endpoints used by templates (`http://destination-fixture:8099` inside the
compose network):

- `POST /v1/{entity}` – body must be a JSON object with a string `external_id`.
  Tenant comes from `X-Tenant`. Returns `201 {"id", "entity", "external_id", "receipt_seq"}`.
- `GET /v1/{entity}?external_id=…`, `GET /v1/{entity}/{id}` – read-back/lookup
  (also answer `HEAD`, which Test connection uses).
- `POST /oauth/token` – OAuth2 client-credentials token endpoint, on when
  `oauth_client_id` is configured. Accepts `client_secret_basic` and
  `client_secret_post`; wrong credentials get `401 {"error":"invalid_client"}`.
  While it is on, the `/v1` routes accept only a bearer token it issued that
  has not expired, been revoked or used up (`oauth_token_max_uses`).

Admin API (host: `http://localhost:18099`):

| Call | Effect |
|---|---|
| `POST /_admin/reset` | truncate ledger, clear attempts, faults and OAuth2 tokens |
| `PUT /_admin/config` | `{"idempotency": bool, "unique_business_key": bool, "required_token": "...", "idempotency_header": "Idempotency-Key", "oauth_client_id": "...", "oauth_client_secret": "...", "oauth_expires_in": 3600, "oauth_token_max_uses": 0}` |
| `GET /_admin/oauth` | token requests (client auth, scope, outcome) and the issued tokens (test-only, for leak checks) |
| `POST /_admin/oauth/revoke` | revoke every issued token now |
| `PUT /_admin/faults` | replace fault rules (see below) |
| `GET /_admin/receipts?tenant=&entity=&external_id=` | durable writes |
| `GET /_admin/attempts` | every request and its outcome |

Fault rule: `{"id", "tenant"?, "entity"?, "external_id"?, "action", "status"?, "times"?, "delay_ms"?}`.
Empty match fields match anything; `times: 0` means unlimited. Actions:

| Action | Writes? | Client sees |
|---|---|---|
| `reject` | no | `status` (default 422) |
| `throttle` | no | 429 + `Retry-After: 1` |
| `server_error` | no | `status` (default 500) |
| `timeout_before_write` | no | nothing until `delay_ms` (default 30s), then 504 |
| `commit_then_disconnect` | **yes** | connection closed with no response |

With `idempotency: true`, a repeated `Idempotency-Key` for the same tenant and
payload replays the original receipt (200, `Idempotent-Replayed: true`) without
consuming fault budget; the same key with a different payload is a 422. With
`idempotency: false` every write is a new effect, which is how a destination
that ignores the header behaves.

## Scenarios

| Name | Proves |
|---|---|
| `ordinary` | 40 records → 40 rows → 40 receipts, identities match |
| `forced-failure` | rejected records (including row 0) are failed with zero receipts; job is `failed` |
| `throttle-recovers` | two 429s then success → exactly one receipt |
| `destination-auth` | `secretRef`: missing, other-org, rotated and revoked secrets; values never in history or logs |
| `destination-oauth2` | `oauth2_client`: one cached token per job; tokens expiring mid-job are refreshed (one refused request each); a wrong client secret fails rows with `OAuth2 token request failed: 401 invalid_client` and a revoked one with "not available", nothing sent; Test connection never writes; client secrets and issued tokens absent from history, rows and logs. Needs the overlay's `ALLOW_PRIVATE_DESTINATIONS` on the API (http token URL) |

`python3 tests/harness/harness.py list` prints the full catalogue. The P0
live-stack scenarios (evidence: `docs/evidence/P0_LIVE_2026-10-22.md`) inject
faults with `docker compose pause/kill/stop`, `mc`, the Temporal CLI and a
test-only Postgres trigger that is dropped before the scenario returns. They
assume the overlay's short reconciler timings and must not share the stack
with other runs:

| Name | Proves |
|---|---|
| `batch-stage-verdicts` | A1: empty, errored and cancelled stage children fail their stage with the persisted verdict; dependents of a failed stage never run |
| `batch-lifecycle-live` | A2: an ambiguous batch start stays pending and converges (never-started and started-unacknowledged branches); a terminated parent is finalized by the reconciler |
| `pause-live` | A3: pause acknowledged at a row boundary (no destination calls after); a failed API status write is converged by the reconciler |
| `two-schedules-redelivery` | A4: two schedules over one watched connector execute once each; repeat triggers and a lost cursor start nothing |
| `archive-overwrite` | F3: archive overwritten before unpack is quarantined; staged file overwritten before its stage fails that stage only |
| `long-chain` | F4: 10-step chain through two continue-as-new, then input ending exactly at the continuation boundary (slow: ~1h) |

`continue-as-new` and `long-chain` need the per-row workflow path: with row
chunks (the default) these inputs never reach the history budget, so the
scenarios fail their "continued as new" checks. Run them with the
orchestrator's `ROW_CHUNKS=off`, for example with an override file that sets
it and `HARNESS_COMPOSE="docker compose -f infra/docker-compose.yml -f
infra/docker-compose.harness.yml -f <override>"` (P8 record, section 1).
| `export-race` | F5: export racing a row retry is fenced; published `exports/<rev>/` files and export status stay current |
| `from-start-redelivery` | F1: from-start resend whose activity completion is lost (Temporal frozen, worker killed) is replayed, not re-sent |

Later roadmap tasks (R01, R03–R05, R07) add scenarios here rather than
building separate harnesses.

## Changing fixtures

`python3 tests/harness/data/generate.py` regenerates the CSVs and
`SHA256SUMS` deterministically. The runner refuses to start when a file does
not match its checksum, so edits are always deliberate and reviewed.
