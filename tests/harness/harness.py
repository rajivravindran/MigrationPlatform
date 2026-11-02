#!/usr/bin/env python3
"""Deterministic integrity harness for the Migration Platform.

Drives the real API against the test-only destination fixture and reconciles
what the destination durably received (its receipt ledger) with what the
platform persisted. Platform counters are never accepted as proof on their own.

Prerequisites (see tests/harness/README.md):
  * stack running with the harness overlay:
      docker compose -f infra/docker-compose.yml -f infra/docker-compose.harness.yml up -d --build
  * a license that permits job creation (dev mode or a mounted trial)

Usage:
  python3 tests/harness/harness.py setup              # idempotent org/user fixtures
  python3 tests/harness/harness.py run [scenario ...] # default: all scenarios
  python3 tests/harness/harness.py list

Exit status is non-zero when any scenario fails or cannot run. Evidence for
every scenario is written to tests/harness/out/<scenario>.json.

Stdlib only; never calls external services.
"""

from __future__ import annotations

import argparse
import base64
import csv
import hashlib
import io
import json
import os
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
DATA = HERE / "data"
OUT = HERE / "out"

API = os.environ.get("HARNESS_API", "http://localhost:8080")
DEST_ADMIN = os.environ.get("HARNESS_DEST_ADMIN", "http://localhost:18099")
DEST_INTERNAL = os.environ.get("HARNESS_DEST_INTERNAL", "http://destination-fixture:8099")
TEMPORAL_HTTP = os.environ.get("HARNESS_TEMPORAL_HTTP", "http://localhost:8233")
COMPOSE = os.environ.get(
    "HARNESS_COMPOSE",
    "docker compose -f infra/docker-compose.yml -f infra/docker-compose.harness.yml",
)
JOB_TIMEOUT_S = int(os.environ.get("HARNESS_JOB_TIMEOUT_S", "300"))
TERMINAL = {"succeeded", "failed", "cancelled"}

ORGS = {
    "org-a": {
        "name": os.environ.get("HARNESS_ORG_A_NAME", "Acme Demo"),
        "email": os.environ.get("HARNESS_ORG_A_EMAIL", "admin@example.com"),
        "password": os.environ.get("HARNESS_ORG_A_PASSWORD", "admin123"),
    },
    "org-b": {
        "name": "Harness Org B",
        "email": "harness-b@example.test",
        "password": "harness-b-password",
    },
}


class HarnessError(Exception):
    pass


# --------------------------------------------------------------------------- http


