// Laptop smoke test: upload a small CSV, start a job, wait for completion.
//
// Env:
//   API=http://localhost:8080
//   TOKEN=<bearer token>
//   RULE_TEMPLATE_ID=<id of a PUBLISHED template>
//   SOURCE_CSV=/path/to/file.csv            (tests/load/generate_csv.py)
//   DEST_URL=<http(s) endpoint>              optional, instead of RULE_TEMPLATE_ID:
//            create and publish an independent-rows template for the
//            generated CSV that POSTs each row there (CI uses the harness
//            destination fixture, http://destination-fixture:8099/v1/smoke)
//
// Success:
//   - HTTP upload 2xx
//   - Job reaches 'succeeded' within 120s
//   - totals_json.processed + totals_json.failed == totals_json.total
//   - totals_json.failed / totals_json.total < 0.01
//
// Run:
//   k6 run tests/load/smoke_laptop.js

import { check, sleep, fail } from "k6";
import http from "k6/http";
import { FormData } from "https://jslib.k6.io/formdata/0.0.2/index.js";
import { Counter, Trend } from "k6/metrics";

const API = __ENV.API || "http://localhost:8080";
const TOKEN = __ENV.TOKEN;
const TEMPLATE_ID = Number(__ENV.RULE_TEMPLATE_ID || 1);
const DEST_URL = __ENV.DEST_URL;
const SOURCE = __ENV.SOURCE_CSV || "/tmp/smoke.csv";
// open() works only in the init stage; inside default() it threw, the
// iteration ended before any check and k6 still exited 0 (DEF-026).
const CSV = open(SOURCE, "b");

export const options = {
  vus: 1,
  iterations: 1,
  thresholds: {
    checks: ["rate==1.0"],
    // A time Trend takes milliseconds (it printed seconds as "ms" before).
    job_wait_seconds: ["p(95)<120000"],
    // A run that never reached its checks must fail, not pass vacuously.
    smoke_jobs_checked: ["count>=1"]
  }
};

const jobWait = new Trend("job_wait_seconds", true);
const jobsChecked = new Counter("smoke_jobs_checked");

function authHeaders(extra) {
  return Object.assign({ Authorization: `Bearer ${TOKEN}` }, extra || {});
}

// A template for generate_csv.py's columns that sends every row to DEST_URL.
function smokeTemplate() {
  const cols = ["id", "email", "country", "amount", "active"];
  const key = `smoke_${Date.now()}`;
  const payload = { external_id: { $from: "id" } };
  for (const c of cols) payload[c] = { $from: c };
  const body = {
    name: "k6 smoke",
    template_key: key,
    schema_json: {
      id: key,
      version: 1,
      name: "k6 smoke",
      source: { type: "csv", schema: cols.map((name) => ({ name, type: "string" })), options: { header: true, delimiter: "," } },
      preprocess: [],
      execution: { rows: "independent", maxParallelRows: 32 },
      mapping: { payload },
      destination: { type: "http", method: "POST", url: DEST_URL, headers: { "X-Tenant": key }, idempotencyHeader: "Idempotency-Key" }
    }
  };
  const created = http.post(`${API}/rule-templates`, JSON.stringify(body), { headers: authHeaders({ "Content-Type": "application/json" }) });
  check(created, { "smoke template created": (r) => r.status >= 200 && r.status < 300 });
  const id = created.json("id");
  const published = http.post(`${API}/rule-templates/${id}/publish`, null, { headers: authHeaders() });
  check(published, { "smoke template published": (r) => r.status >= 200 && r.status < 300 });
  return id;
}

export default function () {
  if (!TOKEN) fail("TOKEN env is required");
  const templateId = DEST_URL ? smokeTemplate() : TEMPLATE_ID;

  const fd = new FormData();
  fd.append("file", { data: CSV, filename: "smoke.csv", content_type: "text/csv" });
  const upload = http.post(`${API}/files`, fd.body(), {
    headers: authHeaders({ "Content-Type": `multipart/form-data; boundary=${fd.boundary}` })
  });
  check(upload, { "upload 2xx": (r) => r.status >= 200 && r.status < 300 });
  const srcRef = upload.json("source_ref");
  if (!srcRef) fail(`no source_ref in upload response: ${upload.body}`);

  const start = http.post(
    `${API}/jobs`,
    JSON.stringify({ rule_template_id: templateId, source_ref: srcRef }),
    { headers: authHeaders({ "Content-Type": "application/json" }) }
  );
  check(start, { "job start 2xx": (r) => r.status >= 200 && r.status < 300 });
  const jobId = start.json("id");

  const t0 = Date.now();
  let finalStatus = null;
  let total = 0, processed = 0, failed = 0;
  for (let i = 0; i < 120; i++) {
    sleep(1);
    const js = http.get(`${API}/jobs/${jobId}`, { headers: authHeaders() });
    if (js.status !== 200) continue;
    const b = js.json();
    finalStatus = b.status;
    const t = b.totals_json || {};
    total = t.total || 0;
    processed = t.processed || 0;
    failed = t.failed || 0;
    if (["succeeded", "failed", "cancelled"].includes(finalStatus)) break;
  }
  jobWait.add(Date.now() - t0);

  check({ finalStatus, total, processed, failed }, {
    "job succeeded": (x) => x.finalStatus === "succeeded",
    "all rows accounted": (x) => x.processed + x.failed === x.total,
    "low failure rate": (x) => x.total === 0 || x.failed / x.total < 0.01
  });
  jobsChecked.add(1);
}
