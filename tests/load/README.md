# Load & smoke tests

Two tiers:

| Tier    | File                      | Where         | Rows     | Purpose                                    |
|---------|---------------------------|---------------|----------|--------------------------------------------|
| Laptop  | `smoke_laptop.js`         | Docker Compose| 1k       | Prove the pipeline end-to-end on a laptop (the CI compose-smoke step). |
| Full    | `load_10m.js`             | Kubernetes    | 10M      | Stress test: throughput, fault tolerance.  |

The full plan (stages, success criteria, chaos steps) lives in
[`load_test_plan.md`](./load_test_plan.md).

## Prereqs

- `k6` >= 0.49 (`brew install k6` / `apt-get install k6`)
- For laptop smoke: `make harness-up && make seed`. The smoke creates its own
  independent-rows template that sends every row to the harness destination
  fixture (`DEST_URL`, `http://destination-fixture:8099/v1/smoke` on the
  compose network). With `DEST_URL` unset it runs `RULE_TEMPLATE_ID` instead,
  for example the seed template (id `1`), which posts to the external
  `httpbin.org` one row at a time and is far slower.
- For the 10M test: the Helm chart deployed with HPA enabled and a target
  endpoint that can absorb sustained POST traffic (a staging API or your own
  sink; the repository ships none).

## Generating synthetic inputs

```bash
python tests/load/generate_csv.py --rows 10000 --out /tmp/smoke.csv
python tests/load/generate_csv.py --rows 10000000 --out /tmp/huge.csv --shards 40
```

The 10M generator shards the output into `huge_part_000.csv .. huge_part_039.csv`
so it can be uploaded in parallel to MinIO (`watched_prefix` connector) without
buffering a 10M-row file in the browser.

## Running the laptop smoke test

```bash
make smoke            # generates the CSV, signs in, runs k6 (ROWS=1000 by default)
# or by hand:
export API=http://localhost:8080
export TOKEN=$(./scripts/login.sh)      # or paste from /auth/login
export DEST_URL=http://destination-fixture:8099/v1/smoke
export SOURCE_CSV=/tmp/smoke.csv
k6 run tests/load/smoke_laptop.js
```

The run fails unless the job succeeds within 120 s with every row accounted
for; a run that never reaches its checks fails too (`smoke_jobs_checked`).
Measured on the P8 live stack (12-core laptop, one orchestrator): 1,000 rows
in 32 s.

Budget on a MacBook Pro / 16 GB dev laptop (targets, not measured):

- 10k rows complete in < 90 s (the template's `execution.maxParallelRows`
  and the orchestrator's `ROW_CHUNK*` settings decide row concurrency).
- Zero failed rows.

## Running the 10M-row test in Kubernetes

Create the ConfigMap `k6-load-config` (keys `rule_template_id` and
`source_ref_json`, the `source_ref` that `POST /files` returned for the
uploaded input) and the Secret `k6-load-token` (key `token`) first; `API`
and `EXPECTED_TOTAL_ROWS` are set in `tests/load/k6-job.yaml` (the API
service is `<release>-migration-platform-api`).

```bash
kubectl -n migration apply -f tests/load/k6-job.yaml
kubectl -n migration logs job/k6-load -f
```

The job mounts a `k6` container that runs `load_10m.js`, which:

1. Expects the input to be uploaded beforehand with `POST /files`; the returned
   `source_ref` object is passed verbatim as `SOURCE_REF_JSON`.
2. Starts one job with `{"rule_template_id", "source_ref"}`.
3. Polls `/jobs/{id}` every 30s until `status in (succeeded, failed, cancelled)`
   and derives rows/sec from `totals_json.processed + totals_json.failed`.
4. Asserts (targets, not verified capabilities):
   - `totals_json.failed / totals_json.total < 0.001`
   - `rows_per_second >= 2_500` average
   - processed rows reach `EXPECTED_TOTAL_ROWS`

Pod-kill recovery is not asserted by this script; recovery and destination-side
reconciliation are covered by the integrity harness (`tests/harness/`).
Throughput numbers have not been measured at 10M rows (see
`docs/ENGINEERING_REVIEW_HANDOVER_2026-10-02.md`, MP-07).