def http(method: str, url: str, *, token: str | None = None, body: Any = None,
         raw: bytes | None = None, headers: dict[str, str] | None = None,
         timeout: float = 30) -> tuple[int, Any]:
    hdrs = dict(headers or {})
    data = raw
    if body is not None:
        data = json.dumps(body).encode()
        hdrs["content-type"] = "application/json"
    if token:
        hdrs["authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, data=data, method=method, headers=hdrs)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            payload = resp.read()
            status = resp.status
    except urllib.error.HTTPError as e:
        payload = e.read()
        status = e.code
    except urllib.error.URLError as e:
        raise HarnessError(f"{method} {url}: {e.reason}") from e
    try:
        return status, json.loads(payload) if payload else None
    except json.JSONDecodeError:
        return status, payload.decode(errors="replace")


def ok(status: int, payload: Any, what: str) -> Any:
    if status >= 300:
        raise HarnessError(f"{what}: HTTP {status}: {payload}")
    return payload


def multipart_upload(token: str, path: Path) -> dict:
    boundary = uuid.uuid4().hex
    body = io.BytesIO()
    body.write(f"--{boundary}\r\n".encode())
    body.write(f'Content-Disposition: form-data; name="file"; filename="{path.name}"\r\n'.encode())
    body.write(b"Content-Type: text/csv\r\n\r\n")
    body.write(path.read_bytes())
    body.write(f"\r\n--{boundary}--\r\n".encode())
    status, payload = http("POST", f"{API}/files", token=token, raw=body.getvalue(),
                           headers={"content-type": f"multipart/form-data; boundary={boundary}"})
    return ok(status, payload, f"upload {path.name}")["source_ref"]


# ------------------------------------------------------------------ preconditions


def verify_fixture_checksums() -> None:
    for line in (DATA / "SHA256SUMS").read_text().splitlines():
        digest, rel = line.split(maxsplit=1)
        actual = hashlib.sha256((DATA / rel).read_bytes()).hexdigest()
        if actual != digest:
            raise HarnessError(f"fixture {rel} changed (sha256 {actual} != {digest}); "
                               "regenerate deliberately with tests/harness/data/generate.py")


def preflight() -> None:
    verify_fixture_checksums()
    status, _ = http("GET", f"{API}/healthz")
    if status != 200:
        raise HarnessError(f"API not healthy at {API} (HTTP {status})")
    status, _ = http("GET", f"{DEST_ADMIN}/_admin/healthz")
    if status != 200:
        raise HarnessError(f"destination fixture not reachable at {DEST_ADMIN}")


def admin_cli(*args: str) -> str:
    cmd = COMPOSE.split() + ["exec", "-T", "api", "/app/migration-admin", *args]
    res = subprocess.run(cmd, cwd=REPO, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise HarnessError(f"{' '.join(args[:1])} failed: {res.stderr.strip() or res.stdout.strip()}")
    return res.stdout.strip()


def setup() -> dict[str, int]:
    """Create both organizations and an admin per org. Idempotent."""
    ids: dict[str, int] = {}
    for tenant, org in ORGS.items():
        out = admin_cli("create-org", "--name", org["name"])
        org_id = int(out.split("id=")[1].split()[0])
        admin_cli("create-user", "--org", str(org_id), "--email", org["email"],
                  "--role", "admin", "--password", org["password"])
        ids[tenant] = org_id
        print(f"  {tenant}: org id={org_id} user={org['email']}")
    return ids


def login(tenant: str) -> str:
    org = ORGS[tenant]
    status, payload = http("POST", f"{API}/auth/login",
                           body={"email": org["email"], "password": org["password"]})
    return ok(status, payload, f"login {tenant}")["token"]


# ------------------------------------------------------------------- destination


def dest_reset(config: dict | None = None, faults: list[dict] | None = None) -> None:
    ok(*http("POST", f"{DEST_ADMIN}/_admin/reset"), "fixture reset")
    cfg = {"idempotency": True, "unique_business_key": False, "idempotency_header": "Idempotency-Key"}
    cfg.update(config or {})
    ok(*http("PUT", f"{DEST_ADMIN}/_admin/config", body=cfg), "fixture config")
    ok(*http("PUT", f"{DEST_ADMIN}/_admin/faults", body=faults or []), "fixture faults")


def dest_receipts(tenant: str | None = None) -> list[dict]:
    q = f"?tenant={tenant}" if tenant else ""
    return ok(*http("GET", f"{DEST_ADMIN}/_admin/receipts{q}"), "receipts") or []


def dest_attempts() -> list[dict]:
    return ok(*http("GET", f"{DEST_ADMIN}/_admin/attempts"), "attempts") or []


# ---------------------------------------------------------------------- platform


def read_source(tenant: str, entity: str) -> list[dict]:
    with (DATA / tenant / f"{entity}.csv").open(newline="", encoding="utf-8") as f:
        return list(csv.DictReader(f))


def customer_template(tenant: str, run_id: str, retry: dict | None = None) -> dict:
    return {
        "name": f"harness {tenant} customers {run_id}",
        "schema_json": {
            "id": f"harness-customers-{run_id}",
            "version": 1,
            "name": f"harness {tenant} customers",
            "source": {
                "type": "csv",
                "schema": [{"name": c, "type": "string"} for c in ("external_id", "email", "name", "country")],
                "options": {"header": True, "delimiter": ","},
            },
            "preprocess": [],
            "mapping": {"payload": {c: {"$from": c} for c in ("external_id", "email", "name", "country")}},
            "destination": {
                "type": "http",
                "method": "POST",
                "url": f"{DEST_INTERNAL}/v1/customers",
                "headers": {"X-Tenant": tenant},
                "idempotencyHeader": "Idempotency-Key",
            },
            "retry": retry or {"maxAttempts": 3, "backoff": "fixed", "initialIntervalMs": 200},
        },
    }


def create_published_template(token: str, tpl: dict) -> int:
    created = ok(*http("POST", f"{API}/rule-templates", token=token, body=tpl), "create template")
    ok(*http("POST", f"{API}/rule-templates/{created['id']}/publish", token=token), "publish template")
    return created["id"]


def start_job(token: str, template_id: int, source_ref: Any) -> dict:
    return ok(*http("POST", f"{API}/jobs", token=token,
                    body={"rule_template_id": template_id, "source_ref": source_ref}), "start job")


def wait_job(token: str, job_id: int, timeout_s: int = JOB_TIMEOUT_S) -> dict:
    deadline = time.monotonic() + timeout_s
    job: dict = {}
    while time.monotonic() < deadline:
        job = ok(*http("GET", f"{API}/jobs/{job_id}", token=token), "get job")
        if job.get("status") in TERMINAL:
            return job
        time.sleep(1)
    raise HarnessError(f"job {job_id} not terminal after {timeout_s}s (status={job.get('status')})")


def job_rows(token: str, job_id: int) -> list[dict]:
    rows: list[dict] = []
    cursor = None
    while True:
        q = f"?limit=1000" + (f"&cursor={cursor}" if cursor is not None else "")
        page = ok(*http("GET", f"{API}/jobs/{job_id}/rows{q}", token=token), "rows")
        rows.extend(page["items"])
        if len(page["items"]) < 1000:
            return rows
        cursor = page["next_cursor"]


# --------------------------------------------------------------------- reconcile


@dataclass
class Reconciliation:
    checks: list[dict] = field(default_factory=list)
    dispositions: dict[str, dict] = field(default_factory=dict)

    def check(self, name: str, passed: bool, detail: Any = None) -> None:
        self.checks.append({"check": name, "passed": bool(passed), "detail": detail})

    @property
    def passed(self) -> bool:
        return all(c["passed"] for c in self.checks)


def reconcile(*, tenant: str, source: list[dict], rows: list[dict], receipts: list[dict],
              all_receipts: list[dict], job: dict, expect_failed: set[str],
              expect_ambiguous: set[str] | None = None,
              expect_unresolved: set[str] | None = None) -> Reconciliation:
    """Compare source identities, platform rows and destination receipts.

    Invariants (handover §6): every source record has exactly one accounted-for
    outcome; succeeded rows have exactly one destination effect; failed rows have
    none unless declared ambiguous; unresolved rows (ADR 0003) have at most one
    and are never reported as succeeded; no effect exists without a source
    record; no effect lands in another tenant; completion agrees with row
    outcomes.
    """
    expect_ambiguous = expect_ambiguous or set()
    expect_unresolved = expect_unresolved or set()
    rec = Reconciliation()
    source_keys = [r["external_id"] for r in source]
    rows_by_key: dict[str, list[dict]] = {}
    for r in rows:
        key = (r.get("row_json") or {}).get("external_id")
        rows_by_key.setdefault(str(key), []).append(r)
    receipts_by_key: dict[str, list[dict]] = {}
    for r in receipts:
        receipts_by_key.setdefault(r["external_id"], []).append(r)

    missing_rows = [k for k in source_keys if k not in rows_by_key]
    dup_rows = [k for k, v in rows_by_key.items() if len(v) > 1]
    rec.check("every source record has a platform row", not missing_rows, missing_rows[:20])
    rec.check("no duplicate platform rows per source record", not dup_rows, dup_rows[:20])
    rec.check("platform row count equals source count", len(rows) == len(source_keys),
              {"rows": len(rows), "source": len(source_keys)})

    bad: list[dict] = []
    for key in source_keys:
        row = (rows_by_key.get(key) or [{}])[0]
        status = row.get("status", "missing")
        n = len(receipts_by_key.get(key, []))
        rec.dispositions[key] = {"row_index": row.get("row_index"), "platform": status, "receipts": n}
        if key in expect_ambiguous:
            # Zero or one effect is acceptable, but the platform may only
            # claim success when the effect exists.
            if n > 1:
                bad.append({"key": key, "why": "ambiguous write produced duplicate effects", "receipts": n})
            if status == "succeeded" and n != 1:
                bad.append({"key": key, "why": f"succeeded with {n} destination receipts"})
            continue
        if key in expect_unresolved:
            if status != "unresolved":
                bad.append({"key": key, "why": f"platform status {status}, expected unresolved"})
            if n > 1:
                bad.append({"key": key, "why": f"unresolved row produced {n} destination effects"})
            continue
        want = "failed" if key in expect_failed else "succeeded"
        if status != want:
            bad.append({"key": key, "why": f"platform status {status}, expected {want}"})
        if status == "succeeded" and n != 1:
            bad.append({"key": key, "why": f"succeeded with {n} destination receipts"})
        if status == "failed" and n != 0:
            bad.append({"key": key, "why": f"failed but destination holds {n} receipts"})
    rec.check("dispositions match expectations and destination receipts", not bad, bad[:20])

    orphan = sorted(set(receipts_by_key) - set(source_keys))
    rec.check("no destination effect without a source record", not orphan, orphan[:20])
    foreign = [r["id"] for r in all_receipts if r["tenant"] != tenant and r["external_id"] in set(source_keys)]
    rec.check("no effect written to another tenant", not foreign, foreign[:20])

    n_failed = sum(1 for r in rows if r["status"] == "failed")
    n_unresolved = sum(1 for r in rows if r["status"] == "unresolved")
    n_ok = sum(1 for r in rows if r["status"] == "succeeded")
    want_status = "failed" if n_failed or n_unresolved else "succeeded"
    rec.check("job terminal status agrees with row outcomes", job.get("status") == want_status,
              {"job": job.get("status"), "expected": want_status})
    totals = job.get("totals_json") or {}
    rec.check("job totals agree with persisted rows and source",
              totals.get("processed") == n_ok and totals.get("failed") == n_failed
              and totals.get("unresolved", 0) == n_unresolved
              and totals.get("total") == len(rows) == len(source_keys),
              {"totals_json": totals, "rows_succeeded": n_ok, "rows_failed": n_failed,
               "rows_unresolved": n_unresolved, "rows": len(rows), "source": len(source_keys)})
    return rec


def attempt_sequence_check(attempts: list[dict], *, tenant: str, external_id: str,
                           statuses: list[int]) -> dict:
    """The destination saw exactly ``statuses`` for one record, under one idempotency key."""
    seen = sorted((a for a in attempts if a.get("tenant") == tenant and a.get("external_id") == external_id),
                  key=lambda a: a["seq"])
    got = [a["status"] for a in seen]
    keys = {a.get("idempotency_key") for a in seen}
    return {"check": f"destination saw {statuses} for {external_id} under one idempotency key",
            "passed": got == statuses and len(keys) == 1 and None not in keys,
            "detail": {"statuses": got, "idempotency_keys": sorted(k or "" for k in keys)}}


# --------------------------------------------------------------------- scenarios


@dataclass
class Scenario:
    name: str
    description: str
    run: Callable[["Scenario"], dict]


def run_customer_migration(*, tenant: str, faults: list[dict], expect_failed: set[str],
                           expect_ambiguous: set[str] | None = None, dest_config: dict | None = None,
                           expect_unresolved: set[str] | None = None,
                           retry: dict | None = None,
                           customize: Callable[[dict], None] | None = None,
                           extra_checks: Callable[[list[dict], list[dict]], list[dict]] | None = None,
                           job_checks: Callable[[dict], list[dict]] | None = None,
                           source_path: Path | None = None, job_timeout_s: int = JOB_TIMEOUT_S,
                           template_id: int | None = None) -> dict:
    run_id = uuid.uuid4().hex[:8]
    dest_reset(dest_config, faults)
    token = login(tenant)
    source_path = source_path or DATA / tenant / "customers.csv"
    with source_path.open(newline="", encoding="utf-8") as f:
        source = list(csv.DictReader(f))
    source_ref = multipart_upload(token, source_path)
    tpl_id = template_id
    if tpl_id is None:
        tpl = customer_template(tenant, run_id, retry)
        if customize:
            customize(tpl["schema_json"])
        tpl_id = create_published_template(token, tpl)
    job = start_job(token, tpl_id, source_ref)
    job = wait_job(token, job["id"], job_timeout_s)
    rows = job_rows(token, job["id"])
    receipts = dest_receipts(tenant)
    rec = reconcile(tenant=tenant, source=source, rows=rows, receipts=receipts,
                    all_receipts=dest_receipts(), job=job, expect_failed=expect_failed,
                    expect_ambiguous=expect_ambiguous, expect_unresolved=expect_unresolved)
    checks = rec.checks + (extra_checks(source, receipts) if extra_checks else [])
    checks += job_checks(job) if job_checks else []
    return {
        "passed": all(c["passed"] for c in checks),
        "job": {k: job.get(k) for k in ("id", "status", "totals_json", "temporal_workflow_id")},
        "template_id": tpl_id,
        "row_errors": sorted({(r.get("last_error") or "")[:200] for r in rows if r.get("last_error")})[:10],
        "source": {"path": str(source_path.relative_to(REPO)), "records": len(source),
                   "sha256": hashlib.sha256(source_path.read_bytes()).hexdigest()},
        "faults": faults,
        "checks": checks,
        "dispositions": rec.dispositions,
        "destination_attempts": len(dest_attempts()),
        "destination_receipts": len(receipts),
    }


def scenario_ordinary(_: Scenario) -> dict:
    return run_customer_migration(tenant="org-a", faults=[], expect_failed=set())


def scenario_forced_failure(_: Scenario) -> dict:
    # Row zero is deliberately among the rejected records (MP-09 boundary).
    rejected = {"A-CUS-0000", "A-CUS-0007"}
    faults = [{"id": f"reject-{k}", "tenant": "org-a", "external_id": k, "action": "reject", "status": 400}
              for k in sorted(rejected)]
    return run_customer_migration(tenant="org-a", faults=faults, expect_failed=rejected)


def scenario_throttle_recovers(_: Scenario) -> dict:
    faults = [{"id": "throttle-once", "tenant": "org-a", "external_id": "A-CUS-0003",
               "action": "throttle", "times": 2}]
    return run_customer_migration(
        tenant="org-a", faults=faults, expect_failed=set(),
        extra_checks=lambda _src, _rcpt: [attempt_sequence_check(
            dest_attempts(), tenant="org-a", external_id="A-CUS-0003", statuses=[429, 429, 201])])


def scenario_python_transforms(_: Scenario) -> dict:
    """Python preprocess + $py payload expression subscripting the row (MP-06)."""
    def customize(schema: dict) -> None:
        schema["preprocess"] = [{"id": "lower_country", "field": "country", "fn": "python",
                                 "code": "result = value.lower() if value else ''"}]
        schema["mapping"]["payload"]["email_domain"] = {"$py": "row['email'].split('@')[1]"}

    def payload_checks(source: list[dict], receipts: list[dict]) -> list[dict]:
        expected = {r["external_id"]: {"country": r["country"].lower(), "email_domain": r["email"].split("@")[1]}
                    for r in source}
        wrong = []
        for rec in receipts:
            got = rec.get("payload") or {}
            want = expected.get(rec["external_id"], {})
            if any(got.get(k) != v for k, v in want.items()):
                wrong.append({"external_id": rec["external_id"], "got": {k: got.get(k) for k in want}, "want": want})
        return [{"check": "python-transformed fields match independently computed values",
                 "passed": not wrong and len(receipts) == len(source), "mismatches": wrong[:5]}]

    return run_customer_migration(tenant="org-a", faults=[], expect_failed=set(),
                                  customize=customize, extra_checks=payload_checks)


def generated_customers(tenant: str, count: int) -> Path:
    """Deterministic synthetic customers, larger than one ingest batch."""
    prefix = tenant[-1].upper()
    path = OUT / "generated" / f"{tenant}-customers-{count}.csv"
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", newline="", encoding="utf-8") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(["external_id", "email", "name", "country"])
        for i in range(count):
            w.writerow([f"{prefix}-GEN-{i:05d}", f"gen{i:05d}@{tenant}.example.test",
                        f"Generated Customer {prefix}{i:05d}", ("US", "IN", "DE", "GB")[i % 4]])
    return path


def workflow_runs(workflow_id: str) -> list[dict]:
    q = urllib.parse.quote(f'WorkflowId="{workflow_id}"')
    payload = ok(*http("GET", f"{TEMPORAL_HTTP}/api/v1/namespaces/default/workflows?query={q}&pageSize=100"),
                 "list workflow runs")
    return payload.get("executions") or []


def scenario_continue_as_new(_: Scenario) -> dict:
    """1,250 rows span three ingest batches and at least one continue-as-new (MP-02)."""
    def job_checks(job: dict) -> list[dict]:
        runs = workflow_runs(job["temporal_workflow_id"])
        statuses = sorted(r.get("status", "") for r in runs)
        return [{"check": "job continued as new at least once and its last run completed",
                 "passed": len(runs) >= 2 and statuses.count("WORKFLOW_EXECUTION_STATUS_COMPLETED") == 1
                 and all(s in ("WORKFLOW_EXECUTION_STATUS_COMPLETED", "WORKFLOW_EXECUTION_STATUS_CONTINUED_AS_NEW")
                         for s in statuses),
                 "detail": {"runs": len(runs), "statuses": statuses}}]

    return run_customer_migration(tenant="org-a", faults=[], expect_failed=set(), job_checks=job_checks,
                                  source_path=generated_customers("org-a", 1250),
                                  job_timeout_s=max(JOB_TIMEOUT_S, 900))


def latest_job_id(token: str) -> int | None:
    items = ok(*http("GET", f"{API}/jobs?limit=1", token=token), "list jobs")["items"]
    return items[0]["id"] if items else None


def scenario_source_authz(_: Scenario) -> dict:
    """Org B names org A's upload (by ref, id and key) plus local/URL sources."""
    dest_reset()
    token_a, token_b = login("org-a"), login("org-b")
    a_ref = multipart_upload(token_a, DATA / "org-a" / "customers.csv")
    tpl_b = create_published_template(token_b, customer_template("org-b", uuid.uuid4().hex[:8]))
    before = latest_job_id(token_b)

    attempts = {
        "job: org A source_ref": ("/jobs", {"rule_template_id": tpl_b, "source_ref": a_ref}),
        "job: org A source_id": ("/jobs", {"rule_template_id": tpl_b, "source_ref": {"source_id": a_ref["source_id"]}}),
        "job: local path": ("/jobs", {"rule_template_id": tpl_b, "source_ref": {"type": "csv", "path": "/etc/passwd"}}),
        "job: metadata url": ("/jobs", {"rule_template_id": tpl_b,
                                        "source_ref": {"type": "csv", "url": "http://169.254.169.254/latest/meta-data/"}}),
        "job: JSON string": ("/jobs", {"rule_template_id": tpl_b, "source_ref": json.dumps(a_ref)}),
        "sample: org A key": ("/files/sample", {"bucket": a_ref["bucket"], "key": a_ref["key"], "format": "csv"}),
        "sample: org A source_id": ("/files/sample", {"source_id": a_ref["source_id"]}),
        "batch: org A source_id": ("/batches", {"source_ref": {"source_id": a_ref["source_id"]}}),
        "watched connector over org A uploads": ("/connectors", {
            "name": f"harness-watch-{uuid.uuid4().hex[:6]}", "connector_kind": "watched_prefix",
            "config_json": {"bucket": a_ref["bucket"], "prefix": a_ref["key"].rsplit("/", 2)[0] + "/"}}),
    }
    checks: list[dict] = []
    for name, (path, body) in attempts.items():
        status, payload = http("POST", f"{API}{path}", token=token_b, body=body)
        checks.append({"check": name, "passed": 400 <= status < 500, "status": status,
                       "detail": payload if isinstance(payload, str) else (payload or {}).get("error")})
    after = latest_job_id(token_b)
    checks.append({"check": "no org B job row created", "passed": after == before,
                   "before": before, "after": after})
    receipts = dest_receipts("org-b")
    checks.append({"check": "no org B destination receipts", "passed": not receipts, "receipts": len(receipts)})
    return {"passed": all(c["passed"] for c in checks), "checks": checks, "org_a_source_id": a_ref["source_id"]}


# ------------------------------------------------- operation ledger (ADR 0003)


def attempts_for(tenant: str, external_id: str) -> list[int]:
    return [a["status"] for a in sorted(dest_attempts(), key=lambda a: a["seq"])
            if a.get("tenant") == tenant and a.get("external_id") == external_id]


def receipts_for(tenant: str, external_id: str) -> int:
    return sum(1 for r in dest_receipts(tenant) if r["external_id"] == external_id)


def exact(name: str, got: Any, want: Any) -> dict:
    return {"check": name, "passed": got == want, "detail": {"got": got, "want": want}}


def wait_retry(job: dict, timeout_s: int = 120, suffix: str = "retry") -> str:
    """Wait for the job's retry (or export) workflow and return its final status."""
    wid = f"{job['temporal_workflow_id']}-{suffix}"
    deadline = time.monotonic() + timeout_s
    status = ""
    while time.monotonic() < deadline:
        runs = workflow_runs(wid)
        status = runs[0].get("status", "") if runs else ""
        if status and status != "WORKFLOW_EXECUTION_STATUS_RUNNING":
            return status
        time.sleep(1)
    raise HarnessError(f"retry workflow {wid} still {status or 'absent'} after {timeout_s}s")


def row_by_key(token: str, job_id: int, external_id: str) -> dict:
    for r in job_rows(token, job_id):
        if (r.get("row_json") or {}).get("external_id") == external_id:
            return r
    raise HarnessError(f"job {job_id} has no row for {external_id}")


def disconnect_after_commit(external_id: str) -> dict:
    return {"id": f"commit-drop-{external_id}", "tenant": "org-a", "external_id": external_id,
            "action": "commit_then_disconnect", "times": 1}


def scenario_ambiguous_idempotent(_: Scenario) -> dict:
    """Response lost after commit; verified deduplication: re-sent with the same key, one effect."""
    key = "A-CUS-0005"
    return run_customer_migration(
        tenant="org-a", faults=[disconnect_after_commit(key)], expect_failed=set(),
        customize=lambda s: s["destination"].update({"delivery": {"mode": "idempotent"}}),
        extra_checks=lambda _src, _rcpt: [attempt_sequence_check(
            dest_attempts(), tenant="org-a", external_id=key, statuses=[0, 200])])


def scenario_ambiguous_lookup(_: Scenario) -> dict:
    """Response lost after commit; no deduplication but a business-key lookup finds the effect."""
    key = "A-CUS-0005"

    def customize(schema: dict) -> None:
        schema["destination"]["delivery"] = {"mode": "lookup", "lookup": {
            "url": f"{DEST_INTERNAL}/v1/customers",
            "queryParams": {"external_id": {"$from": "external_id"}},
            "headers": {"X-Tenant": "org-a"},
            "foundPath": "$.data[0].id"}}

    return run_customer_migration(
        tenant="org-a", faults=[disconnect_after_commit(key)], expect_failed=set(),
        dest_config={"idempotency": False, "unique_business_key": True}, customize=customize,
        extra_checks=lambda _src, _rcpt: [
            exact(f"the destination saw one create for {key} (the lookup supplied the receipt)",
                  attempts_for("org-a", key), [0])])


def scenario_ambiguous_manual(_: Scenario) -> dict:
    """POST without a delivery policy: unknown outcomes stop as unresolved; only a confirmed retry re-sends."""
    committed, not_committed = "A-CUS-0005", "A-CUS-0011"
    faults = [disconnect_after_commit(committed),
              {"id": "503-once", "tenant": "org-a", "external_id": not_committed,
               "action": "server_error", "status": 503, "times": 1}]

    def job_checks(job: dict) -> list[dict]:
        token = login("org-a")
        checks = [
            exact(f"{committed}: sent once, effect kept, never re-sent", attempts_for("org-a", committed), [0]),
            exact(f"{not_committed}: sent once and not re-sent", attempts_for("org-a", not_committed), [503]),
        ]
        rows = {k: row_by_key(token, job["id"], k) for k in (committed, not_committed)}
        status, body = http("POST", f"{API}/jobs/{job['id']}/rows/{rows[committed]['row_index']}/retry",
                            token=token, body={})
        checks.append(exact("retrying an unresolved row without confirm_not_applied is refused (409)", status, 409))
        status, body = http("POST", f"{API}/jobs/{job['id']}/rows/{rows[not_committed]['row_index']}/retry",
                            token=token, body={"confirm_not_applied": True})
        checks.append(exact("a confirmed retry is accepted", status, 200))
        if status == 200:
            checks.append(exact("the confirmed retry workflow completed", wait_retry(job),
                                "WORKFLOW_EXECUTION_STATUS_COMPLETED"))
            checks.append(exact(f"{not_committed}: confirmed retry sent it once more",
                                attempts_for("org-a", not_committed), [503, 201]))
            checks.append(exact(f"{not_committed}: exactly one effect", receipts_for("org-a", not_committed), 1))
            after = row_by_key(token, job["id"], not_committed)
            checks.append(exact(f"{not_committed}: row succeeded after the confirmed retry", after["status"], "succeeded"))
            final = ok(*http("GET", f"{API}/jobs/{job['id']}", token=token), "get job")
            checks.append(exact("job stays failed while a row is unresolved", final["status"], "failed"))
            checks.append(exact("job totals count the remaining unresolved row",
                                (final.get("totals_json") or {}).get("unresolved"), 1))
        checks.append(exact(f"{committed}: still exactly one effect", receipts_for("org-a", committed), 1))
        return checks

    return run_customer_migration(
        tenant="org-a", faults=faults, expect_failed=set(), expect_unresolved={committed, not_committed},
        dest_config={"idempotency": False}, job_checks=job_checks)


def decoded_payloads(node: Any, out: list[str]) -> None:
    if isinstance(node, dict):
        for k, v in node.items():
            if k == "data" and isinstance(v, str):
                try:
                    out.append(base64.b64decode(v, validate=True).decode("utf-8", "replace"))
                except ValueError:
                    pass
            decoded_payloads(v, out)
    elif isinstance(node, list):
        for v in node:
            decoded_payloads(v, out)


def workflow_history_text(workflow_id: str) -> str:
    """Every event of every run of a workflow, with payloads base64-decoded."""
    parts: list[str] = []
    for run in workflow_runs(workflow_id):
        run_id = run["execution"]["runId"]
        page_token = ""
        while True:
            q = f"execution.runId={run_id}&maximumPageSize=1000"
            if page_token:
                q += f"&nextPageToken={urllib.parse.quote(page_token)}"
            page = ok(*http("GET", f"{TEMPORAL_HTTP}/api/v1/namespaces/default/workflows/"
                                   f"{urllib.parse.quote(workflow_id)}/history?{q}"), "workflow history")
            parts.append(json.dumps(page))
            decoded_payloads(page, parts)
            page_token = page.get("nextPageToken") or ""
            if not page_token:
                break
    return "\n".join(parts)


def service_logs(since: str) -> tuple[bool, str]:
    cmd = COMPOSE.split() + ["logs", "--no-color", "--since", since, "api", "orchestrator"]
    res = subprocess.run(cmd, cwd=REPO, capture_output=True, text=True, check=False)
    return res.returncode == 0, res.stdout + res.stderr


def scenario_destination_auth(_: Scenario) -> dict:
    """auth.secretRef resolves per call: missing, other-org, rotated and revoked secrets; values never leak."""
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 5))
    tok1, tok2 = f"hx-{uuid.uuid4().hex}", f"hx-{uuid.uuid4().hex}"
    name, other_org_name = f"hx_crm_{uuid.uuid4().hex[:6]}", f"hx_orgb_{uuid.uuid4().hex[:6]}"
    token_a, token_b = login("org-a"), login("org-b")
    ok(*http("PUT", f"{API}/secrets/{name}", token=token_a, body={"value": tok1}), "create secret")
    ok(*http("PUT", f"{API}/secrets/{other_org_name}", token=token_b, body={"value": tok1}), "org B secret")
    source_path = generated_customers("org-a", 5)
    every = {f"A-GEN-{i:05d}" for i in range(5)}

    def with_auth(ref: str) -> Callable[[dict], None]:
        return lambda s: s["destination"].update({"auth": {"type": "bearer", "secretRef": ref}})

    def nothing_sent(_src: list[dict], _rcpt: list[dict]) -> list[dict]:
        return [exact("nothing was sent to the destination", len(dest_attempts()), 0)]

    phases: dict[str, dict] = {}
    phases["authorized"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=set(), source_path=source_path,
        dest_config={"required_token": tok1}, customize=with_auth(name))
    template_id = phases["authorized"]["template_id"]
    phases["missing secret"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=every, source_path=source_path,
        dest_config={"required_token": tok1}, customize=with_auth(f"hx_missing_{uuid.uuid4().hex[:6]}"),
        extra_checks=nothing_sent)
    phases["other org's secret"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=every, source_path=source_path,
        dest_config={"required_token": tok1}, customize=with_auth(other_org_name), extra_checks=nothing_sent)
    ok(*http("PUT", f"{API}/secrets/{name}", token=token_a, body={"value": tok2}), "rotate secret")
    phases["rotated (same template)"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=set(), source_path=source_path,
        dest_config={"required_token": tok2}, template_id=template_id)
    ok(*http("DELETE", f"{API}/secrets/{name}", token=token_a), "revoke secret")
    phases["revoked (same template)"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=every, source_path=source_path,
        dest_config={"required_token": tok2}, template_id=template_id, extra_checks=nothing_sent)

    checks: list[dict] = []
    for phase, result in phases.items():
        for c in result["checks"]:
            checks.append({**c, "check": f"{phase}: {c['check']}"})
    for phase in ("missing secret", "other org's secret", "revoked (same template)"):
        errors = phases[phase]["row_errors"]
        checks.append({"check": f"{phase}: rows say the secret is unavailable",
                       "passed": bool(errors) and all("not available" in e for e in errors), "detail": errors})

    haystack = "".join(json.dumps(p) for p in phases.values())
    for result in phases.values():
        wid = result["job"]["temporal_workflow_id"]
        haystack += workflow_history_text(wid)
    logs_ok, logs = service_logs(started)
    checks.append({"check": "service logs were collected", "passed": logs_ok and len(logs) > 0,
                   "detail": logs[-300:] if not logs_ok else len(logs)})
    leaked = [label for label, tok in (("v1", tok1), ("v2", tok2)) if tok in haystack or tok in logs]
    checks.append({"check": "secret values absent from workflow history, job rows and service logs",
                   "passed": not leaked, "detail": {"leaked": leaked, "history_bytes": len(haystack),
                                                    "log_bytes": len(logs)}})
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "jobs": {p: r["job"] for p, r in phases.items()}}


