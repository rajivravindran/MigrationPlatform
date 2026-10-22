# Handoff — parallel product-plan build (paused 22 October 2026)

> **Status: complete.** All eight workstreams finished and were merged into
> `plans-dependency-graph` (merge commits `a044554`…`c1f329f`, with the main
> checkout's work committed as `2debf79`, `4cb38c4`, `23ad543`). Every
> suite passes on the merged tree. This file is kept as the record of how
> the build was split; the open items per stage are in
> `PRODUCT_VISION_AND_DELIVERY_PLAN.md`.

Eight workstreams were started in parallel from the product plan
(`PRODUCT_VISION_AND_DELIVERY_PLAN.md`, stages P0–P7). Work was paused on
request. Everything is saved locally; nothing is merged, pushed or published.

Target branch for all work: `plans-dependency-graph` (HEAD `f46cdde`). Every
worktree branch below is based on `f46cdde`.

## At a glance

| # | Workstream | Branch (`worktree-agent-…`) | State | Saved as |
|---|---|---|---|---|
| 1 | P0 live-stack verification | — (main checkout) | **finished** — 8/8 verified live, F5 fixed; evidence `docs/evidence/P0_LIVE_2026-10-22.md` | uncommitted in main checkout (re-run or commit the exact hashed diff to close P0) |
| 2 | P1 campaigns, environments, manifest v2 | `aaf08b9064c12e8f1` | **finished** | `7dc34c4` |
| 3 | UX-04 edit and retry a failed test row | `a602876a42add1c84` | **finished** | `d181e47` |
| 4 | P2 truthful preview and preflight | `aa54bd3fa5c706d3c` | **finished** | `7aa9ebd` |
| 5 | P3 release bundles and promotion | `abadd3159c322727d` | **finished** | `461c932` |
| 6 | P5 coordinated quota (A6) + row parallelism | `ac789033f76de5a7f` | **finished** | `05996a9`, `f91fddb` |
| 7 | P6 reconciliation + exception queue | `a84397a40da6692b2` | **finished** | `a368d6e` |
| 8 | P7 notifications + throughput/ETA | `a024c4c4e2c4c91be` | **finished** | `e5983b9` |

Update (later on 22 October): workstreams 2–8 finished with tested commits
(WIP commits replaced); sections 2–5 and 8 below describe the paused state and
are kept for history. Merge-time reconciliations noted by the agents:
- P1 and P3 both add installation-environment config (`INSTALLATION_ENVIRONMENT`;
  P1 an `installation` table, P3 config + `INSTALLATION_ID`) — unify.
- P1 replaced manifest parsing with `batch.ParsePackage`; re-apply the main
  checkout's `ParsePlanManifest` (optional `templateKey` for plan archives) through it.
- ADRs: P6 uses 0006, P1 uses 0007.
- UX-04 preview shows placeholders for `$py`; wire it to P2's `PreviewWorkflow`.
- P7 has no reconciliation-failed event; add once P6 is merged.
- P2 replaced the dry-run card in `templates/[id]/page.tsx`; merge by hand with
  the user's uncommitted designer changes.
- Light/dark theme (added in the main checkout after the agents finished):
  colours now resolve through CSS variables (`apps/web/tailwind.palette.ts`,
  `lib/theme.tsx`, switch in the top bar). After merging each branch, grep its
  new web files for hard-coded hex (`#[0-9a-fA-F]{6}`, including Tailwind
  arbitrary values like `bg-[#…]`) and theme-specific props such as
  `<Toaster theme="dark">`, and switch them to palette utilities or `useTheme()`.
- Offline cargo builds need `SWAGGER_UI_DOWNLOAD_URL=file://…/target/debug/build/utoipa-swagger-ui-*/out/v5.17.14.zip`.

Worktrees live at `.claude/worktrees/agent-<id>/`. "WIP" commits were made at
pause time and have **not** been validated (tests may not compile or pass).

## Shared rules for every workstream (unchanged from the original brief)

- Commit only on your own worktree branch, local only. Never push, never touch
  `main`. Commit trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Only the P0 workstream may use the compose stack (`make up`, harness overlay,
  restarts). Others: no `docker compose`; throwaway testcontainers are fine.
- Always `DOCKER_CONTEXT=default` (the `desktop-linux` context is dead).
  Go is at `$HOME/.local/go/bin`. Use `CARGO_BUILD_JOBS=3`.
- Web checks need `node_modules`; worktrees symlink
  `apps/web/node_modules -> <main>/apps/web/node_modules` (git-ignored, never commit it).
- Migration numbers are reserved: 0013 P1 · 0014 UX-04 · 0015 P3 · 0016 P6 ·
  0017 P7 · 0018 P5 (unused, quota is in Redis) · 0019 P2.
- Workflow changes must be replay-safe (`workflow.GetVersion`) with replay tests.
- Status vocabulary: `implemented-unverified` until acceptance evidence is
  executed. Update the plan doc and an evidence file honestly.
- Validation per stack: `cargo test -p migration-api --lib` (+ the feature's
  `apps/api/tests/*.rs` with `--ignored` on a throwaway Postgres), `cargo fmt`,
  `go test ./...` + `gofmt` in `apps/orchestrator-go`, `npx tsc --noEmit` and
  `npm run lint` in `apps/web`, vitest in `packages/rule-schema` if the schema changes.

## 1 · P0 live-stack verification (main checkout)

Goal: run the 8 scenarios in `docs/evidence/P0_CLOSURE_2026-10-19.md`
("Still requires the real stack") and fix what they reveal.

Done so far (uncommitted in the main checkout):
- All 8 scenarios added to `tests/harness/harness.py` and documented in
  `tests/harness/README.md`: `batch-stage-verdicts` (A1), `batch-lifecycle-live`
  (A2), `pause-live` (A3), `two-schedules-redelivery` (A4), `archive-overwrite`
  (F3), `long-chain` (F4, ~1 h), `export-race` (F5), `from-start-redelivery` (F1).
- **Real defect found and fixed (F5):** an export racing a row retry could
  publish rows read after the revision moved under the old revision's key.
  `apps/orchestrator-go/internal/activities/export.go` now reads the revision
  and both CSVs from one repeatable-read snapshot. New tests
  `TestPGExportSnapshotIsOneRevision`, `TestPGStaleExportFailureKeepsCurrentExport`.
- `objectstore_integration_test.go` accepts `MP_TEST_S3_ACCESS_KEY/SECRET_KEY`
  so it can run against MinIO.

Not done:
- Per-scenario pass/fail results were not written down before the pause.
  Re-run each scenario: `python3 tests/harness/harness.py list`, then run by name
  (see the README). The overlay's short reconciler timings are required.
- Write `docs/evidence/P0_LIVE_2026-10-22.md` (the README already links it) and
  update the P0 table in `PRODUCT_VISION_AND_DELIVERY_PLAN.md`.
- Clean up harness test data: jobs **131–150** (one was still `running` at pause),
  their sources and MinIO objects. The orchestrator container was rebuilt with
  the export fix; the `destination-fixture` overlay container is up.
- Do not commit in the main checkout without asking: it also holds the user's
  own uncommitted designer / plan-archive fixes (backup:
  `.claude/handoff/designer-and-plan-archive-fixes.patch`).

## 2 · P1 campaigns, environments, manifest v2 — WIP `0827f0a`

Built: migration `0013_campaigns_environments.sql`; `installation.rs`
(environment identity from installation config); `routes/campaigns.rs`;
campaign/environment on jobs, batches, plans; `tests/campaigns.rs`;
Go `internal/batch/package.go` (manifest v2 parser + v1 adapter) with tests;
plan completion scoped by campaign/environment (`internal/plan`,
`activities/plans.go`, `scope_integration_test.go`); `apps/web/lib/campaign.tsx`
and list-page edits.

Stopped at: wiring campaign filters and submission into the web list pages.

Remaining: finish web wiring (campaign/environment context in
`components/shell.tsx` / `lib/workspace.tsx`, show it on job and plan pages,
pick campaign at submission); run all validation; update `docs/PLANS.md`,
`docs/api.md`, plan-doc P1 status; replace the WIP commit with a real one.

## 3 · UX-04 edit and retry a failed test row — WIP `8557e48`

Built (already rebased onto `f46cdde`): migration `0014_test_row_corrections.sql`;
`row_corrections.rs` + `routes/row_corrections.rs` (test-only enforcement,
audited input revisions, preview, single-row retry); `tests/row_corrections.rs`;
orchestrator workflow/activity changes; `components/row-correction.tsx` wired
into the f46cdde row inspector; docs (BACKLOG, plan doc, ADR 0003, api.md, UI doc).

Stopped at: waiting on a background validation run.

Remaining: run cargo / go (including replay — `workflows.go` changed, confirm
it is version-gated) / web checks; fix failures; confirm the chosen
resume-vs-restart retry policy is documented; real commit and report.

## 4 · P2 truthful preview and preflight — `fe6debf` + WIP `e2e95c8`

Built (rebased onto `f46cdde`): migration `0019_preview_fixtures_preflight.sql`;
`routes/fixtures.rs`, `routes/preflight.rs`, real-Python preview via the
transform worker (`workflows/preview.go`, `transforms.py`, `worker.py`);
Go `internal/preflight` + preflight workflow/activity; web
`components/preview/*`, `components/preflight/PreflightPanel.tsx`, small edits
to `templates/[id]/page.tsx` and `jobs/new/page.tsx`; docs.

Stopped at: clean build; running Rust unit tests, then the testcontainers
integration test `tests/preview_preflight.rs`.

Remaining: finish all validation (cargo, go, pytest in the transform-worker
image, web); squash WIP into a real commit; report. Expect a merge conflict
with the user's uncommitted designer changes in `templates/[id]/page.tsx`.

## 5 · P3 release bundles and promotion — WIP `b8a63f4`

Built: migration `0015_release_promotion.sql`; `apps/api/src/releases/`
(bundle format, digest, store), `routes/releases.rs`, admin CLI commands,
`tests/releases.rs`; `release-bundle.schema.json`; `.github/workflows/release-bundle.yml`
(authored only, never run); web `/releases` pages; `docs/promotion.md`.

Stopped at: existing API suites pass (20 tests); was smoke-testing the offline
CLI verifier with no deployment env set.

Remaining: that smoke test; full validation incl. web checks; confirm the
round-trip / tamper / secrets-excluded / missing-binding / idempotent tests
pass; real commit and report. Nothing has been pushed to GitHub.

## 6 · P5 coordinated quota and row parallelism — finished

Commits `05996a9`, `f91fddb`. Evidence: `docs/evidence/P5_QUOTA_ROW_PARALLELISM.md`.
Behaviour change: the interim per-process host limiter now applies only with
`DESTINATION_QUOTA_MODE=off`. Open: 1M-row, multi-pod and measured-throughput
runs; sequential `RetryFailedRowsWorkflow`; no UI for the new template fields.

## 7 · P6 reconciliation and exception queue — finished

Commit `a368d6e`. Migration 0016, `ReconcileJobWorkflow`, `/exceptions`,
evidence sealing, `docs/adr/0006-reconciliation-and-exceptions.md` (check the
ADR number at merge). Open: relationship checks (R10), read-back sampling
(1M rows at 2/s ≈ 6 days), streaming evidence export, cutover approval (R13).

## 8 · P7 notifications and throughput/ETA — WIP `3c3eb30`

Built: migration `0017_notifications_throughput.sql`; `apps/api/src/notifications/`
(dispatcher, transports, monitor, worker, messages); `progress.rs` (throughput/ETA);
`routes/notifications.rs`, `routes/reports.rs`; `tests/notifications.rs`;
Go `expected_rows.go` (+ test); web `settings/notifications`, `lib/progress.ts`,
job page and home-page edits.

Stopped at: `npm install` in the worktree (it has a real, possibly partial
`apps/web/node_modules`; delete it and symlink the main checkout's instead).

Remaining: finish routes for SLA targets if incomplete; full validation; docs
(BACKLOG BL-006/BL-008, api.md, operations/observability, plan-doc status);
real commit and report.

## Merging (after all workstreams finish)

Merge into `plans-dependency-graph` one branch at a time, re-running the full
test set after each. Suggested order: P1 → P5 → P6 → UX-04 → P2 → P3 → P7, then
P0 (main checkout). Known overlap points: `apps/api/src/routes/{mod,jobs}.rs`,
`lib.rs`, `apps/web/app/jobs/[id]/page.tsx`, `apps/web/app/page.tsx`,
`orchestrator activities.go` / `workflows.go`, `docs/api.md`, the plan doc.

## Not started (second wave)

P4 cross-plan dependencies and history drilldown (needs P1), P8 release
qualification, BL-005 field encryption, BL-007 intake priority queues,
BL-009 agent/MCP surface, R10 relationships.

## How to resume

If the same Claude Code session is still open, the paused agents can be
resumed with their transcripts intact. Otherwise start one agent per
unfinished workstream (1, 2, 3, 4, 5, 8) with:

> Work in `/home/rajivravindran/MigrationPlatform/.claude/worktrees/agent-<id>`
> on branch `worktree-agent-<id>` (workstream 1: the main checkout). Read
> `docs/HANDOFF_PARALLEL_BUILD_2026-10-22.md` (in the main checkout) — your
> section and "Shared rules" — and the product-plan sections it cites. Your
> last commit is unvalidated WIP: review it, finish the "Remaining" list,
> validate, replace the WIP commit with a real one, and report branch, SHA,
> tests run and what is not done.