def dest_oauth() -> dict:
    return ok(*http("GET", f"{DEST_ADMIN}/_admin/oauth"), "fixture oauth state")


def test_connection(token: str, destination: dict) -> dict:
    return ok(*http("POST", f"{API}/destinations/test", token=token, body={"destination": destination}),
              "test connection")


def scenario_destination_oauth2(_: Scenario) -> dict:
    """oauth2_client: token cached, refreshed across expiry mid-job; invalid client and revoked secrets fail
    clearly with nothing sent; Test connection never writes; secrets and tokens never leak."""
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 5))
    client_id, client_secret = f"hx-client-{uuid.uuid4().hex[:6]}", f"hx-cs-{uuid.uuid4().hex}"
    wrong_secret, bearer_value = f"hx-wrong-{uuid.uuid4().hex}", f"hx-bt-{uuid.uuid4().hex}"
    name, bearer_name = f"hx_oauth_{uuid.uuid4().hex[:6]}", f"hx_bearer_{uuid.uuid4().hex[:6]}"
    token = login("org-a")
    ok(*http("PUT", f"{API}/secrets/{name}", token=token,
             body={"value": client_secret, "label": "harness OAuth2 client secret"}), "create client secret")
    ok(*http("PUT", f"{API}/secrets/{bearer_name}", token=token, body={"value": bearer_value}), "create bearer secret")
    oauth_cfg = {"oauth_client_id": client_id, "oauth_client_secret": client_secret}
    auth = {"type": "oauth2_client", "tokenUrl": f"{DEST_INTERNAL}/oauth/token", "clientId": client_id,
            "secretRef": name, "scope": "customers.write"}
    count = 12
    source_path = generated_customers("org-a", count)
    every = {f"A-GEN-{i:05d}" for i in range(count)}
    issued: list[str] = []
    checks: list[dict] = []

    def with_oauth(s: dict) -> None:
        s["destination"]["auth"] = dict(auth)

    def nothing_sent(_src: list[dict], _rcpt: list[dict]) -> list[dict]:
        return [exact("nothing was sent to the destination", len(dest_attempts()), 0)]

    def token_requests() -> list[dict]:
        state = dest_oauth()
        issued.extend(state["issued_tokens"])
        return state["token_requests"]

    phases: dict[str, dict] = {}
    # 1. Happy path: one token for the whole job (cached per org/client/scope).
    phases["happy path"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=set(), source_path=source_path, dest_config=oauth_cfg,
        customize=with_oauth)
    template_id = phases["happy path"]["template_id"]
    reqs = token_requests()
    checks.append(exact("happy path: one token request served the whole job",
                        [r["outcome"] for r in reqs], ["issued"]))
    checks.append(exact("happy path: client_secret_basic with the template's scope",
                        [(r["client_auth"], r["scope"]) for r in reqs], [("basic", "customers.write")]))

    # 2. Expiry mid-job: every token is good for 3 requests; the fixture reset
    # also invalidated the worker's cached token from phase 1.
    phases["token expiry mid-job"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=set(), source_path=source_path,
        dest_config={**oauth_cfg, "oauth_token_max_uses": 3}, template_id=template_id)
    reqs = token_requests()
    unauthorized = [a for a in dest_attempts() if a["outcome"] == "unauthorized"]
    checks.append({"check": "expiry: tokens were refreshed during the job (more than one token request)",
                   "passed": len(reqs) >= count // 3, "detail": len(reqs)})
    checks.append({"check": "expiry: each expired token cost exactly one refused request (refresh once, retry once)",
                   "passed": 0 < len(unauthorized) <= len(reqs), "detail": {"unauthorized": len(unauthorized),
                                                                           "token_requests": len(reqs)}})

    # 3. Test connection: the token request only; never a write.
    probe = {"url": f"{DEST_INTERNAL}/v1/customers", "method": "POST", "auth": auth}
    dest_reset(oauth_cfg, [])
    good = test_connection(token, probe)
    token_requests()
    checks.append({"check": "test connection (oauth2): token request succeeded",
                   "passed": good["ok"] is True and good["status"] == 200, "detail": good})
    dest_reset({"required_token": bearer_value}, [])
    bearer_probe = {"url": f"{DEST_INTERNAL}/v1/customers", "method": "POST",
                    "auth": {"type": "bearer", "secretRef": bearer_name}, "headers": {"X-Tenant": "org-a"}}
    accepted = test_connection(token, bearer_probe)
    dest_reset({"required_token": f"other-{uuid.uuid4().hex}"}, [])
    rejected = test_connection(token, bearer_probe)
    checks.append({"check": "test connection (bearer): accepted, then rejected by a destination wanting another token",
                   "passed": accepted["ok"] is True and rejected["ok"] is False and rejected["status"] == 401
                   and rejected["message"].startswith("Credentials rejected"),
                   "detail": {"accepted": accepted, "rejected": rejected}})
    checks.append(exact("test connection created nothing at the destination", len(dest_receipts()), 0))

    # 4. Invalid client secret: every row fails with the token error; nothing sent.
    ok(*http("PUT", f"{API}/secrets/{name}", token=token, body={"value": wrong_secret}), "rotate to a wrong secret")
    dest_reset(oauth_cfg, [])
    bad = test_connection(token, probe)
    checks.append({"check": "test connection reports invalid_client",
                   "passed": bad["ok"] is False and "invalid_client" in bad["message"], "detail": bad})
    phases["invalid client secret"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=every, source_path=source_path, dest_config=oauth_cfg,
        template_id=template_id, extra_checks=nothing_sent)
    errors = phases["invalid client secret"]["row_errors"]
    checks.append({"check": "invalid client secret: rows say 'OAuth2 token request failed: 401 invalid_client'",
                   "passed": bool(errors) and all("OAuth2 token request failed: 401 invalid_client" in e for e in errors),
                   "detail": errors})

    # 5. Revoked secret: rows fail as "not available"; nothing sent.
    ok(*http("PUT", f"{API}/secrets/{name}", token=token, body={"value": client_secret}), "restore secret")
    ok(*http("DELETE", f"{API}/secrets/{name}", token=token), "revoke secret")
    phases["revoked secret"] = run_customer_migration(
        tenant="org-a", faults=[], expect_failed=every, source_path=source_path, dest_config=oauth_cfg,
        template_id=template_id, extra_checks=nothing_sent)
    errors = phases["revoked secret"]["row_errors"]
    checks.append({"check": "revoked secret: rows say the secret is unavailable",
                   "passed": bool(errors) and all("not available" in e for e in errors), "detail": errors})

    # The credentials page lists the secret as used by the template.
    listed = ok(*http("GET", f"{API}/secrets?q={name}", token=token), "list secrets")
    item = next((i for i in listed["items"] if i["name"] == name), {})
    checks.append({"check": "credentials list: revoked, used by the template, no value",
                   "passed": bool(item.get("revoked_at")) and any(u["template_id"] == template_id for u in item.get("used_by", []))
                   and client_secret not in json.dumps(listed), "detail": item})

    for phase, result in phases.items():
        for c in result["checks"]:
            checks.append({**c, "check": f"{phase}: {c['check']}"})
    haystack = "".join(json.dumps(p) for p in phases.values()) + json.dumps([good, accepted, rejected, bad])
    for result in phases.values():
        haystack += workflow_history_text(result["job"]["temporal_workflow_id"])
    logs_ok, logs = service_logs(started)
    checks.append({"check": "service logs were collected", "passed": logs_ok and len(logs) > 0,
                   "detail": logs[-300:] if not logs_ok else len(logs)})
    secrets = [("client secret", client_secret), ("wrong secret", wrong_secret), ("bearer value", bearer_value)]
    secrets += [(f"token {i}", t) for i, t in enumerate(sorted(set(issued)))]
    leaked = [label for label, value in secrets if value in haystack or value in logs]
    checks.append({"check": "client secrets and access tokens absent from workflow history, job rows, results and logs",
                   "passed": not leaked and len(issued) > 0,
                   "detail": {"leaked": leaked, "tokens_checked": len(set(issued)), "history_bytes": len(haystack),
                              "log_bytes": len(logs)}})
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "jobs": {p: r["job"] for p, r in phases.items()}}


def scenario_retry_serialized(_: Scenario) -> dict:
    """Retries are refused while the job runs; two concurrent retries of one job start one workflow."""
    rejected = {"A-CUS-0000", "A-CUS-0007"}
    faults = [{"id": f"reject-{k}", "tenant": "org-a", "external_id": k, "action": "reject", "status": 400}
              for k in sorted(rejected)]
    dest_reset(None, faults)
    token = login("org-a")
    tpl_id = create_published_template(token, customer_template("org-a", uuid.uuid4().hex[:8]))
    job = start_job(token, tpl_id, multipart_upload(token, DATA / "org-a" / "customers.csv"))
    checks: list[dict] = []
    status, body = http("POST", f"{API}/jobs/{job['id']}/retry-failed", token=token, body={})
    checks.append(exact("retry while the job is pending or running is refused (409)", status, 409))

    job = wait_job(token, job["id"])
    statuses: list[int] = []

    def fire(path: str) -> None:
        statuses.append(http("POST", f"{API}{path}", token=token, body={})[0])

    rows = {k: row_by_key(token, job["id"], k) for k in sorted(rejected)}
    threads = [threading.Thread(target=fire, args=(p,)) for p in (
        f"/jobs/{job['id']}/retry-failed",
        f"/jobs/{job['id']}/rows/{rows['A-CUS-0007']['row_index']}/retry")]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    checks.append(exact("two concurrent retries: one accepted, one refused (409)", sorted(statuses), [200, 409]))
    if 200 in statuses:
        checks.append(exact("the accepted retry completed", wait_retry(job), "WORKFLOW_EXECUTION_STATUS_COMPLETED"))
    runs = workflow_runs(f"{job['temporal_workflow_id']}-retry")
    checks.append(exact("exactly one retry workflow ran", len(runs), 1))
    for k in sorted(rejected):
        checks.append(exact(f"{k}: still rejected, no effect", receipts_for("org-a", k), 0))
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "job": {"id": job["id"], "temporal_workflow_id": job["temporal_workflow_id"]}}


# ---------------------------------------------------------------- job lifecycle


def compose_exec(service: str, *args: str) -> str:
    cmd = COMPOSE.split() + ["exec", "-T", service, *args]
    res = subprocess.run(cmd, cwd=REPO, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise HarnessError(f"{service} {' '.join(args[:3])}: {res.stderr.strip() or res.stdout.strip()}")
    return res.stdout


def mc(script: str) -> str:
    """Runs an `mc` script inside the MinIO container against the local server."""
    return compose_exec("minio", "sh", "-c",
                        'mc alias set local http://localhost:9000 "$MINIO_ROOT_USER" "$MINIO_ROOT_PASSWORD"'
                        f" >/dev/null && {script}")


def get_job(token: str, job_id: int) -> dict:
    return ok(*http("GET", f"{API}/jobs/{job_id}", token=token), "get job")


def wait_until(what: str, probe: Callable[[], Any], timeout_s: float, interval_s: float = 1) -> Any:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        value = probe()
        if value:
            return value
        time.sleep(interval_s)
    raise HarnessError(f"timed out after {timeout_s}s waiting for {what}")


def download_rows(token: str, job_id: int, failed: bool = False) -> int:
    q = "?failed=true" if failed else ""
    status, body = http("GET", f"{API}/jobs/{job_id}/results{q}", token=token)
    text = ok(status, body, "download results")
    return max(0, len([ln for ln in str(text).splitlines() if ln.strip()]) - 1)


TOTAL_COUNTERS = ("processed", "failed", "unresolved", "total")


def persisted_totals(rows: list[dict]) -> dict:
    count = lambda s: sum(1 for r in rows if r["status"] == s)  # noqa: E731
    return {"processed": count("succeeded"), "failed": count("failed"),
            "unresolved": count("unresolved"), "total": len(rows)}


def totals_counters(totals: dict | None, rows: list[dict] | None = None) -> dict:
    """The outcome counters of a job's ``totals_json``.

    ``totals_json`` also carries live-progress fields (``expected``,
    ``execution``, DEF-008/009) and, since R10, a ``blocked`` counter; those
    are not outcomes. A ``blocked`` counter is kept only when it is non-zero
    or the rows have blocked rows, so a stale blocked count still fails.
    """
    totals = totals or {}
    out = {k: totals.get(k, 0) for k in TOTAL_COUNTERS}
    blocked = sum(1 for r in rows or [] if r.get("status") == "blocked")
    if totals.get("blocked") or blocked:
        out["blocked"] = totals.get("blocked", 0)
    return out


def persisted_counters(rows: list[dict]) -> dict:
    out = persisted_totals(rows)
    blocked = sum(1 for r in rows if r.get("status") == "blocked")
    if blocked:
        out["blocked"] = blocked
    return out


def totals_agree(name: str, totals: dict | None, rows: list[dict]) -> dict:
    return exact(name, totals_counters(totals, rows), persisted_counters(rows))


def scenario_ingest_failure(_: Scenario) -> dict:
    """The source object is gone when the job starts: the job fails visibly with the cause."""
    dest_reset()
    token = login("org-a")
    tpl_id = create_published_template(token, customer_template("org-a", uuid.uuid4().hex[:8]))
    ref = multipart_upload(token, DATA / "org-a" / "customers.csv")
    mc(f"mc rm local/{ref['bucket']}/{ref['key']}")
    job = wait_job(token, start_job(token, tpl_id, ref)["id"], 180)
    checks = [
        exact("job failed", job["status"], "failed"),
        {"check": "the job records the ingest failure", "passed": "ingest" in (job.get("last_error") or ""),
         "detail": job.get("last_error")},
        exact("nothing was sent to the destination", len(dest_attempts()), 0),
        totals_agree("job totals agree with persisted rows", job["totals_json"], job_rows(token, job["id"])),
    ]
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "job": {k: job.get(k) for k in ("id", "status", "last_error", "export_status")}}


def scenario_terminated_workflow(_: Scenario) -> dict:
    """A workflow ends without finalizing (terminated mid-row): the reconciler marks the job failed."""
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 5))
    held = "A-CUS-0003"
    dest_reset(None, [{"id": "hold", "tenant": "org-a", "external_id": held,
                       "action": "timeout_before_write", "delay_ms": 45000, "times": 1}])
    token = login("org-a")
    tpl_id = create_published_template(token, customer_template("org-a", uuid.uuid4().hex[:8]))
    job = start_job(token, tpl_id, multipart_upload(token, DATA / "org-a" / "customers.csv"))
    wait_until(f"{held} to reach the destination", lambda: attempts_for("org-a", held), 60)
    compose_exec("temporal", "temporal", "workflow", "terminate", "--address", "temporal:7233",
                 "--workflow-id", job["temporal_workflow_id"], "--reason", "harness: execution lost")
    terminated = time.monotonic()
    receipts_at_termination = len(dest_receipts("org-a"))
    job = wait_job(token, job["id"], 180)
    repaired_after = round(time.monotonic() - terminated, 1)
    rows = job_rows(token, job["id"])
    _, logs = service_logs(started)
    checks = [
        exact("job failed", job["status"], "failed"),
        {"check": "the job says its workflow was terminated", "passed": "terminated" in (job.get("last_error") or ""),
         "detail": job.get("last_error")},
        {"check": "repaired by the reconciler within 90s", "passed": repaired_after < 90, "detail": repaired_after},
        {"check": "the reconciler logged the repair",
         "passed": "job reconciled" in logs and f'"jobId":{job["id"]}' in logs, "detail": None},
        totals_agree("job totals agree with persisted rows", job["totals_json"], rows),
        exact(f"{held}: no effect", receipts_for("org-a", held), 0),
        exact("no destination effects after termination", len(dest_receipts("org-a")), receipts_at_termination),
    ]
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "job": {k: job.get(k) for k in ("id", "status", "last_error", "temporal_workflow_id")},
            "repaired_after_s": repaired_after}


def scenario_export_recovery(_: Scenario) -> dict:
    """The results upload fails: the outcome stands, and an export-only retry makes zero destination calls."""
    dest_reset()
    token = login("org-a")
    tpl_id = create_published_template(token, customer_template("org-a", uuid.uuid4().hex[:8]))
    ref = multipart_upload(token, DATA / "org-a" / "customers.csv")
    # A 1-byte hard quota makes MinIO refuse every upload; reads still work.
    mc(f"mc quota set local/{ref['bucket']} --size 1B")
    try:
        job = start_job(token, tpl_id, ref)
        job = wait_job(token, job["id"])
        job = wait_until("the export failure to be recorded",
                         lambda: (j := get_job(token, job["id"]))["export_status"] == "failed" and j, 180)
    finally:
        mc(f"mc quota clear local/{ref['bucket']}")
    source_count = len(read_source("org-a", "customers"))
    checks = [
        exact("migration succeeded despite the export failure", job["status"], "succeeded"),
        {"check": "export failure is visible on the job", "passed": bool(job.get("export_error")),
         "detail": job.get("export_error")},
        exact("results still download (from the database)", download_rows(token, job["id"]), source_count),
    ]
    attempts, receipts = len(dest_attempts()), len(dest_receipts())

    status, body = http("POST", f"{API}/jobs/{job['id']}/export", token=token)
    checks.append(exact("export retry accepted (202)", status, 202))
    checks.append(exact("the export workflow completed", wait_retry(job, suffix="export"),
                        "WORKFLOW_EXECUTION_STATUS_COMPLETED"))
    job = get_job(token, job["id"])
    checks += [
        exact("export retry succeeded", job["export_status"], "succeeded"),
        exact("job outcome unchanged", job["status"], "succeeded"),
        exact("results file covers every row", (job.get("results_ref") or {}).get("rows"), source_count),
        exact("results download from the exported file", download_rows(token, job["id"]), source_count),
        exact("export retry made zero destination calls", len(dest_attempts()), attempts),
        exact("destination effects unchanged", len(dest_receipts()), receipts),
        exact("one export workflow ran", len(workflow_runs(f"{job['temporal_workflow_id']}-export")), 1),
    ]
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "job": {k: job.get(k) for k in ("id", "status", "export_status", "export_error", "results_ref")}}


# ------------------------------------------------- P0 live-stack scenarios
#
# The eight checks the P0 closure record (docs/evidence/P0_CLOSURE_2026-10-19.md)
# left for a real Temporal + MinIO + worker stack. Faults are injected only
# through the stack's own seams: the destination fixture, `docker compose
# pause/kill`, MinIO (`mc`), the Temporal CLI and test-only Postgres triggers
# that are removed again before the scenario returns.

BATCH_TERMINAL = {"succeeded", "failed", "partial", "quarantined"}


def compose(*args: str, check: bool = True) -> str:
    res = subprocess.run(COMPOSE.split() + list(args), cwd=REPO, capture_output=True, text=True, check=False)
    if check and res.returncode != 0:
        raise HarnessError(f"compose {' '.join(args[:2])}: {res.stderr.strip() or res.stdout.strip()}")
    return res.stdout


def psql(sql: str) -> str:
    return compose_exec("postgres", "psql", "-U", "postgres", "-d", "migration", "-v", "ON_ERROR_STOP=1",
                        "-At", "-F", "\t", "-c", sql).strip()


def temporal_cli(*args: str) -> str:
    return compose_exec("temporal", "temporal", *args, "--address", "temporal:7233")


def now_utc() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 5))


def upload_bytes(token: str, filename: str, data: bytes) -> dict:
    boundary = uuid.uuid4().hex
    body = io.BytesIO()
    body.write(f"--{boundary}\r\n".encode())
    body.write(f'Content-Disposition: form-data; name="file"; filename="{filename}"\r\n'.encode())
    body.write(b"Content-Type: application/octet-stream\r\n\r\n")
    body.write(data)
    body.write(f"\r\n--{boundary}--\r\n".encode())
    status, payload = http("POST", f"{API}/files", token=token, raw=body.getvalue(),
                           headers={"content-type": f"multipart/form-data; boundary={boundary}"})
    return ok(status, payload, f"upload {filename}")["source_ref"]


def csv_bytes(prefix: str, count: int, start: int = 0) -> bytes:
    lines = ["external_id,email,name,country"]
    lines += [f"{prefix}-{i:04d},{prefix.lower()}{i}@example.test,Customer {prefix} {i},{('US', 'IN', 'DE')[i % 3]}"
              for i in range(start, start + count)]
    return ("\n".join(lines) + "\n").encode()


def csv_ids(data: bytes) -> list[str]:
    return [r["external_id"] for r in csv.DictReader(io.StringIO(data.decode()))]


def tar_gz(files: dict[str, bytes]) -> bytes:
    import tarfile
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size, info.mtime, info.mode = len(data), 1_700_000_000, 0o644
            tar.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def keyed_template(token: str, tenant: str, template_key: str, entity: str,
                   customize: Callable[[dict], None] | None = None) -> int:
    """A published customer template with a template_key (what batch manifests name)."""
    tpl = customer_template(tenant, template_key)
    tpl["template_key"] = template_key
    tpl["schema_json"]["destination"]["url"] = f"{DEST_INTERNAL}/v1/{entity}"
    if customize:
        customize(tpl["schema_json"])
    return create_published_template(token, tpl)


def get_batch(token: str, batch_id: int) -> dict:
    return ok(*http("GET", f"{API}/batches/{batch_id}", token=token), "get batch")


def wait_batch(token: str, batch_id: int, timeout_s: int = JOB_TIMEOUT_S) -> dict:
    return wait_until(f"batch {batch_id} to reach a terminal status",
                      lambda: (b := get_batch(token, batch_id))["status"] in BATCH_TERMINAL and b, timeout_s)


def stages_by_key(batch: dict) -> dict[str, dict]:
    return {s["stage_key"]: s for s in batch.get("stages") or []}


def receipt_count(tenant: str, ids: list[str]) -> dict[str, int]:
    wanted = set(ids)
    counts = {k: 0 for k in ids}
    for r in dest_receipts(tenant):
        if r["external_id"] in wanted:
            counts[r["external_id"]] += 1
    return counts


def contains(name: str, haystack: Any, needle: str) -> dict:
    return {"check": name, "passed": needle.lower() in str(haystack or "").lower(), "detail": haystack}


def stage_summary(token: str, batch: dict) -> dict:
    out = {}
    for key, st in stages_by_key(batch).items():
        job = get_job(token, st["job_id"]) if st.get("job_id") else None
        out[key] = {"status": st["status"], "error": st.get("error_message"), "job_id": st.get("job_id"),
                    "job_status": job and job["status"], "job_last_error": job and job.get("last_error"),
                    "template": [st.get("rule_template_id"), st.get("rule_template_version")]}
    return out


def scenario_batch_stage_verdicts(_: Scenario) -> dict:
    """A1 on live workflows: empty, errored and cancelled children fail their stage; dependents do not run."""
    run = uuid.uuid4().hex[:8]
    held = f"A1C{run}-0001"
    dest_reset(None, [{"id": "hold-cancel-stage", "tenant": "org-a", "external_id": held,
                       "action": "timeout_before_write", "delay_ms": 60000, "times": 1}])
    token = login("org-a")
    tk = f"hx-a1-{run}"
    keyed_template(token, "org-a", tk, "a1_customers")
    files = {
        "ok.csv": csv_bytes(f"A1O{run}", 5),
        "empty.csv": b"external_id,email,name,country\n",
        "broken.json": b"this file is not json\n",
        "cancel.csv": csv_bytes(f"A1C{run}", 5),
        "dep.csv": csv_bytes(f"A1D{run}", 3),
        "dep_ok.csv": csv_bytes(f"A1K{run}", 3),
    }
    manifest = {"version": 1, "batchId": f"a1-{run}", "onStageFailure": "continue", "stages": [
        {"id": "ok", "file": "ok.csv", "templateKey": tk},
        {"id": "empty", "file": "empty.csv", "templateKey": tk},
        {"id": "broken", "file": "broken.json", "templateKey": tk},
        {"id": "cancel", "file": "cancel.csv", "templateKey": tk},
        {"id": "dep", "file": "dep.csv", "templateKey": tk, "dependsOn": ["empty"]},
        {"id": "dep_ok", "file": "dep_ok.csv", "templateKey": tk, "dependsOn": ["ok"]},
    ]}
    archive = tar_gz({"manifest.json": json.dumps(manifest).encode(), **files})
    ref = upload_bytes(token, f"a1-{run}.tar.gz", archive)
    batch = ok(*http("POST", f"{API}/batches", token=token, body={"source_ref": ref}), "create batch")

    def cancel_stage_job() -> int | None:
        st = stages_by_key(get_batch(token, batch["id"])).get("cancel") or {}
        return st.get("job_id")
    cancel_job = wait_until("the cancel stage's job", cancel_stage_job, 120)
    wait_until(f"{held} to reach the destination", lambda: attempts_for("org-a", held), 120)
    cancel_status, cancel_body = http("POST", f"{API}/jobs/{cancel_job}/cancel", token=token)
    batch = wait_batch(token, batch["id"], 300)
    stages = stage_summary(token, batch)
    s = {k: v for k, v in stages.items()}
    ids = {name: csv_ids(data) for name, data in files.items() if name.endswith(".csv")}
    cancel_receipts = receipt_count("org-a", ids["cancel.csv"])
    cancel_rows = {(r.get("row_json") or {}).get("external_id"): r["status"] for r in job_rows(token, cancel_job)}
    dep_jobs = psql(f"SELECT count(*) FROM jobs WHERE batch_stage_id = "
                    f"(SELECT id FROM batch_stages WHERE batch_id = {batch['id']} AND stage_key = 'dep')")
    checks = [
        exact("operator cancel of the stage job accepted", cancel_status, 200),
        exact("batch is partial (2 stages succeeded, 4 failed or skipped)", batch["status"], "partial"),
        exact("ok: stage succeeded", s["ok"]["status"], "succeeded"),
        exact("ok: job succeeded", s["ok"]["job_status"], "succeeded"),
        exact("empty: stage failed", s["empty"]["status"], "failed"),
        exact("empty: job failed (no rows read)", s["empty"]["job_status"], "failed"),
        contains("empty: stage reason is the persisted job verdict", s["empty"]["error"], "no source rows were read"),
        exact("broken: stage failed", s["broken"]["status"], "failed"),
        exact("broken: job failed", s["broken"]["job_status"], "failed"),
        contains("broken: stage reason is an execution error", s["broken"]["error"], "execution error"),
        contains("broken: job records the ingest failure", s["broken"]["job_last_error"], "ingest"),
        exact("cancel: stage failed", s["cancel"]["status"], "failed"),
        exact("cancel: job cancelled", s["cancel"]["job_status"], "cancelled"),
        contains("cancel: stage reason says cancelled", s["cancel"]["error"], "cancel"),
        exact("dep (needs empty): stage failed", s["dep"]["status"], "failed"),
        contains("dep: skipped because its dependency failed", s["dep"]["error"], "failed dependency"),
        exact("dep: no job was created", dep_jobs, "0"),
        exact("dep_ok (needs ok): stage succeeded", s["dep_ok"]["status"], "succeeded"),
        exact("ok: one receipt per record", receipt_count("org-a", ids["ok.csv"]), {k: 1 for k in ids["ok.csv"]}),
        exact("dep_ok: one receipt per record", receipt_count("org-a", ids["dep_ok.csv"]),
              {k: 1 for k in ids["dep_ok.csv"]}),
        exact("dep: no destination effects", sum(receipt_count("org-a", ids["dep.csv"]).values()), 0),
        exact(f"cancel: held record {held} has no effect", cancel_receipts[held], 0),
        exact("cancel: effects only for rows the job recorded as succeeded",
              sorted(k for k, n in cancel_receipts.items() if n),
              sorted(k for k, st in cancel_rows.items() if st == "succeeded")),
    ]
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "batch": {k: batch.get(k) for k in ("id", "status", "error_message", "temporal_workflow_id")},
            "stages": stages, "cancel_response": cancel_body if cancel_status != 200 else None}


def scenario_batch_lifecycle_live(_: Scenario) -> dict:
    """A2 with the reconciler running: an unacknowledged batch start and a terminated parent converge."""
    started = now_utc()
    run = uuid.uuid4().hex[:8]
    token = login("org-a")
    tk = f"hx-a2-{run}"
    keyed_template(token, "org-a", tk, "a2_customers")
    checks: list[dict] = []

    # (a) Lost start acknowledgement: the bridge (inside the orchestrator) is
    # frozen while the API starts the batch, so the API's 20s bridge timeout
    # expires with the outcome unknown. The batch must stay pending, and then
    # converge to whatever Temporal actually did.
    dest_reset()
    ack_files = {"one.csv": csv_bytes(f"A2S{run}", 5)}
    ack_manifest = {"version": 1, "batchId": f"a2-ack-{run}", "stages": [{"id": "one", "file": "one.csv", "templateKey": tk}]}
    ref = upload_bytes(token, f"a2-ack-{run}.tar.gz",
                       tar_gz({"manifest.json": json.dumps(ack_manifest).encode(), **ack_files}))
    compose("pause", "orchestrator")
    try:
        t0 = time.monotonic()
        status, body = http("POST", f"{API}/batches", token=token, body={"source_ref": ref}, timeout=90)
        api_wait = round(time.monotonic() - t0, 1)
        row = psql(f"SELECT id, status, temporal_workflow_id FROM batches WHERE org_id = 1 "
                   f"AND source_ref->>'source_id' = '{ref['source_id']}' ORDER BY id DESC LIMIT 1").split("\t")
    finally:
        compose("unpause", "orchestrator")
    unpaused = time.monotonic()
    ack_batch_id, status_after_api, ack_wid = int(row[0]), row[1], row[2]
    checks += [
        exact("(a) API reports the start as unknown (502)", status, 502),
        contains("(a) API says the batch will be reconciled", body, "will be reconciled"),
        exact("(a) batch left pending, not failed, after an ambiguous start", status_after_api, "pending"),
    ]
    ack_batch = wait_batch(token, ack_batch_id, 180)
    converged_after = round(time.monotonic() - unpaused, 1)
    runs = workflow_runs(ack_wid)
    branch = "workflow started late" if runs else "workflow never started"
    if runs:
        checks += [
            exact("(a) workflow ran: batch succeeded", ack_batch["status"], "succeeded"),
            exact("(a) workflow ran: one receipt per record",
                  receipt_count("org-a", csv_ids(ack_files["one.csv"])), {k: 1 for k in csv_ids(ack_files["one.csv"])}),
        ]
    else:
        checks += [
            exact("(a) no workflow: batch failed", ack_batch["status"], "failed"),
            contains("(a) no workflow: reason says it never started", ack_batch.get("error_message"), "never started"),
            exact("(a) no workflow: nothing sent", len(dest_attempts()), 0),
        ]

    # (a2) The other branch of a lost acknowledgement, made deterministic: the
    # start reaches Temporal but the API never records it. The batch row is
    # inserted exactly as POST /batches does and the workflow is started with
    # the Temporal CLI as the bridge does; nothing ever marks it running from
    # the API side.
    dest_reset()
    late_files = {"one.csv": csv_bytes(f"A2L{run}", 5)}
    late_manifest = {"version": 1, "batchId": f"a2-late-{run}",
                     "stages": [{"id": "one", "file": "one.csv", "templateKey": tk}]}
    late_ref = upload_bytes(token, f"a2-late-{run}.tar.gz",
                            tar_gz({"manifest.json": json.dumps(late_manifest).encode(), **late_files}))
    late_wid = f"batch-1-{uuid.uuid4().hex}"
    late_id = int(psql(
        "INSERT INTO batches (org_id, connector_id, source_ref, status, temporal_workflow_id, started_at) "
        f"VALUES (1, NULL, '{json.dumps(late_ref)}'::jsonb, 'pending'::batch_status, '{late_wid}', now()) "
        "RETURNING id").splitlines()[0])
    temporal_cli("workflow", "start", "--type", "BatchWorkflow", "--task-queue", "migration",
                 "--workflow-id", late_wid, "--input", json.dumps({
                     "orgId": 1, "batchId": late_id, "connectorId": None, "sourceId": late_ref["source_id"],
                     "bucket": late_ref["bucket"], "key": late_ref["key"], "filename": f"a2-late-{run}.tar.gz",
                     "etag": late_ref.get("etag") or "", "size": late_ref.get("size") or 0}))
    late_batch = wait_batch(token, late_id, 180)
    late_ids = csv_ids(late_files["one.csv"])
    checks += [
        exact("(a2) unacknowledged but started: batch succeeded", late_batch["status"], "succeeded"),
        exact("(a2) its stage succeeded", [s["status"] for s in late_batch["stages"]], ["succeeded"]),
        exact("(a2) one receipt per record", receipt_count("org-a", late_ids), {k: 1 for k in late_ids}),
        exact("(a2) one workflow execution", len(workflow_runs(late_wid)), 1),
    ]

    # (b) Parent termination mid-stage: the reconciler finalizes the batch
    # from its persisted stages and the child job from its terminated run.
    held = f"A2T{run}-0001"
    dest_reset(None, [{"id": "hold", "tenant": "org-a", "external_id": held,
                       "action": "timeout_before_write", "delay_ms": 60000, "times": 1}])
    t_files = {"s1.csv": csv_bytes(f"A2T{run}", 5), "s2.csv": csv_bytes(f"A2U{run}", 3)}
    t_manifest = {"version": 1, "batchId": f"a2-term-{run}", "stages": [
        {"id": "s1", "file": "s1.csv", "templateKey": tk}, {"id": "s2", "file": "s2.csv", "templateKey": tk}]}
    ref = upload_bytes(token, f"a2-term-{run}.tar.gz",
                       tar_gz({"manifest.json": json.dumps(t_manifest).encode(), **t_files}))
    t_batch = ok(*http("POST", f"{API}/batches", token=token, body={"source_ref": ref}), "create batch")
    wait_until(f"{held} to reach the destination", lambda: attempts_for("org-a", held), 120)
    s1_job = stages_by_key(get_batch(token, t_batch["id"]))["s1"]["job_id"]
    temporal_cli("workflow", "terminate", "--workflow-id", t_batch["temporal_workflow_id"],
                 "--reason", "harness: batch parent lost")
    terminated = time.monotonic()
    receipts_at_termination = len(dest_receipts("org-a"))
    t_batch = wait_batch(token, t_batch["id"], 180)
    repaired_after = round(time.monotonic() - terminated, 1)
    s1 = wait_job(token, s1_job, 180)
    stages = stage_summary(token, t_batch)
    _, logs = service_logs(started)
    checks += [
        exact("(b) batch failed", t_batch["status"], "failed"),
        contains("(b) batch reason names the termination", t_batch.get("error_message"), "terminated"),
        {"check": "(b) batch repaired by the reconciler within 90s", "passed": repaired_after < 90,
         "detail": repaired_after},
        {"check": "(b) reconciler logged the batch repair",
         "passed": "batch reconciled" in logs and f'"batchId":{t_batch["id"]}' in logs, "detail": None},
        exact("(b) s1 stage failed", stages["s1"]["status"], "failed"),
        contains("(b) s1 reason: batch ended before the stage finished", stages["s1"]["error"], "batch ended"),
        exact("(b) s1 job failed", s1["status"], "failed"),
        contains("(b) s1 job says its workflow was terminated", s1.get("last_error"), "terminated"),
        exact("(b) s2 stage failed without running", [stages["s2"]["status"], stages["s2"]["job_id"]], ["failed", None]),
        exact(f"(b) {held}: no effect", receipts_for("org-a", held), 0),
        exact("(b) s2 records: no effects", sum(receipt_count("org-a", csv_ids(t_files["s2.csv"])).values()), 0),
        exact("(b) no destination effects after termination", len(dest_receipts("org-a")), receipts_at_termination),
        totals_agree("(b) s1 job totals agree with persisted rows", s1["totals_json"], job_rows(token, s1_job)),
    ]
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "lost_ack": {"batch_id": ack_batch_id, "workflow_id": ack_wid, "api_status": status,
                         "api_wait_s": api_wait, "branch": branch, "final": ack_batch["status"],
                         "error_message": ack_batch.get("error_message"), "converged_after_s": converged_after},
            "started_unacknowledged": {"batch_id": late_id, "workflow_id": late_wid, "status": late_batch["status"]},
            "terminated": {"batch_id": t_batch["id"], "workflow_id": t_batch["temporal_workflow_id"],
                           "status": t_batch["status"], "error_message": t_batch.get("error_message"),
                           "repaired_after_s": repaired_after, "stages": stages}}


def pause_state(workflow_id: str) -> dict:
    """The workflow's own answer to the pauseState query (control.PauseState)."""
    out = temporal_cli("workflow", "query", "--workflow-id", workflow_id, "--name", "pauseState", "--output", "json")
    found: list[dict] = []

    def walk(node: Any) -> None:
        if isinstance(node, dict):
            if "paused" in node or "lastCommandId" in node:
                found.append(node)
            for v in node.values():
                walk(v)
        elif isinstance(node, list):
            for v in node:
                walk(v)
    walk(json.loads(out))
    if not found:
        raise HarnessError(f"pauseState query returned nothing usable: {out[:300]}")
    return {"paused": bool(found[0].get("paused")), "lastCommandId": found[0].get("lastCommandId", ""),
            "acknowledged": bool(found[0].get("acknowledged"))}


def control_columns(job_id: int) -> list[str]:
    return psql(f"SELECT status, COALESCE(control_requested, '-'), COALESCE(control_command_id, '-') "
                f"FROM jobs WHERE id = {job_id}").split("\t")


def idle_for(seconds: float) -> dict:
    """Destination attempts and persisted rows do not move for `seconds`."""
    before = len(dest_attempts())
    time.sleep(seconds)
    return {"before": before, "after": len(dest_attempts())}


PAUSE_WRITE_FAULT = """
DROP TRIGGER IF EXISTS harness_fail_pause_write ON jobs;
DROP SEQUENCE IF EXISTS harness_pause_fault_seq;
CREATE SEQUENCE harness_pause_fault_seq;
CREATE OR REPLACE FUNCTION harness_fail_pause_write() RETURNS trigger AS $$
BEGIN
  IF NEW.id = {job_id} THEN
    IF OLD.status = 'running'::job_status AND NEW.status = 'paused'::job_status
       AND OLD.control_command_id IS NOT NULL THEN
      -- nextval is not transactional: only the first such write fails.
      IF nextval('harness_pause_fault_seq') = 1 THEN
        RAISE EXCEPTION 'harness: injected failure of the pause status write';
      END IF;
    END IF;
  END IF;
  RETURN NEW;
END $$ LANGUAGE plpgsql;
CREATE TRIGGER harness_fail_pause_write BEFORE UPDATE ON jobs
  FOR EACH ROW EXECUTE FUNCTION harness_fail_pause_write();
"""

PAUSE_WRITE_FAULT_CLEAR = """
DROP TRIGGER IF EXISTS harness_fail_pause_write ON jobs;
DROP FUNCTION IF EXISTS harness_fail_pause_write();
DROP SEQUENCE IF EXISTS harness_pause_fault_seq;
"""


def scenario_pause_live(_: Scenario) -> dict:
    """A3 live: pause is acknowledged at a row boundary; a failed status write is converged by the reconciler."""
    started = now_utc()
    source_path = generated_customers("org-a", 300)
    with source_path.open(newline="", encoding="utf-8") as f:
        source = list(csv.DictReader(f))
    dest_reset()
    token = login("org-a")
    tpl_id = create_published_template(token, customer_template("org-a", uuid.uuid4().hex[:8]))
    job = start_job(token, tpl_id, multipart_upload(token, source_path))
    wid = job["temporal_workflow_id"]
    wait_until("20 records at the destination", lambda: len(dest_receipts("org-a")) >= 20, 120, 0.2)
    checks: list[dict] = []

    # (a) Row-level acknowledgement on a live run.
    status, body = http("POST", f"{API}/jobs/{job['id']}/pause", token=token)
    checks.append(exact("(a) pause confirmed by the workflow (200)", status, 200))
    checks.append(exact("(a) API status paused", (body or {}).get("status"), "paused"))
    checks.append(exact("(a) control request cleared after confirmation", control_columns(job["id"]), ["paused", "-", "-"]))
    ack = wait_until("the pause to be acknowledged", lambda: (s := pause_state(wid))["acknowledged"] and s, 30, 0.5)
    checks.append(exact("(a) workflow acknowledged the pause", [ack["paused"], ack["acknowledged"]], [True, True]))
    idle = idle_for(10)
    checks.append(exact("(a) no destination call for 10s after the acknowledgement", idle["after"], idle["before"]))
    rows_paused = len(job_rows(token, job["id"]))
    checks.append({"check": "(a) the run was paused mid-way", "passed": 0 < rows_paused < len(source),
                   "detail": rows_paused})
    status, body = http("POST", f"{API}/jobs/{job['id']}/resume", token=token)
    checks.append(exact("(a) resume confirmed (200, running)", [status, (body or {}).get("status")], [200, "running"]))
    wait_until("progress after resume", lambda: len(dest_attempts()) > idle["after"] + 10, 60, 0.2)

    # (b) The signal is accepted but the API's status write fails.
    psql(PAUSE_WRITE_FAULT.format(job_id=job["id"]))
    try:
        status, body = http("POST", f"{API}/jobs/{job['id']}/pause", token=token)
        after_api = control_columns(job["id"])
        state = pause_state(wid)
        checks += [
            exact("(b) API reports the failed write (500)", status, 500),
            exact("(b) job still running with the pause recorded", after_api[:2], ["running", "pause"]),
            exact("(b) the workflow applied exactly that command",
                  [state["paused"], state["lastCommandId"]], [True, after_api[2]]),
        ]
        failed_at = time.monotonic()
        converged = wait_until("the reconciler to converge the pause",
                               lambda: (c := control_columns(job["id"]))[0] == "paused" and c, 120)
        converged_after = round(time.monotonic() - failed_at, 1)
        checks.append(exact("(b) reconciler wrote paused and cleared the request", converged, ["paused", "-", "-"]))
        checks.append({"check": "(b) converged within 90s", "passed": converged_after < 90, "detail": converged_after})
        fault_fired = psql("SELECT last_value FROM harness_pause_fault_seq")
    finally:
        psql(PAUSE_WRITE_FAULT_CLEAR)
    checks.append(exact("(b) the injected fault fired once and the reconciler write passed", fault_fired, "2"))
    _, logs = service_logs(started)
    checks.append({"check": "(b) reconciler logged the control repair",
                   "passed": "job control reconciled" in logs and f'"jobId":{job["id"]}' in logs, "detail": None})
    wait_until("the pause to be acknowledged", lambda: pause_state(wid)["acknowledged"], 30, 0.5)
    idle_b = idle_for(8)
    checks.append(exact("(b) no destination call while paused", idle_b["after"], idle_b["before"]))
    status, body = http("POST", f"{API}/jobs/{job['id']}/resume", token=token)
    checks.append(exact("(b) resume confirmed (200, running)", [status, (body or {}).get("status")], [200, "running"]))
    job = wait_job(token, job["id"], 600)
    rows = job_rows(token, job["id"])
    rec = reconcile(tenant="org-a", source=source, rows=rows, receipts=dest_receipts("org-a"),
                    all_receipts=dest_receipts(), job=job, expect_failed=set())
    checks += rec.checks
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "job": {k: job.get(k) for k in ("id", "status", "totals_json", "temporal_workflow_id")},
            "rows_when_paused": rows_paused}


def mc_put(bucket: str, key: str, data: bytes) -> None:
    cmd = COMPOSE.split() + ["exec", "-T", "minio", "sh", "-c",
                             'mc alias set local http://localhost:9000 "$MINIO_ROOT_USER" "$MINIO_ROOT_PASSWORD"'
                             f' >/dev/null && mc pipe "local/{bucket}/{key}"']
    res = subprocess.run(cmd, cwd=REPO, input=data, capture_output=True, check=False)
    if res.returncode != 0:
        raise HarnessError(f"mc pipe {key}: {res.stderr.decode(errors='replace')}")


def object_etag(bucket: str, key: str) -> str:
    out = mc(f'mc stat --json "local/{bucket}/{key}"')
    return json.loads(out).get("etag", "")


def schedule_runs(schedule_temporal_id: str) -> list[dict]:
    q = urllib.parse.quote(f'TemporalScheduledById="{schedule_temporal_id}"')
    payload = ok(*http("GET", f"{TEMPORAL_HTTP}/api/v1/namespaces/default/workflows?query={q}&pageSize=100"),
                 "list schedule runs")
    return payload.get("executions") or []


def workflow_result(workflow_id: str, run_id: str = "") -> Any:
    q = "maximumPageSize=1000" + (f"&execution.runId={run_id}" if run_id else "")
    page = ok(*http("GET", f"{TEMPORAL_HTTP}/api/v1/namespaces/default/workflows/"
                           f"{urllib.parse.quote(workflow_id)}/history?{q}"), "workflow history")
    for ev in reversed(page.get("history", {}).get("events", [])):
        attrs = ev.get("workflowExecutionCompletedEventAttributes")
        if attrs:
            payloads = (attrs.get("result") or {}).get("payloads") or []
            return json.loads(base64.b64decode(payloads[0]["data"])) if payloads else None
    return None


def trigger_and_wait(token: str, schedule: dict) -> dict:
    """Trigger a schedule and return the result of the WatchPrefixWorkflow run it started."""
    sid = schedule["temporal_schedule_id"]
    before = {r["execution"]["runId"] for r in schedule_runs(sid)}
    ok(*http("POST", f"{API}/schedules/{schedule['id']}/trigger", token=token), "trigger schedule")

    def finished() -> dict | None:
        for r in schedule_runs(sid):
            if r["execution"]["runId"] not in before and r.get("status") != "WORKFLOW_EXECUTION_STATUS_RUNNING":
                return r
        return None
    run = wait_until(f"schedule {schedule['id']} to run", finished, 120)
    return {"workflow_id": run["execution"]["workflowId"], "status": run.get("status"),
            "result": workflow_result(run["execution"]["workflowId"], run["execution"]["runId"])}


def schedule_jobs(schedule_id: int) -> list[dict]:
    out = psql(f"SELECT id, temporal_workflow_id, status FROM jobs WHERE schedule_id = {schedule_id} ORDER BY id")
    return [dict(zip(("id", "workflow_id", "status"), ln.split("\t"))) for ln in out.splitlines() if ln]


def scenario_two_schedules_redelivery(_: Scenario) -> dict:
    """A4 live: two schedules over one watched connector each execute once; redelivery adds nothing."""
    run = uuid.uuid4().hex[:8]
    dest_reset()
    token = login("org-a")
    prefix = f"orgs/1/harness-a4-{run}/"
    created: dict[str, Any] = {"schedules": [], "connector": None, "prefix": prefix}
    checks: list[dict] = []
    try:
        conn = ok(*http("POST", f"{API}/connectors", token=token, body={
            "name": f"harness-a4-{run}", "connector_kind": "watched_prefix",
            "config_json": {"bucket": "migration", "prefix": prefix, "glob": "*.csv"}}), "create connector")
        created["connector"] = conn["id"]
        schedules = []
        for n in (1, 2):
            tpl_id = keyed_template(token, "org-a", f"hx-a4-{run}-s{n}", f"a4_s{n}")
            sch = ok(*http("POST", f"{API}/schedules", token=token, body={
                "name": f"harness-a4-{run}-s{n}", "rule_template_id": tpl_id, "rule_template_version": 1,
                "connector_id": conn["id"], "spec": {"every": "720h"}, "enabled": False}), "create schedule")
            created["schedules"].append(sch["id"])
            schedules.append(sch)
        data = (DATA / "org-a" / "customers.csv").read_bytes()
        source_ids = csv_ids(data)
        mc_put("migration", prefix + "customers.csv", data)

        first = [trigger_and_wait(token, s) for s in schedules]
        jobs = [schedule_jobs(s["id"]) for s in schedules]
        for n, js in enumerate(jobs, 1):
            checks.append(exact(f"schedule {n}: exactly one job for the object", len(js), 1))
        finals = [wait_job(token, int(js[0]["id"]), 300) for js in jobs if js]
        checks.append(exact("the two jobs have distinct execution ids",
                            len({j["temporal_workflow_id"] for j in finals}), 2))
        for n, j in enumerate(finals, 1):
            checks.append(exact(f"schedule {n}: job succeeded with every row", [j["status"], totals_counters(j["totals_json"])],
                                ["succeeded", {"processed": len(source_ids), "failed": 0, "unresolved": 0,
                                               "total": len(source_ids)}]))
        receipts = dest_receipts("org-a")
        for n in (1, 2):
            per = {k: 0 for k in source_ids}
            for r in receipts:
                if r["entity"] == f"a4_s{n}" and r["external_id"] in per:
                    per[r["external_id"]] += 1
            checks.append(exact(f"schedule {n}: one destination effect per record", per, {k: 1 for k in source_ids}))
        attempts_before = len(dest_attempts())

        # Redelivery 1: same schedules fire again; their own cursors say seen.
        again = [trigger_and_wait(token, s) for s in schedules]
        # Redelivery 2: schedule 1's cursor advance is lost (cleared), so the
        # object is rediscovered and must resolve to the existing intent.
        psql(f"UPDATE connectors SET config_json = config_json #- '{{cursor,bySchedule,{schedules[0]['id']}}}' "
             f"WHERE id = {conn['id']}")
        lost_cursor = trigger_and_wait(token, schedules[0])
        checks += [
            exact("redelivery: both schedules skip the object they have seen",
                  [(r["result"] or {}).get("started") for r in again], [0, 0]),
            exact("lost cursor: schedule 1 rediscovers the object but starts nothing",
                  [(lost_cursor["result"] or {}).get(k) for k in ("listed", "started", "skipped")], [1, 0, 1]),
            exact("still exactly one job per schedule", [len(schedule_jobs(s["id"])) for s in schedules], [1, 1]),
            exact("redeliveries made zero destination calls", len(dest_attempts()), attempts_before),
            exact("each job's workflow ran once", [len(workflow_runs(j["temporal_workflow_id"])) for j in finals], [1, 1]),
        ]
        cursor = json.loads(psql(f"SELECT config_json->'cursor' FROM connectors WHERE id = {conn['id']}") or "null")
        checks.append(exact("cursors are kept per schedule",
                            sorted((cursor or {}).get("bySchedule", {}).keys()), sorted(str(s["id"]) for s in schedules)))
        return {"passed": all(c["passed"] for c in checks), "checks": checks,
                "connector": conn["id"], "schedules": [s["id"] for s in schedules],
                "jobs": [{k: j.get(k) for k in ("id", "status", "temporal_workflow_id")} for j in finals],
                "watch_runs": {"first": first, "again": again, "lost_cursor": lost_cursor}, "cursor": cursor}
    finally:
        for sid in created["schedules"]:
            http("DELETE", f"{API}/schedules/{sid}", token=token)
        if created["connector"]:
            http("DELETE", f"{API}/connectors/{created['connector']}", token=token)
        mc(f'mc rm --recursive --force "local/migration/{prefix}"')


def scenario_archive_overwrite(_: Scenario) -> dict:
    """F3 against MinIO: an archive overwritten before unpack, and a staged file overwritten before its stage runs."""
    run = uuid.uuid4().hex[:8]
    dest_reset()
    token = login("org-a")
    tk = f"hx-f3-{run}"
    keyed_template(token, "org-a", tk, "f3_customers")
    checks: list[dict] = []

    # (a) Archive overwrite before unpack. The worker is stopped so the
    # overwrite deterministically lands between registration and unpack; the
    # batch row and workflow start are exactly what POST /batches issues.
    v1 = {"one.csv": csv_bytes(f"F3A{run}", 5)}
    v2 = {"one.csv": csv_bytes(f"F3B{run}", 5)}
    manifest = {"version": 1, "batchId": f"f3-{run}", "stages": [{"id": "one", "file": "one.csv", "templateKey": tk}]}
    ref = upload_bytes(token, f"f3-{run}.tar.gz", tar_gz({"manifest.json": json.dumps(manifest).encode(), **v1}))
    registered = psql(f"SELECT etag FROM sources WHERE id = {ref['source_id']}")
    wid = f"batch-1-{uuid.uuid4().hex}"
    compose("stop", "orchestrator")
    try:
        batch_id = int(psql(
            "INSERT INTO batches (org_id, connector_id, source_ref, status, temporal_workflow_id, started_at) "
            f"VALUES (1, NULL, '{json.dumps(ref)}'::jsonb, 'pending'::batch_status, '{wid}', now()) "
            "RETURNING id").splitlines()[0])
        temporal_cli("workflow", "start", "--type", "BatchWorkflow", "--task-queue", "migration",
                     "--workflow-id", wid, "--input", json.dumps({
                         "orgId": 1, "batchId": batch_id, "sourceId": ref["source_id"], "bucket": ref["bucket"],
                         "key": ref["key"], "filename": f"f3-{run}.tar.gz", "etag": registered}))
        mc_put(ref["bucket"], ref["key"], tar_gz({"manifest.json": json.dumps(manifest).encode(), **v2}))
        overwritten = object_etag(ref["bucket"], ref["key"])
    finally:
        compose("start", "orchestrator")
    batch = wait_batch(token, batch_id, 180)
    stage_jobs = psql(f"SELECT count(*) FROM jobs WHERE batch_id = {batch_id}")
    checks += [
        {"check": "(a) the archive really changed", "passed": overwritten and overwritten != registered,
         "detail": {"registered": registered, "now": overwritten}},
        {"check": "(a) batch did not succeed", "passed": batch["status"] in ("quarantined", "failed"),
         "detail": batch["status"]},
        contains("(a) batch says the archive changed since registration", batch.get("error_message"), "changed"),
        exact("(a) no stages were materialized", len(batch.get("stages") or []), 0),
        exact("(a) no stage jobs", stage_jobs, "0"),
        exact("(a) no effects for either version",
              sum(receipt_count("org-a", csv_ids(v1["one.csv"]) + csv_ids(v2["one.csv"])).values()), 0),
    ]

    # (b) Stage overwrite before execution: s2's staged object is replaced
    # while s1 runs; s2 must refuse to read it.
    s1 = csv_bytes(f"F3S{run}", 120)
    s2_v1, s2_v2 = csv_bytes(f"F3T{run}", 5), csv_bytes(f"F3U{run}", 5)
    manifest_b = {"version": 1, "batchId": f"f3b-{run}", "onStageFailure": "continue", "stages": [
        {"id": "s1", "file": "s1.csv", "templateKey": tk}, {"id": "s2", "file": "s2.csv", "templateKey": tk}]}
    ref_b = upload_bytes(token, f"f3b-{run}.tar.gz",
                         tar_gz({"manifest.json": json.dumps(manifest_b).encode(), "s1.csv": s1, "s2.csv": s2_v1}))
    batch_b = ok(*http("POST", f"{API}/batches", token=token, body={"source_ref": ref_b}), "create batch")
    wait_until("s1 to start", lambda: (stages_by_key(get_batch(token, batch_b["id"])).get("s1") or {}).get("job_id"), 120)
    s2_key = f"batches/{batch_b['id']}/stages/s2/s2.csv"
    staged_etag = object_etag(ref_b["bucket"], s2_key)
    mc_put(ref_b["bucket"], s2_key, s2_v2)
    replaced_etag = object_etag(ref_b["bucket"], s2_key)
    s1_rows_at_overwrite = len(dest_receipts("org-a"))
    batch_b = wait_batch(token, batch_b["id"], 300)
    stages = stage_summary(token, batch_b)
    checks += [
        {"check": "(b) s2 was overwritten while s1 was still running",
         "passed": s1_rows_at_overwrite < 120 and staged_etag != replaced_etag,
         "detail": {"s1_receipts_at_overwrite": s1_rows_at_overwrite, "staged": staged_etag, "now": replaced_etag}},
        exact("(b) s1 succeeded", stages["s1"]["status"], "succeeded"),
        exact("(b) s2 failed", stages["s2"]["status"], "failed"),
        exact("(b) s2 job failed", stages["s2"]["job_status"], "failed"),
        contains("(b) s2 job says its source changed", stages["s2"]["job_last_error"], "changed"),
        exact("(b) batch partial", batch_b["status"], "partial"),
        exact("(b) s1: one effect per record", receipt_count("org-a", csv_ids(s1)), {k: 1 for k in csv_ids(s1)}),
        exact("(b) s2: no effects for either version",
              sum(receipt_count("org-a", csv_ids(s2_v1) + csv_ids(s2_v2)).values()), 0),
    ]
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "archive": {"batch_id": batch_id, "workflow_id": wid, "status": batch["status"],
                        "error_message": batch.get("error_message"), "registered_etag": registered,
                        "overwritten_etag": overwritten},
            "stage": {"batch_id": batch_b["id"], "status": batch_b["status"], "stages": stages,
                      "staged_etag": staged_etag, "replaced_etag": replaced_etag}}


def history_events(workflow_id: str, run_id: str = "") -> list[dict]:
    events: list[dict] = []
    token_ = ""
    while True:
        q = "maximumPageSize=1000" + (f"&execution.runId={run_id}" if run_id else "")
        if token_:
            q += f"&nextPageToken={urllib.parse.quote(token_)}"
        page = ok(*http("GET", f"{TEMPORAL_HTTP}/api/v1/namespaces/default/workflows/"
                               f"{urllib.parse.quote(workflow_id)}/history?{q}"), "workflow history")
        events += page.get("history", {}).get("events", [])
        token_ = page.get("nextPageToken") or ""
        if not token_:
            return events


def activity_outcomes(workflow_id: str, run_id: str, activity_type: str) -> list[dict]:
    """Scheduled activities of one type with their attempt and failure, in order."""
    events = history_events(workflow_id, run_id)
    scheduled: dict[str, dict] = {}
    for ev in events:
        a = ev.get("activityTaskScheduledEventAttributes")
        if a and a.get("activityType", {}).get("name") == activity_type:
            scheduled[ev["eventId"]] = {"activity_id": a.get("activityId"), "attempt": None, "outcome": "pending",
                                        "failure": None}
    for ev in events:
        for kind in ("activityTaskStartedEventAttributes", "activityTaskCompletedEventAttributes",
                     "activityTaskFailedEventAttributes", "activityTaskTimedOutEventAttributes"):
            a = ev.get(kind)
            if not a or a.get("scheduledEventId") not in scheduled:
                continue
            item = scheduled[a["scheduledEventId"]]
            if kind.startswith("activityTaskStarted"):
                item["attempt"] = a.get("attempt")
            elif kind.startswith("activityTaskCompleted"):
                item["outcome"] = "completed"
                payloads = (a.get("result") or {}).get("payloads") or []
                item["result"] = json.loads(base64.b64decode(payloads[0]["data"])) if payloads else None
            else:
                item["outcome"] = "failed" if "Failed" in kind else "timed_out"
                item["failure"] = (a.get("failure") or {}).get("message")
                info = (a.get("failure") or {}).get("applicationFailureInfo") or {}
                item["failure_type"] = info.get("type")
    return list(scheduled.values())


def latest_run(workflow_id: str) -> dict:
    runs = workflow_runs(workflow_id)
    if not runs:
        raise HarnessError(f"no runs of {workflow_id}")
    return max(runs, key=lambda r: r.get("startTime", ""))


def wait_closed(workflow_id: str, after: str, timeout_s: int = 180) -> dict:
    """The newest run of workflow_id started after `after` (ISO time) once it has closed."""
    def probe() -> dict | None:
        for r in workflow_runs(workflow_id):
            if r.get("startTime", "") > after and r.get("status") != "WORKFLOW_EXECUTION_STATUS_RUNNING":
                return r
        return None
    return wait_until(f"a new run of {workflow_id} to close", probe, timeout_s)


def iso_now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(time.time() - 1))


def job_revision(job_id: int) -> int:
    return int(psql(f"SELECT outcome_revision FROM jobs WHERE id = {job_id}"))


def results_from_store(bucket: str, key: str) -> dict[str, str]:
    """row_index -> status from an exported results CSV."""
    text = mc(f'mc cat "local/{bucket}/{key}"')
    return {r["row_index"]: r["status"] for r in csv.DictReader(io.StringIO(text))}


def results_from_api(token: str, job_id: int) -> dict[str, str]:
    status, body = http("GET", f"{API}/jobs/{job_id}/results", token=token)
    text = ok(status, body, "download results")
    return {r["row_index"]: r["status"] for r in csv.DictReader(io.StringIO(str(text)))}


def scenario_export_race(_: Scenario) -> dict:
    """F5 with real S3 keys: an export racing a row retry never publishes stale evidence as current."""
    retried = ["A-CUS-0003", "A-CUS-0007"]
    faults = [{"id": f"reject-{k}", "tenant": "org-a", "external_id": k, "action": "reject", "status": 400, "times": 1}
              for k in retried]
    dest_reset(None, faults)
    token = login("org-a")
    tpl_id = create_published_template(token, customer_template("org-a", uuid.uuid4().hex[:8]))
    job = wait_job(token, start_job(token, tpl_id, multipart_upload(token, DATA / "org-a" / "customers.csv"))["id"])
    wid = job["temporal_workflow_id"]
    wait_until("the initial export", lambda: get_job(token, job["id"])["export_status"] == "succeeded", 60)
    checks: list[dict] = [exact("job failed with the two rejected rows", job["status"], "failed")]
    rounds = []
    for key in retried:
        row = row_by_key(token, job["id"], key)
        idx = str(row["row_index"])
        rev_before = job_revision(job["id"])
        t0 = iso_now()
        # MinIO is frozen: the export reads revision N and blocks on its
        # upload; the row retry then commits revision > N and its own export
        # blocks too. Unfreezing lets both finish in a real race.
        compose("pause", "minio")
        try:
            exp_status, _ = http("POST", f"{API}/jobs/{job['id']}/export", token=token)
            # RecordExportStarted has run; ExportJobResults then reads the
            # revision and blocks on its first upload.
            wait_until("the export to start", lambda: psql(
                f"SELECT export_status FROM jobs WHERE id = {job['id']}") == "pending", 30, 0.3)
            time.sleep(2)
            retry_status, _ = http("POST", f"{API}/jobs/{job['id']}/rows/{row['row_index']}/retry", token=token, body={})
            wait_until(f"{key} to succeed", lambda: row_by_key(token, job["id"], key)["status"] == "succeeded", 60, 0.3)
            time.sleep(3)
        finally:
            compose("unpause", "minio")
        export_run = wait_closed(f"{wid}-export", t0, 180)
        retry_run = wait_closed(f"{wid}-retry", t0, 180)
        final = get_job(token, job["id"])
        rev_after = job_revision(job["id"])
        ref = final.get("results_ref") or {}
        stale_exports = [a for a in activity_outcomes(f"{wid}-export", export_run["execution"]["runId"],
                                                      "ExportJobResults") if a.get("failure_type") == "ExportStale"]
        listing = mc(f'mc ls --recursive "local/migration/jobs/{job["id"]}/exports/"')
        published = results_from_store(ref.get("bucket", "migration"), ref["key"]) if ref.get("key") else {}
        stale_key = f"jobs/{job['id']}/exports/{rev_before}/results.csv"
        stale = results_from_store("migration", stale_key) if f"{rev_before}/results.csv" in listing else {}
        stale_failed = (results_from_store("migration", stale_key.replace("results.csv", "results-failed.csv"))
                        if f"{rev_before}/results-failed.csv" in listing else {})
        api_rows = results_from_api(token, job["id"])
        rounds.append({"key": key, "revision_before": rev_before, "revision_after": rev_after,
                       "export_run": export_run["execution"]["runId"], "retry_run": retry_run["execution"]["runId"],
                       "export_status": final["export_status"], "export_error": final.get("export_error"),
                       "results_ref": ref, "stale_export_fenced": bool(stale_exports),
                       "objects": listing.splitlines()})
        checks += [
            exact(f"{key}: export and row retry accepted", [exp_status, retry_status], [202, 200]),
            exact(f"{key}: the racing export was fenced (ExportStale)", bool(stale_exports), True),
            exact(f"{key}: stale files exist under the old revision but say {key} failed", stale.get(idx), "failed"),
            exact(f"{key}: both files under the old revision describe that revision ({key} failed in each)",
                  [stale.get(idx), stale_failed.get(idx)], ["failed", "failed"]),
            exact(f"{key}: published results_ref is the current revision", ref.get("revision"), rev_after),
            exact(f"{key}: published key is revision-scoped",
                  ref.get("key"), f"jobs/{job['id']}/exports/{rev_after}/results.csv"),
            exact(f"{key}: published file says {key} succeeded", published.get(idx), "succeeded"),
            exact(f"{key}: export status reports the published export as succeeded", final["export_status"], "succeeded"),
            exact(f"{key}: API download agrees with the published file", api_rows, published),
            exact(f"{key}: exactly one destination effect", receipts_for("org-a", key), 1),
        ]
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "job": {"id": job["id"], "temporal_workflow_id": wid}, "rounds": rounds}


def chain_template(tenant: str, run_id: str, steps: list[str], entity_prefix: str,
                   retry: dict | None = None) -> dict:
    cols = ("external_id", "email", "name", "country")
    return {
        "name": f"harness {tenant} chain {run_id}",
        "schema_json": {
            "id": f"harness-chain-{run_id}", "version": 1, "name": f"harness {tenant} chain",
            "source": {"type": "csv", "schema": [{"name": c, "type": "string"} for c in cols],
                       "options": {"header": True, "delimiter": ","}},
            "preprocess": [],
            "steps": [{"name": s, "mapping": {"payload": {c: {"$from": c} for c in cols}},
                       "destination": {"type": "http", "method": "POST",
                                       "url": f"{DEST_INTERNAL}/v1/{entity_prefix}_{s}",
                                       "headers": {"X-Tenant": tenant}, "idempotencyHeader": "Idempotency-Key"}}
                      for s in steps],
            "retry": retry or {"maxAttempts": 3, "backoff": "fixed", "initialIntervalMs": 200},
        },
    }


def attempts_for_entity(tenant: str, entity: str, external_id: str) -> list[int]:
    return [a["status"] for a in sorted(dest_attempts(), key=lambda a: a["seq"])
            if a.get("tenant") == tenant and a.get("entity") == entity and a.get("external_id") == external_id]


def scenario_from_start_redelivery(_: Scenario) -> dict:
    """F1 under real Temporal redelivery: a from-start resend whose completion is lost is not sent again."""
    run = uuid.uuid4().hex[:8]
    key = "A-CUS-0004"
    prefix = f"f1{run}"
    dest_reset({"idempotency": False}, [{"id": "reject-link", "tenant": "org-a", "entity": f"{prefix}_link",
                                         "external_id": key, "action": "reject", "status": 400, "times": 1}])
    token = login("org-a")
    tpl_id = create_published_template(token, chain_template("org-a", run, ["create", "link"], prefix))
    job = wait_job(token, start_job(token, tpl_id, multipart_upload(token, DATA / "org-a" / "customers.csv"))["id"])
    row = row_by_key(token, job["id"], key)
    idx = row["row_index"]
    checks = [
        exact("job failed on the rejected link step", job["status"], "failed"),
        exact(f"{key}: create sent once before the retry", attempts_for_entity("org-a", f"{prefix}_create", key), [201]),
    ]
    op_sql = (f"SELECT state, COALESCE(decision_generation, '-') FROM operations "
              f"WHERE job_id = {job['id']} AND row_index = {idx} AND step_index = 0")
    t0 = iso_now()
    stopped = False
    compose("pause", "destination-fixture")
    try:
        status, body = http("POST", f"{API}/jobs/{job['id']}/rows/{idx}/retry", token=token,
                            body={"from_start": True})
        checks.append(exact("from-start retry accepted", status, 200))
        retry_wid = f"{job['temporal_workflow_id']}-retry"
        generation = wait_until("the retry workflow", lambda: [r for r in workflow_runs(retry_wid)
                                                               if r.get("startTime", "") > t0], 30)[0]["execution"]["runId"]
        # The resend of step 0 is in flight (the destination is frozen).
        wait_until("the resend to open its attempt", lambda: psql(op_sql).split("\t")[0] == "sending", 30, 0.2)
        compose("pause", "temporal")
        stopped = True
    finally:
        compose("unpause", "destination-fixture")
    try:
        # The destination commits and answers; the activity records the
        # receipt under this retry's generation, then cannot report
        # completion because Temporal is frozen. Kill the worker there.
        recorded = wait_until("the receipt to be recorded under the retry's generation",
                              lambda: (s := psql(op_sql).split("\t"))[0] == "succeeded" and s[1] == generation and s,
                              30, 0.1)
        compose("kill", "orchestrator")
    finally:
        if stopped:
            compose("unpause", "temporal")
    # A frozen Temporal fails its healthcheck; compose refuses to start a
    # dependant until it is healthy again.
    wait_until("temporal to be healthy", lambda: "healthy" in compose("ps", "temporal", "--format", "{{.Status}}")
               and "unhealthy" not in compose("ps", "temporal", "--format", "{{.Status}}"), 180, 2)
    compose("start", "orchestrator")
    retry_run = wait_closed(retry_wid, t0, 240)
    calls = [a for a in activity_outcomes(retry_wid, retry_run["execution"]["runId"], "CallEndpoint")]
    first_step = calls[0] if calls else {}
    attempts = psql(f"SELECT attempt_no, COALESCE(outcome, '-'), COALESCE(http_status::text, '-') "
                    f"FROM operation_attempts WHERE job_id = {job['id']} AND row_index = {idx} AND step_index = 0 "
                    f"ORDER BY started_at").splitlines()
    final = get_job(token, job["id"])
    checks += [
        exact("receipt recorded under the retry generation before the kill", recorded, ["succeeded", generation]),
        exact("retry workflow completed", retry_run.get("status"), "WORKFLOW_EXECUTION_STATUS_COMPLETED"),
        {"check": "Temporal redelivered the resend (attempt >= 2)", "passed": (first_step.get("attempt") or 0) >= 2,
         "detail": first_step},
        exact("the redelivered attempt replayed the recorded receipt",
              [(first_step.get("result") or {}).get("replayed"), (first_step.get("result") or {}).get("succeeded")],
              [True, True]),
        exact(f"{key}: create sent exactly twice (original + one from-start resend)",
              attempts_for_entity("org-a", f"{prefix}_create", key), [201, 201]),
        exact(f"{key}: link rejected once, then sent once", attempts_for_entity("org-a", f"{prefix}_link", key), [400, 201]),
        exact(f"{key}: row succeeded", row_by_key(token, job["id"], key)["status"], "succeeded"),
        exact("job succeeded after the retry", final["status"], "succeeded"),
        {"check": "ledger shows the replayed redelivery", "passed": any("\treplayed\t" in a for a in attempts),
         "detail": attempts},
    ]
    return {"passed": all(c["passed"] for c in checks), "checks": checks,
            "job": {"id": job["id"], "temporal_workflow_id": job["temporal_workflow_id"], "status": final["status"]},
            "retry": {"workflow_id": retry_wid, "run_id": retry_run["execution"]["runId"], "generation": generation,
                      "call_endpoint": calls}, "operation_attempts": attempts}


def run_rows_from_history(workflow_id: str) -> list[dict]:
    """Per run: status, first checkpoint row and rows ingested (from Ingest results)."""
    out = []
    for r in sorted(workflow_runs(workflow_id), key=lambda r: r.get("startTime", "")):
        rid = r["execution"]["runId"]
        ingests = activity_outcomes(workflow_id, rid, "Ingest")
        out.append({"run_id": rid, "status": r.get("status"), "events": int(r.get("historyLength") or 0),
                    "batches": [len((i.get("result") or {}).get("rows") or []) for i in ingests],
                    "done": [(i.get("result") or {}).get("done", False) for i in ingests]})
    return out


def scenario_long_chain(_: Scenario) -> dict:
    """F4: a 10-step chain continues as new twice and terminates once when input ends exactly at a boundary."""
    steps = [f"s{i:02d}" for i in range(1, 11)]
    checks: list[dict] = []
    token = login("org-a")
    run = uuid.uuid4().hex[:8]
    prefix = f"f4{run}"
    tpl_id = create_published_template(token, chain_template("org-a", run, steps, prefix))

    def run_chain(count: int) -> tuple[dict, list[dict], list[dict], list[dict]]:
        dest_reset()
        path = generated_customers("org-a", count)
        with path.open(newline="", encoding="utf-8") as f:
            source = list(csv.DictReader(f))
        job = wait_job(token, start_job(token, tpl_id, multipart_upload(token, path))["id"], 3600)
        # The job is terminal once FinalizeJob ran; the last run still exports.
        wait_until("the job's last run to close", lambda: latest_run(job["temporal_workflow_id"]).get("status")
                   not in (None, "WORKFLOW_EXECUTION_STATUS_RUNNING"), 300)
        return job, source, job_rows(token, job["id"]), run_rows_from_history(job["temporal_workflow_id"])

    def chain_checks(label: str, job: dict, source: list[dict], rows: list[dict], runs: list[dict]) -> list[dict]:
        receipts = dest_receipts("org-a")
        per = {}
        for r in receipts:
            per.setdefault(r["external_id"], []).append(r["entity"])
        want = sorted(f"{prefix}_{s}" for s in steps)
        bad = [k for k in (r["external_id"] for r in source) if sorted(per.get(k, [])) != want]
        statuses = [r["status"] for r in runs]
        return [
            exact(f"{label}: job succeeded", job["status"], "succeeded"),
            exact(f"{label}: totals", totals_counters(job["totals_json"]), {"processed": len(source), "failed": 0, "unresolved": 0,
                                                          "total": len(source)}),
            exact(f"{label}: one row per record", sorted((r.get("row_json") or {}).get("external_id") for r in rows),
                  sorted(r["external_id"] for r in source)),
            exact(f"{label}: every record has exactly one effect per step", bad, []),
            exact(f"{label}: no extra effects", len(receipts), len(source) * len(steps)),
            {"check": f"{label}: at least two continuations, exactly one completed run",
             "passed": len(runs) >= 3 and statuses.count("WORKFLOW_EXECUTION_STATUS_COMPLETED") == 1
             and statuses[-1] == "WORKFLOW_EXECUTION_STATUS_COMPLETED",
             "detail": statuses},
            {"check": f"{label}: every run stayed under the 10,000-event budget",
             "passed": all(r["events"] < 10_000 for r in runs), "detail": [r["events"] for r in runs]},
        ]

    probe_count = int(os.environ.get("HARNESS_F4_PROBE_ROWS", "260"))
    job, source, rows, runs = run_chain(probe_count)
    checks += chain_checks("probe", job, source, rows, runs)
    # The boundary is where the second continuation happened: rows ingested
    # by the first two runs. Ending the input exactly there makes the third
    # run's first ingest return zero rows with done=true.
    boundary = sum(sum(r["batches"]) for r in runs[:2]) if len(runs) >= 3 else 0
    result: dict[str, Any] = {"probe": {"job": job["id"], "rows": probe_count, "runs": runs}, "boundary": boundary}
    if boundary:
        job_b, source_b, rows_b, runs_b = run_chain(boundary)
        checks += chain_checks("boundary", job_b, source_b, rows_b, runs_b)
        last = runs_b[-1] if runs_b else {}
        checks.append(exact("boundary: the final run's only ingest read zero rows and reached EOF",
                            [last.get("batches"), last.get("done")], [[0], [True]]))
        result["boundary_run"] = {"job": job_b["id"], "rows": boundary, "runs": runs_b}
    else:
        checks.append({"check": "probe produced two continuations to locate the boundary", "passed": False,
                       "detail": runs})
    return {"passed": all(c["passed"] for c in checks), "checks": checks, **result}


SCENARIOS: dict[str, Scenario] = {
    s.name: s
    for s in [
        Scenario("source-authz", "org B cannot start, sample or batch org A's source; path/url refs refused",
                 scenario_source_authz),
        Scenario("ordinary", "40 customers, no faults: one receipt per record", scenario_ordinary),
        Scenario("python-transforms", "python preprocess and $py row subscripting produce expected payloads",
                 scenario_python_transforms),
        Scenario("forced-failure", "destination rejects row 0 and row 7: failed rows have no receipts",
                 scenario_forced_failure),
        Scenario("throttle-recovers", "429 twice for one record, retried to exactly one receipt",
                 scenario_throttle_recovers),
        Scenario("ambiguous-idempotent", "response lost after commit, verified dedup: re-sent once, one effect",
                 scenario_ambiguous_idempotent),
        Scenario("ambiguous-lookup", "response lost after commit, lookup by business key: no re-send, one effect",
                 scenario_ambiguous_lookup),
        Scenario("ambiguous-manual", "unknown outcomes without a policy are unresolved; only confirmed retries re-send",
                 scenario_ambiguous_manual),
        Scenario("destination-auth", "secretRef: missing, other-org, rotated, revoked; values never in history/logs",
                 scenario_destination_auth),
        Scenario("destination-oauth2", "oauth2_client: cached token, expiry mid-job, invalid client, revoked; "
                 "Test connection; no secret or token leaks", scenario_destination_oauth2),
        Scenario("retry-serialized", "retry refused while the job runs; concurrent retries start one workflow",
                 scenario_retry_serialized),
        Scenario("ingest-failure", "source object missing at start: job fails with the cause, nothing sent",
                 scenario_ingest_failure),
        Scenario("terminated-workflow", "workflow terminated mid-row: reconciler marks the job failed",
                 scenario_terminated_workflow),
        Scenario("export-recovery", "results upload fails: outcome stands; export-only retry makes zero writes",
                 scenario_export_recovery),
        Scenario("continue-as-new", "1,250 rows across continue-as-new: one receipt per record, totals carried",
                 scenario_continue_as_new),
        # P0 live-stack scenarios (docs/evidence/P0_LIVE_2026-10-22.md)
        Scenario("batch-stage-verdicts", "A1: empty/errored/cancelled children fail their stage; dependents skipped",
                 scenario_batch_stage_verdicts),
        Scenario("batch-lifecycle-live", "A2: unacknowledged batch start and terminated parent converge",
                 scenario_batch_lifecycle_live),
        Scenario("pause-live", "A3: row-level pause acknowledgement; failed status write converged by the reconciler",
                 scenario_pause_live),
        Scenario("two-schedules-redelivery", "A4: two schedules over one connector execute once each; redelivery adds none",
                 scenario_two_schedules_redelivery),
        Scenario("archive-overwrite", "F3: archive overwritten before unpack and stage file before execution fail closed",
                 scenario_archive_overwrite),
        Scenario("long-chain", "F4: 10-step chain, two continuations, input ending exactly at a boundary",
                 scenario_long_chain),
        Scenario("export-race", "F5: export racing a row retry never publishes stale results as current",
                 scenario_export_race),
        Scenario("from-start-redelivery", "F1: from-start resend whose completion is lost is replayed, not re-sent",
                 scenario_from_start_redelivery),
    ]
}


# --------------------------------------------------------------------------- cli


def cmd_run(names: list[str]) -> int:
    preflight()
    OUT.mkdir(exist_ok=True)
    selected = names or list(SCENARIOS)
    unknown = [n for n in selected if n not in SCENARIOS]
    if unknown:
        raise HarnessError(f"unknown scenario(s): {', '.join(unknown)}")
    failed = []
    for name in selected:
        sc = SCENARIOS[name]
        print(f"==> {name}: {sc.description}")
        started = time.time()
        try:
            result = sc.run(sc)
        except HarnessError as e:
            result = {"passed": False, "error": str(e)}
        result.update({"scenario": name, "duration_s": round(time.time() - started, 1),
                       "api": API, "git_sha": git_sha()})
        (OUT / f"{name}.json").write_text(json.dumps(result, indent=2, default=str))
        for c in result.get("checks", []):
            print(f"    [{'PASS' if c['passed'] else 'FAIL'}] {c['check']}"
                  + ("" if c["passed"] else f": {json.dumps(c['detail'])[:400]}"))
        if "error" in result:
            print(f"    [ERROR] {result['error']}")
        print(f"    => {'PASSED' if result['passed'] else 'FAILED'} ({result['duration_s']}s)")
        if not result["passed"]:
            failed.append(name)
    print(f"\n{len(selected) - len(failed)}/{len(selected)} scenarios passed; evidence in {OUT.relative_to(REPO)}/")
    return 1 if failed else 0


def git_sha() -> str:
    res = subprocess.run(["git", "rev-parse", "HEAD"], cwd=REPO, capture_output=True, text=True, check=False)
    return res.stdout.strip()


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("setup")
    sub.add_parser("list")
    r = sub.add_parser("run")
    r.add_argument("scenarios", nargs="*")
    args = p.parse_args()
    try:
        if args.cmd == "setup":
            setup()
            return 0
        if args.cmd == "list":
            for s in SCENARIOS.values():
                print(f"{s.name:22} {s.description}")
            return 0
        return cmd_run(args.scenarios)
    except HarnessError as e:
        print(f"harness: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
