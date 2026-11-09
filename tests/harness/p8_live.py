#!/usr/bin/env python3
"""P8 live-stack qualification checks (docs/evidence/P8_QUALIFICATION_2026-11-02.md).

Drives the real API of a running compose stack with the harness overlay
(`make harness-up && make seed && make harness-setup`) against the harness
destination fixture, and records what the destination actually received.

Usage:
  python3 tests/harness/p8_live.py list
  python3 tests/harness/p8_live.py run designer throughput ...

Evidence is written to tests/harness/out/p8-<check>.json (git-ignored). Like
the harness, it is test-only and stdlib-only; nothing here may be pointed at
real services.
"""

from __future__ import annotations

import argparse
import csv
import io
import json
import os
import subprocess
import sys
import tarfile
import threading
import time
import uuid
from pathlib import Path
from typing import Any, Callable

sys.path.insert(0, str(Path(__file__).resolve().parent))
import harness as h  # noqa: E402

API = h.API
DEST = h.DEST_INTERNAL
OUT = h.OUT


# --------------------------------------------------------------------------- helpers


def uid() -> str:
    return uuid.uuid4().hex[:8]


def api(method: str, path: str, token: str, body: Any = None, *, expect_ok: bool = True,
        timeout: float = 60) -> Any:
    status, payload = h.http(method, f"{API}{path}", token=token, body=body, timeout=timeout)
    if expect_ok:
        return h.ok(status, payload, f"{method} {path}")
    return status, payload


def upload_bytes(token: str, name: str, data: bytes, content_type: str = "application/octet-stream") -> dict:
    boundary = uuid.uuid4().hex
    body = io.BytesIO()
    body.write(f"--{boundary}\r\n".encode())
    body.write(f'Content-Disposition: form-data; name="file"; filename="{name}"\r\n'.encode())
    body.write(f"Content-Type: {content_type}\r\n\r\n".encode())
    body.write(data)
    body.write(f"\r\n--{boundary}--\r\n".encode())
    status, payload = h.http("POST", f"{API}/files", token=token, raw=body.getvalue(),
                             headers={"content-type": f"multipart/form-data; boundary={boundary}"}, timeout=120)
    return h.ok(status, payload, f"upload {name}")


def csv_bytes(header: list[str], rows: list[list[Any]]) -> bytes:
    buf = io.StringIO()
    w = csv.writer(buf, lineterminator="\n")
    w.writerow(header)
    w.writerows(rows)
    return buf.getvalue().encode()


def tar_gz(files: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mtime = int(time.time())
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def create_template(token: str, name: str, schema: dict, *, publish: bool = True) -> dict:
    created = api("POST", "/rule-templates", token, {"name": name, "schema_json": schema})
    if publish:
        api("POST", f"/rule-templates/{created['id']}/publish", token)
    return created


def simple_schema(key: str, entity: str, tenant: str, cols: list[str], *, fmt: str = "csv",
                  record_tag: str | None = None, independent: bool = False, extra: dict | None = None,
                  max_parallel: int = 32) -> dict:
    source: dict[str, Any] = {"type": fmt, "schema": [{"name": c, "type": "string"} for c in cols]}
    if fmt == "csv":
        source["options"] = {"header": True, "delimiter": ","}
    if fmt == "xml" and record_tag:
        source["options"] = {"recordTag": record_tag}
    schema: dict[str, Any] = {
        "id": key, "version": 1, "name": key,
        "source": source,
        "preprocess": [],
        "mapping": {"payload": {c: {"$from": c} for c in cols}},
        "destination": {"type": "http", "method": "POST", "url": f"{DEST}/v1/{entity}",
                        "headers": {"X-Tenant": tenant}, "idempotencyHeader": "Idempotency-Key"},
        "retry": {"maxAttempts": 3, "backoff": "fixed", "initialIntervalMs": 200},
    }
    if independent:
        schema["execution"] = {"rows": "independent", "maxParallelRows": max_parallel}
    if extra:
        schema.update(extra)
    return schema


def start_job(token: str, template_id: int, source_ref: Any, **extra: Any) -> dict:
    body = {"rule_template_id": template_id, "source_ref": source_ref, **extra}
    return api("POST", "/jobs", token, body)


def wait_job(token: str, job_id: int, timeout_s: int = 600, on_poll: Callable[[dict], None] | None = None,
             interval: float = 1.0) -> dict:
    deadline = time.monotonic() + timeout_s
    job: dict = {}
    while time.monotonic() < deadline:
        job = api("GET", f"/jobs/{job_id}", token)
        if on_poll:
            on_poll(job)
        if job.get("status") in h.TERMINAL:
            return job
        time.sleep(interval)
    raise h.HarnessError(f"job {job_id} not terminal after {timeout_s}s (status={job.get('status')})")


def receipts(tenant: str, entity: str | None = None) -> list[dict]:
    q = f"?tenant={tenant}" + (f"&entity={entity}" if entity else "")
    return h.ok(*h.http("GET", f"{h.DEST_ADMIN}/_admin/receipts{q}", timeout=120), "receipts") or []


def compose(*args: str, check: bool = True, env: dict | None = None) -> str:
    res = subprocess.run(h.COMPOSE.split() + list(args), cwd=h.REPO, capture_output=True, text=True,
                         check=False, env={**os.environ, **(env or {})})
    if check and res.returncode != 0:
        raise h.HarnessError(f"compose {' '.join(args[:3])}: {res.stderr.strip()[-600:]}")
    return res.stdout


def psql(sql: str) -> str:
    return h.psql(sql)


class Checks:
    def __init__(self) -> None:
        self.items: list[dict] = []

    def add(self, name: str, passed: bool, detail: Any = None) -> bool:
        self.items.append({"check": name, "passed": bool(passed), "detail": detail})
        return bool(passed)

    @property
    def passed(self) -> bool:
        return all(c["passed"] for c in self.items)


def result(checks: Checks, **extra: Any) -> dict:
    return {"passed": checks.passed, "checks": checks.items, **extra}


# --------------------------------------------------------------------------- checks

CHECKS: dict[str, tuple[str, Callable[[], dict]]] = {}


def check(name: str, description: str):
    def deco(fn: Callable[[], dict]) -> Callable[[], dict]:
        CHECKS[name] = (description, fn)
        return fn
    return deco


# (b) Designer: builtin steps + an imported Python library step, row chunks on.

PY_MODULE = '''"""P8 hotel helpers: plug-and-play steps."""


def normalize_phone(value, row, default_country="PT"):
    """Digits only, with an international prefix."""
    digits = "".join(c for c in str(value) if c.isdigit())
    prefixes = {"PT": "351", "ES": "34", "GB": "44"}
    if str(value).strip().startswith("+"):
        return "+" + digits
    if digits.startswith("00"):
        return "+" + digits[2:]
    return "+" + prefixes.get(default_country, "") + digits.lstrip("0")


def initials(value, row):
    """First letter of each word, upper case."""
    return "".join(w[0].upper() for w in str(value).split() if w)
'''


def expected_guest(r: dict) -> dict:
    def phone(v: str) -> str:
        v = v.strip()
        digits = "".join(ch for ch in v if ch.isdigit())
        if v.startswith("+"):
            return "+" + digits
        if digits.startswith("00"):
            return "+" + digits[2:]
        return "+351" + digits.lstrip("0")
    y, m, d = r["arrival_date"].split("-")
    full = f"{r['first_name'].strip()} {r['last_name'].strip()}"
    return {
        "external_id": r["external_id"],
        "first_name": r["first_name"].strip().title(),
        "last_name": r["last_name"].strip().upper(),
        "display": " ".join(full.split()).title(),
        "initials": "".join(w[0].upper() for w in full.split() if w),
        "phone": phone(r["phone"]),
        "arrival": f"{d}/{m}/{y}",
        "source": "crs",
    }


def lib_step(module: str, fn: str, **args: Any) -> dict:
    step: dict[str, Any] = {"lib": {"module": module, "version": "1.0.0", "function": fn}}
    if args:
        step["args"] = args
    return step


@check("designer", "builtin + Python library steps arrive transformed with row chunks on (DEF-017); "
                   "phone sampled as text (DEF-007)")
def check_designer() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-designer-{run}"
    module = f"p8_helpers_{run}"
    up = api("POST", "/python-modules", token, {"name": module, "source": PY_MODULE, "version": "1.0.0",
                                                "filename": f"{module}.py", "description": "P8 qualification"})
    c.add("Python module imported (POST /python-modules)", isinstance(up, dict), up)
    cols = ["external_id", "first_name", "last_name", "phone", "arrival_date"]
    schema = simple_schema(f"p8-guests-{run}", "guests", tenant, cols)
    schema["mapping"] = {"payload": {
        "external_id": {"$from": "external_id"},
        "first_name": {"$from": "first_name", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.title"}]},
        "last_name": {"$from": "last_name", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.uppercase"}]},
        "display": {"$from": ["first_name", "last_name"], "$steps": [
            {"fn": "builtin.join", "args": {"separator": " "}},
            {"fn": "builtin.trim"},
            {"fn": "python", "code": "result = ' '.join(value.split()).title()"}]},
        "initials": {"$from": ["first_name", "last_name"], "$steps": [
            {"fn": "builtin.join", "args": {"separator": " "}}, lib_step(module, "initials")]},
        "phone": {"$from": "phone", "$steps": [{"fn": "builtin.trim"},
                                               lib_step(module, "normalize_phone", default_country="PT")]},
        "arrival": {"$from": "arrival_date", "$steps": [
            {"fn": "builtin.date_format", "args": {"input": "%Y-%m-%d", "output": "%d/%m/%Y"}}]},
        "source": {"$literal": "crs"},
    }}
    tpl = create_template(token, f"P8 guests (pipelines) {run}", schema)
    rows = []
    for i in range(60):
        phone = ["+351 912 345 %03d" % i, "0912345%03d" % i, "00351912%03d" % i][i % 3]
        rows.append([f"G-{run}-{i:03d}", f"  ana maria{i} ", f"silva{i} ", phone, f"2026-11-{(i % 28) + 1:02d}"])
    up_file = upload_bytes(token, f"guests-{run}.csv", csv_bytes(cols, rows), "text/csv")
    h.dest_reset()
    job = start_job(token, tpl["id"], up_file["source_ref"])
    job = wait_job(token, job["id"], 600)
    c.add("job succeeded", job["status"] == "succeeded", {"status": job["status"], "totals": job.get("totals_json")})
    execution = (job.get("totals_json") or {}).get("execution")
    rec = receipts(tenant, "guests")
    by_id = {r["external_id"]: r for r in rec}
    src = [dict(zip(cols, r)) for r in rows]
    wrong = []
    for r in src:
        got = by_id.get(r["external_id"])
        want = expected_guest(r)
        payload = (got or {}).get("payload") or {}
        if not got or any(payload.get(k) != v for k, v in want.items()):
            wrong.append({"external_id": r["external_id"], "want": want, "got": payload})
    c.add("every record arrived exactly once", len(rec) == len(rows) and len(by_id) == len(rows),
          {"receipts": len(rec), "unique": len(by_id), "rows": len(rows)})
    c.add("every value arrived TRANSFORMED (trim/title/upper/join/python/library/date_format)", not wrong, wrong[:3])
    sample_payload = (by_id.get(src[1]["external_id"]) or {}).get("payload")

    # DEF-007: sampling types a phone column (leading + / 0) as text.
    cols2 = ["guest", "phone", "code", "adults"]
    data2 = csv_bytes(cols2, [["a", "+351912345678", "007", "2"], ["b", "+351934567890", "012", "1"],
                              ["c", "0912345678", "100", "3"]])
    up2 = upload_bytes(token, f"crs_guests-{run}.csv", data2, "text/csv")
    sample = api("POST", "/files/sample", token, {"source_id": up2["source_id"], "key": up2["source_ref"]["key"],
                                                  "format": "csv", "rows": 20})
    types = {col["name"]: col.get("type") or col.get("inferred_type") for col in sample.get("columns", [])}
    c.add("sampling types phone as string (DEF-007)", types.get("phone") == "string", types)
    c.add("sampling types zero-padded code as string", types.get("code") == "string", types)
    c.add("sampling keeps a small count integer", types.get("adults") == "integer", types)
    return result(c, job={"id": job["id"], "status": job["status"], "execution": execution},
                  template_id=tpl["id"], module=module, example_payload=sample_payload, sample_types=types)


# (c) Throughput: one 20,000-row independent-rows job on 1, 2 and 4 orchestrator replicas.


def scale_orchestrator(n: int) -> list[str]:
    compose("up", "-d", "--no-deps", "--scale", f"orchestrator={n}", "orchestrator")
    names: list[str] = []
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        out = compose("ps", "orchestrator", "--format", "{{.Name}} {{.State}}")
        names = [ln.split()[0] for ln in out.splitlines() if ln.strip().endswith("running")]
        if len(names) == n:
            break
        time.sleep(2)
    time.sleep(15)  # let new replicas register their pollers with Temporal
    return names


def throughput_run(token: str, template_id: int, source_ref: Any, rows: int, tenant: str) -> dict:
    samples: list[tuple[float, int]] = []

    def poll(job: dict) -> None:
        t = job.get("totals_json") or {}
        samples.append((time.time(), int(t.get("processed") or 0) + int(t.get("failed") or 0)))

    t0 = time.time()
    job = start_job(token, template_id, source_ref)
    job = wait_job(token, job["id"], 3600, on_poll=poll, interval=2.0)
    wall = time.time() - t0
    rec = receipts(tenant, "tp")
    ids = [r["external_id"] for r in rec]
    created = sorted(r["created_at"] for r in rec)
    first_seen = next((t for t, n in samples if n > 0), t0)
    dest_span = None
    if created:
        import re
        from datetime import datetime

        def f(s: str) -> float:
            # The fixture writes nanoseconds; Python 3.10 parses at most microseconds.
            s = re.sub(r"(\.\d{6})\d+", r"\1", s.replace("Z", "+00:00"))
            return datetime.fromisoformat(s).timestamp()
        dest_span = f(created[-1]) - f(created[0])
    execution = (job.get("totals_json") or {}).get("execution") or {}
    return {
        "job_id": job["id"], "status": job["status"], "totals": {k: v for k, v in (job.get("totals_json") or {}).items()
                                                                 if k != "execution"},
        "wall_s": round(wall, 1),
        "rows_per_s_wall": round(rows / wall, 1) if wall else None,
        "rows_per_s_destination": round(len(rec) / dest_span, 1) if dest_span else None,
        "rows_per_s_after_first_row": round(rows / (samples[-1][0] - first_seen), 1) if samples and samples[-1][0] > first_seen else None,
        "receipts": len(rec), "unique_external_ids": len(set(ids)),
        "workers": execution.get("workers"), "worker_names": execution.get("workerNames"),
        "chunks": execution.get("chunks"), "mode": execution.get("mode"),
        "max_parallel_rows": execution.get("maxParallelRows"),
    }


@check("throughput", "20,000-row independent-rows job on 1, 2 and 4 orchestrator replicas (DEF-009/DEF-012)")
def check_throughput() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    rows = int(os.environ.get("P8_TP_ROWS", "20000"))
    replicas = [int(x) for x in os.environ.get("P8_TP_REPLICAS", "1,2,4").split(",")]
    rps = float(os.environ.get("P8_TP_QUOTA_RPS", "5000"))
    cols = ["external_id", "email", "name", "country"]
    data = csv_bytes(cols, [[f"TP-{run}-{i:06d}", f"u{i}@example.test", f"User {i}", "PT"] for i in range(rows)])
    up = upload_bytes(token, f"throughput-{run}-{rows}.csv", data, "text/csv")
    numbers: dict[str, Any] = {"rows": rows, "quota_rps": rps}
    runs = {}
    try:
        for n in replicas:
            tenant = f"p8-tp-{run}-{n}"
            schema = simple_schema(f"p8-tp-{run}-{n}", "tp", tenant, cols, independent=True, max_parallel=64)
            schema["destination"]["quota"] = {"key": f"p8-tp-{run}-{n}", "requestsPerSecond": rps}
            tpl = create_template(token, f"P8 throughput {run} x{n}", schema)
            names = scale_orchestrator(n)
            h.dest_reset()
            r = throughput_run(token, tpl["id"], up["source_ref"], rows, tenant)
            r["replicas_running"] = names
            runs[str(n)] = r
            print(f"    {n} replica(s): {json.dumps(r, default=str)[:400]}", flush=True)
            c.add(f"{n} replica(s): job succeeded", r["status"] == "succeeded", r["totals"])
            c.add(f"{n} replica(s): every row exactly once at the destination",
                  r["receipts"] == rows and r["unique_external_ids"] == rows,
                  {"receipts": r["receipts"], "unique": r["unique_external_ids"]})
    finally:
        scale_orchestrator(1)
    numbers["runs"] = {n: {k: v for k, v in r.items() if k.startswith("rows_per_s") or k in ("wall_s", "workers")}
                       for n, r in runs.items()}
    return result(c, numbers=numbers, runs=runs, source=up["source_ref"])


# (h) BL-005: data keys; encrypt on the way out, decrypt in a later step, tokenize across rotation.


def all_rows(token: str, job_id: int) -> list[dict]:
    return h.job_rows(token, job_id)


def crypto_template(run: str, tenant: str, key: str, vault: str) -> dict:
    cols = ["external_id", "name", "ssn", "mrn"]
    schema = simple_schema(f"p8-crypto-{run}", "patients", tenant, cols)
    schema.pop("mapping")
    schema.pop("destination")
    hdrs = {"X-Tenant": tenant}
    schema["steps"] = [
        {"name": "register",
         "mapping": {"payload": {
             "external_id": {"$from": "external_id"},
             "name": {"$from": "name"},
             "ssn": {"$crypto": {"op": "encrypt", "keyRef": key, "alg": "aes-gcm", "$from": "ssn"}},
             "mrn_token": {"$from": "mrn", "$steps": [{"fn": "builtin.trim"},
                                                      {"$crypto": {"op": "tokenize", "keyRef": vault, "format": "token"}}]},
         }},
         "destination": {"type": "http", "method": "POST", "url": f"{DEST}/v1/patients", "headers": hdrs,
                         "idempotencyHeader": "Idempotency-Key"}},
        {"name": "readBack",
         "destination": {"type": "http", "method": "GET", "url": f"{DEST}/v1/patients/{{id}}", "headers": hdrs,
                         "pathParams": {"id": {"$fromResponse": "register", "path": "$.id"}}}},
        {"name": "link",
         "mapping": {"payload": {
             "external_id": {"$from": "external_id"},
             "ssn_plain": {"$crypto": {"op": "decrypt", "keyRef": key, "$fromResponse": "readBack",
                                       "path": "$.payload.ssn"}},
             "mrn_plain": {"$crypto": {"op": "detokenize", "keyRef": vault, "$fromResponse": "readBack",
                                       "path": "$.payload.mrn_token"}},
         }},
         "destination": {"type": "http", "method": "POST", "url": f"{DEST}/v1/patient_links", "headers": hdrs,
                         "idempotencyHeader": "Idempotency-Key"}},
    ]
    return schema


@check("crypto", "BL-005: ciphertext at the destination, no plaintext in job views, decrypt later, tokens stable across rotation")
def check_crypto() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-crypto-{run}"
    key, vault = f"p8-pii-{run}", f"p8-vault-{run}"
    k1 = api("POST", "/crypto-keys", token, {"name": key, "label": "P8 PII field key"})
    api("POST", "/crypto-keys", token, {"name": vault, "label": "P8 MRN vault"})
    c.add("data keys created; no key material returned",
          not any(x in json.dumps(k1).lower() for x in ("dek", "material", "secret\":")), k1)
    tpl = create_template(token, f"P8 patients crypto {run}", crypto_template(run, tenant, key, vault))
    cols = ["external_id", "name", "ssn", "mrn"]
    src = [[f"P-{run}-{i:02d}", f"Patient {i}", f"123-45-{6700 + i}", f" MRN{i:05d} "] for i in range(10)]
    up = upload_bytes(token, f"patients-{run}.csv", csv_bytes(cols, src), "text/csv")
    h.dest_reset()
    job = wait_job(token, start_job(token, tpl["id"], up["source_ref"])["id"], 600)
    c.add("job 1 succeeded", job["status"] == "succeeded", {"status": job["status"], "totals": job.get("totals_json")})
    pats = {r["external_id"]: r["payload"] for r in receipts(tenant, "patients")}
    links = {r["external_id"]: r["payload"] for r in receipts(tenant, "patient_links")}
    plain_ssn = {r[0]: r[2] for r in src}
    plain_mrn = {r[0]: r[3].strip() for r in src}
    c.add("destination holds ciphertext (mpenc1:...) for ssn, never the plaintext",
          len(pats) == 10 and all(str(p.get("ssn", "")).startswith("mpenc1:") and plain_ssn[k] not in json.dumps(p)
                                  for k, p in pats.items()),
          {k: p.get("ssn") for k, p in list(pats.items())[:2]})
    c.add("destination holds a token (tok1_...) for mrn",
          all(str(p.get("mrn_token", "")).startswith("tok1_") for p in pats.values()),
          {k: p.get("mrn_token") for k, p in list(pats.items())[:2]})
    c.add("a later step decrypted ssn and detokenized mrn from the response",
          len(links) == 10 and all(links[k].get("ssn_plain") == plain_ssn[k] and links[k].get("mrn_plain") == plain_mrn[k]
                                   for k in links),
          {k: v for k, v in list(links.items())[:2]})
    # Job views: rows, step trail (request/response), attempts; no plaintext ssn anywhere.
    rows = all_rows(token, job["id"])
    views = json.dumps(rows)
    steps_dump = []
    for r in rows[:10]:
        st, body = api("GET", f"/jobs/{job['id']}/rows/{r['row_index']}/steps", token, expect_ok=False)
        steps_dump.append(body)
        st2, att = api("GET", f"/jobs/{job['id']}/rows/{r['row_index']}/attempts", token, expect_ok=False)
        steps_dump.append(att)
    views_steps = json.dumps(steps_dump)
    leaks_rows_payload = [s for s in plain_ssn.values() if s in json.dumps([r.get("payload_json") for r in rows])]
    leaks_steps = [s for s in plain_ssn.values() if s in views_steps]
    c.add("no plaintext ssn in job row payload views", not leaks_rows_payload, leaks_rows_payload[:3])
    c.add("no plaintext ssn in step request/response or attempt views", not leaks_steps, leaks_steps[:3])
    c.add("request views show the placeholder", f"<encrypted with {key}>" in views_steps or f"<encrypted with {key}>" in views,
          views_steps[:600])
    source_in_rows = [s for s in plain_ssn.values() if s in views]
    # Token stability across rotation.
    rot = api("POST", f"/crypto-keys/{vault}/rotate", token, {})
    api("POST", f"/crypto-keys/{key}/rotate", token, {})
    tenant2 = tenant  # same destination tenant; a new job re-sends with new external ids
    src2 = [[f"P2-{run}-{i:02d}", f"Patient {i}", f"123-45-{6700 + i}", f" MRN{i:05d} "] for i in range(10)]
    up2 = upload_bytes(token, f"patients2-{run}.csv", csv_bytes(cols, src2), "text/csv")
    job2 = wait_job(token, start_job(token, tpl["id"], up2["source_ref"])["id"], 600)
    pats2 = {r["external_id"]: r["payload"] for r in receipts(tenant2, "patients")}
    links2 = {r["external_id"]: r["payload"] for r in receipts(tenant2, "patient_links")}
    same_tokens = all(pats2.get(f"P2-{run}-{i:02d}", {}).get("mrn_token") == pats.get(f"P-{run}-{i:02d}", {}).get("mrn_token")
                      for i in range(10))
    c.add("job 2 (after rotation) succeeded", job2["status"] == "succeeded", job2.get("totals_json"))
    c.add("tokens are stable across key rotation", same_tokens,
          {"before": pats.get(f"P-{run}-00", {}).get("mrn_token"), "after": pats2.get(f"P2-{run}-00", {}).get("mrn_token")})
    v1 = str(pats[f"P-{run}-00"].get("ssn", "")).split(":")[1] if pats else None
    v2 = str(pats2.get(f"P2-{run}-00", {}).get("ssn", "")).split(":")[1] if pats2 else None
    c.add("ciphertext after rotation uses the new key version", v1 == "1" and v2 == "2", {"before": v1, "after": v2})
    c.add("decrypt after rotation still returns the plaintext",
          all(links2.get(f"P2-{run}-{i:02d}", {}).get("ssn_plain") == f"123-45-{6700 + i}" for i in range(10)),
          {k: v for k, v in list(links2.items())[:1]})
    return result(c, job_ids=[job["id"], job2["id"]], template_id=tpl["id"], keys=[key, vault],
                  rotate=rot, note_source_in_rows=bool(source_in_rows),
                  example={"patient": pats.get(f"P-{run}-00"), "link": links.get(f"P-{run}-00")})


# (i) BL-007: admission queue with ADMISSION_MAX_RUNNING=1 (run with the admission override).


def simulate_admission(queue: list[dict], bypasses: int, every: int) -> list[int]:
    """docs/scheduling.md rule (priority.PickNext): head = oldest of the highest band; after
    `every` consecutive starts that bypass waiting lower-band work, the oldest lower-band job."""
    items = list(queue)
    order = []
    while items:
        key = lambda j: (j["band"], j["queued_at"], j["id"])  # noqa: E731
        head = min(items, key=key)
        lower = [j for j in items if j["band"] > head["band"]]
        if not lower:
            pick, bypasses = head, 0
        elif every > 0 and bypasses >= every:
            pick, bypasses = min(lower, key=lambda j: (j["queued_at"], j["id"])), 0
        else:
            pick, bypasses = head, bypasses + 1
        order.append(pick["id"])
        items.remove(pick)
    return order


@check("admission", "BL-007: ADMISSION_MAX_RUNNING=1, P0/P1/P2 queued; start order follows the fair-share rule")
def check_admission() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-adm-{run}"
    cols = ["external_id", "email", "name", "country"]
    tpl = create_template(token, f"P8 admission {run}", simple_schema(f"p8-adm-{run}", "adm", tenant, cols))
    big = upload_bytes(token, f"adm-blocker-{run}.csv",
                       csv_bytes(cols, [[f"B-{run}-{i}", "b@x.test", "B", "PT"] for i in range(1500)]), "text/csv")
    h.dest_reset()
    blocker = start_job(token, tpl["id"], big["source_ref"], priority="P1")
    # Wait until the blocker holds the only slot.
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        j = api("GET", f"/jobs/{blocker['id']}", token)
        if j.get("status") == "running" and (j.get("totals_json") or {}).get("processed", 0) > 0:
            break
        time.sleep(1)
    plan = ["P2", "P2", "P1", "P0", "P0", "P1", "P0", "P0", "P0", "P2"]
    jobs = []
    for i, band in enumerate(plan):
        up = upload_bytes(token, f"adm-{run}-{i}-{band}.csv",
                          csv_bytes(cols, [[f"Q-{run}-{i}-{k}", "q@x.test", "Q", "PT"] for k in range(5)]), "text/csv")
        jobs.append(start_job(token, tpl["id"], up["source_ref"], priority=band))
        time.sleep(1.2)
    time.sleep(6)
    running = api("GET", "/jobs/running", token)
    queue = (running.get("queue") or {}).get("items") or []
    mine = [q for q in queue if q.get("id") in {j["id"] for j in jobs}]
    c.add("every queued job is listed under Waiting to start with a position",
          len(mine) == len(jobs) and all(q.get("queue_position") for q in mine),
          [{k: q.get(k) for k in ("id", "priority", "band", "queue_position", "queue_state")} for q in queue][:12])
    ids = [j["id"] for j in jobs]
    rows = psql("SELECT id, priority, extract(epoch from queued_at), extract(epoch from admitted_at) "
                f"FROM jobs WHERE id IN ({','.join(map(str, ids))}) ORDER BY id")
    queued = []
    for ln in rows.splitlines():
        jid, band, q = (ln.split("\t") + ["", "", ""])[:3]
        queued.append({"id": int(jid), "band": int(band), "queued_at": float(q or 0)})
    state = psql("SELECT row_to_json(a) FROM admission_state a")
    listed_order = [q["id"] for q in sorted(mine, key=lambda q: q.get("queue_position") or 0)]
    # Let the queue drain.
    for j in jobs + [blocker]:
        wait_job(token, j["id"], 900, interval=2)
    rows = psql("SELECT id, extract(epoch from admitted_at) FROM jobs "
                f"WHERE id IN ({','.join(map(str, ids))}) ORDER BY admitted_at, id")
    actual = [int(ln.split("\t")[0]) for ln in rows.splitlines()]
    every = int(os.environ.get("ADMISSION_FAIR_SHARE_EVERY", "4"))
    expected = simulate_admission(queued, 0, every)
    c.add("start order matches the documented fair-share rule", actual == expected,
          {"actual": actual, "expected": expected, "bands": {q["id"]: f"P{q['band']}" for q in queued}})
    strict = [q["id"] for q in sorted(queued, key=lambda j: (j["band"], j["queued_at"], j["id"]))]
    c.add("Jobs page queue positions follow the start rule's head order (band, then age)",
          listed_order == strict or listed_order == expected, {"listed": listed_order, "strict": strict})
    return result(c, blocker=blocker["id"], jobs=ids, admission_state=state,
                  numbers={"actual_order": actual, "expected_order": expected,
                           "bands": [f"P{q['band']}" for q in queued]})


# (g) R10: parents and children with $lookup; children first block, released after the parent lands.


def parent_schema(run: str, tenant: str, on_dup: str = "fail") -> dict:
    cols = ["external_id", "customer_number", "name"]
    s = simple_schema(f"p8-cust-{run}-{on_dup}", "customers", tenant, cols, independent=True)
    s["identity"] = {"entity": f"customer-{run}", "key": {"$from": "customer_number"}, "idPath": "$.id",
                     "onDuplicate": on_dup}
    return s


def child_schema(run: str, tenant: str) -> dict:
    cols = ["external_id", "subscription_number", "customer_number", "plan"]
    s = simple_schema(f"p8-subs-{run}", "subscriptions", tenant, cols, independent=True)
    s["identity"] = {"entity": f"subscription-{run}", "key": {"$from": "subscription_number"}, "idPath": "$.id"}
    s["mapping"] = {"payload": {
        "external_id": {"$from": "external_id"},
        "plan": {"$from": "plan"},
        "customer_id": {"$lookup": {"entity": f"customer-{run}", "key": {"$from": "customer_number"}}},
    }}
    s["reconciliation"] = {"idPath": "$.id"}
    return s


def wait_rec(token: str, job_id: int, timeout_s: int = 300) -> dict:
    deadline = time.monotonic() + timeout_s
    run: dict = {}
    while time.monotonic() < deadline:
        runs = api("GET", f"/jobs/{job_id}/reconciliations", token)
        items = runs.get("items", runs) if isinstance(runs, dict) else runs
        if items:
            run = items[0]
            if run.get("status") in ("completed", "failed", "stale"):
                return run
        time.sleep(2)
    raise h.HarnessError(f"reconciliation of job {job_id} not finished: {run}")


@check("relationships", "R10: children before parents block, are released when the parent lands; "
                        "reconciliation flags a moved parent link")
def check_relationships() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-rel-{run}"
    h.dest_reset()
    ptpl = create_template(token, f"P8 customers {run}", parent_schema(run, tenant))
    ctpl_body = child_schema(run, tenant)
    st, ctpl = api("POST", "/rule-templates", token, {"name": f"P8 subscriptions {run}", "schema_json": ctpl_body},
                   expect_ok=False)
    if st >= 300:
        # reconciliation block may need a different shape; retry without it and record why.
        ctpl_body.pop("reconciliation", None)
        ctpl = api("POST", "/rule-templates", token, {"name": f"P8 subscriptions {run}", "schema_json": ctpl_body})
        c.add("child template accepted with a reconciliation block", False, {"status": st, "body": ctpl})
    api("POST", f"/rule-templates/{ctpl['id']}/publish", token)
    customers = [[f"C-{run}-{i}", f"CN{i}", f"Customer {i}"] for i in range(5)]
    subs = [[f"S-{run}-{i}", f"SN{i}", f"CN{i % 5}", "gold"] for i in range(12)]
    up_c = upload_bytes(token, f"customers-{run}.csv", csv_bytes(["external_id", "customer_number", "name"], customers))
    up_s = upload_bytes(token, f"subscriptions-{run}.csv",
                        csv_bytes(["external_id", "subscription_number", "customer_number", "plan"], subs))
    # Children first: every row blocked, nothing sent.
    cj = wait_job(token, start_job(token, ctpl["id"], up_s["source_ref"])["id"], 300)
    crow = h.job_rows(token, cj["id"])
    blocked = [r for r in crow if r["status"] == "blocked"]
    c.add("children before parents: every child row blocked", len(blocked) == len(subs),
          {"statuses": sorted({r["status"] for r in crow}), "example_error": (blocked or crow or [{}])[0].get("last_error")})
    c.add("nothing sent for blocked children", len(receipts(tenant, "subscriptions")) == 0)
    c.add("blocked job is not reported as succeeded", cj["status"] != "succeeded", {"status": cj["status"],
                                                                                 "totals": cj.get("totals_json")})
    groups = api("GET", "/exceptions/groups", token)
    gitems = groups.get("items", groups) if isinstance(groups, dict) else groups
    parent_group = next((g for g in gitems if "parent" in json.dumps(g).lower() and
                         (g.get("count") or g.get("records") or 0)), None)
    c.add("Exceptions groups blocked rows under a parent cause", parent_group is not None,
          [{k: g.get(k) for k in ("key", "label", "title", "count", "kind", "retryable")} for g in gitems][:8])
    # Parents land.
    pj = wait_job(token, start_job(token, ptpl["id"], up_c["source_ref"])["id"], 300)
    c.add("parent job succeeded", pj["status"] == "succeeded", pj.get("totals_json"))
    parents = {r["external_id"]: r for r in receipts(tenant, "customers")}
    # Release: bulk retry of the parent group (Exceptions), else retry-all.
    if parent_group:
        bulk = api("POST", "/exceptions/bulk", token, {"group": parent_group.get("key") or parent_group.get("id"),
                                                       "action": "retry"})
    else:
        bulk = api("POST", f"/jobs/{cj['id']}/retry-failed", token, {})
    deadline = time.monotonic() + 300
    while time.monotonic() < deadline:
        crow = h.job_rows(token, cj["id"])
        if all(r["status"] == "succeeded" for r in crow):
            break
        time.sleep(3)
    cj = api("GET", f"/jobs/{cj['id']}", token)
    srec = {r["external_id"]: r for r in receipts(tenant, "subscriptions")}
    cust_id = {f"CN{i}": parents[f"C-{run}-{i}"]["id"] for i in range(5)} if len(parents) == 5 else {}
    wrong = [s[0] for s in subs if (srec.get(s[0]) or {}).get("payload", {}).get("customer_id") != cust_id.get(s[2])]
    c.add("blocked children released after the parent landed (all succeeded)",
          all(r["status"] == "succeeded" for r in crow), {"statuses": sorted({r['status'] for r in crow}), "bulk": bulk})
    c.add("each child sent once with its parent's destination id", len(srec) == len(subs) and not wrong,
          {"receipts": len(srec), "wrong": wrong[:5]})
    # Move a parent link: re-send CN0 under latest_wins with a new destination record, then reconcile children.
    ptpl2 = create_template(token, f"P8 customers latest {run}", parent_schema(run, tenant, "latest_wins"))
    up_c2 = upload_bytes(token, f"customers-moved-{run}.csv",
                         csv_bytes(["external_id", "customer_number", "name"], [[f"C-{run}-0b", "CN0", "Customer 0 moved"]]))
    pj2 = wait_job(token, start_job(token, ptpl2["id"], up_c2["source_ref"])["id"], 300)
    c.add("re-pointing parent job succeeded", pj2["status"] == "succeeded", pj2.get("totals_json"))
    st, started = api("POST", f"/jobs/{cj['id']}/reconciliations", token, {"verify": False}, expect_ok=False)
    rec = wait_rec(token, cj["id"]) if st < 300 else {"status": "not started", "error": started}
    detail = api("GET", f"/jobs/{cj['id']}/reconciliations/{rec.get('revision')}/rows?verdict=mismatched&limit=500",
                 token) if rec.get("revision") else {}
    rows = detail.get("items") or []
    moved = [r for r in rows if r.get("basis") == "relationship" and r.get("verdict") == "mismatched"]
    expected_moved = sum(1 for s in subs if s[2] == "CN0")
    c.add("reconciliation flags the children of the moved parent (mismatched, basis relationship)",
          len(moved) == expected_moved,
          {"run": {k: rec.get(k) for k in ("status", "verdict", "counts_json", "error")}, "moved": len(moved),
           "expected": expected_moved, "example": moved[:1] or rows[:2]})
    return result(c, child_job=cj["id"], parent_jobs=[pj["id"], pj2["id"]], templates=[ptpl["id"], ctpl["id"]])


# (f) P4: cross-package prerequisites in one campaign.


def sha256_hex(b: bytes) -> str:
    import hashlib
    return hashlib.sha256(b).hexdigest()


def package_v2(package_key: str, files: list[dict]) -> bytes:
    """files: [{id, path, data, template_key, version, requires, provides}]"""
    manifest = {"version": 2, "packageKey": package_key, "files": []}
    content: dict[str, bytes] = {}
    for f in files:
        entry = {"id": f["id"], "path": f["path"], "sha256": sha256_hex(f["data"]),
                 "template": {"key": f["template_key"], "version": f.get("version", 1)}}
        if f.get("requires"):
            entry["requires"] = f["requires"]
        if f.get("provides"):
            entry["provides"] = f["provides"]
        manifest["files"].append(entry)
        content[f["path"]] = f["data"]
    return tar_gz({"manifest.json": json.dumps(manifest, indent=2).encode(), **content})


def wait_batch(token: str, batch_id: int, timeout_s: int = 300, until: Callable[[dict], bool] | None = None) -> dict:
    deadline = time.monotonic() + timeout_s
    b: dict = {}
    while time.monotonic() < deadline:
        b = api("GET", f"/batches/{batch_id}", token)
        if until and until(b):
            return b
        if b.get("status") in h.BATCH_TERMINAL:
            return b
        time.sleep(2)
    return b


def prereq_text(b: dict) -> str:
    """Claims (prerequisites) plus each stage's waiting/blocked reason."""
    reasons = [s.get("error_message") for s in b.get("stages") or [] if s.get("error_message")]
    return json.dumps({"claims": b.get("prerequisites") or [], "reasons": reasons}, default=str)


def submit_package(token: str, name: str, data: bytes, campaign_id: int, stages: list[dict] | None = None) -> dict:
    up = upload_bytes(token, name, data, "application/gzip")
    body: dict[str, Any] = {"source_ref": up["source_ref"], "campaign_id": campaign_id}
    if stages is not None:
        body["stages"] = stages
    return api("POST", "/batches", token, body)


def terminate_batch(b: dict) -> None:
    wf = b.get("temporal_workflow_id")
    if wf:
        try:
            h.temporal_cli("workflow", "terminate", "--workflow-id", wf, "--reason", "p8 qualification cleanup")
        except Exception:  # noqa: BLE001
            pass


@check("packages", "P4: a package requires a provider from an earlier package in the campaign; ambiguous and "
                   "missing providers refused; invalidation by a failed reconciliation")
def check_packages() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-p4-{run}"
    camp = api("POST", "/campaigns", token, {"name": f"P8 P4 campaign {run}"})
    cid = camp["id"]
    cols = ["external_id", "email", "name", "country"]

    def tpl(key: str, entity: str, verify: bool = False) -> dict:
        s = simple_schema(key, entity, tenant, cols)
        if verify:
            s["reconciliation"] = {"idPath": "$.id", "verify": {
                "method": "GET", "url": f"{DEST}/v1/{entity}/{{id}}", "headers": {"X-Tenant": tenant},
                "pathParams": {"id": {"$fromResponse": "main", "path": "$.id"}}, "foundPath": "$.id"}}
        created = api("POST", "/rule-templates", token, {"name": f"P8 {key}", "schema_json": s, "template_key": key})
        api("POST", f"/rule-templates/{created['id']}/publish", token)
        return created

    cust = tpl(f"p8p4cust{run}", "customers", verify=True)
    subs = tpl(f"p8p4subs{run}", "subscriptions")

    def data(prefix: str, n: int = 4) -> bytes:
        return csv_bytes(cols, [[f"{prefix}-{run}-{i}", f"{prefix}{i}@x.test", f"{prefix} {i}", "PT"] for i in range(n)])

    key = f"customers-{run}"
    h.dest_reset()
    # A: provider.
    a = submit_package(token, f"wave1-{run}.tar.gz", package_v2(f"p8-a-{run}", [
        {"id": "customers", "path": "customers.csv", "data": data("A"), "template_key": cust["template_key"],
         "provides": [{"key": key, "version": "1"}]}]), cid)
    a = wait_batch(token, a["id"])
    c.add("package A (provider) succeeded", a.get("status") == "succeeded",
          {"status": a.get("status"), "error": a.get("error_message")})
    # B: requires A's key, submitted the API way (no stage overrides).
    b = submit_package(token, f"wave2-{run}.tar.gz", package_v2(f"p8-b-{run}", [
        {"id": "subscriptions", "path": "subscriptions.csv", "data": data("B"), "template_key": subs["template_key"],
         "requires": [{"key": key, "version": "1"}]}]), cid)
    b = wait_batch(token, b["id"])
    a_job = (a.get("stages") or [{}])[0].get("job_id")
    c.add("package B ran on the evidence of package A (same campaign)",
          b.get("status") == "succeeded" and str(a_job) in prereq_text(b),
          {"status": b.get("status"), "prerequisites": b.get("prerequisites"), "provider_job": a_job})
    # B': the same package through the Upload dialog's request (stages chosen per file).
    b2 = submit_package(token, f"wave2-ui-{run}.tar.gz", package_v2(f"p8-b2-{run}", [
        {"id": "subscriptions", "path": "subscriptions.csv", "data": data("B2"), "template_key": subs["template_key"],
         "requires": [{"key": key, "version": "1"}]}]), cid,
        stages=[{"path": "subscriptions.csv", "template_id": subs["id"]}])
    b2 = wait_batch(token, b2["id"])
    c.add("Upload-dialog submission keeps the v2 manifest and its prerequisite",
          b2.get("manifest_version") == 2 and key in json.dumps(b2.get("stages") or []) and str(a_job) in prereq_text(b2),
          {"manifest_version": b2.get("manifest_version"), "stage_requires": [s.get("requires") for s in b2.get("stages") or []],
           "prerequisites": b2.get("prerequisites")})
    # Missing provider: waits with the reason; nothing dispatched.
    m = submit_package(token, f"missing-{run}.tar.gz", package_v2(f"p8-m-{run}", [
        {"id": "subscriptions", "path": "subscriptions.csv", "data": data("M"), "template_key": subs["template_key"],
         "requires": [{"key": f"nobody-{run}", "version": "1"}]}]), cid)
    m = wait_batch(token, m["id"], 45, until=lambda x: "nothing has completed" in prereq_text(x).lower())
    c.add("missing provider: stage not dispatched, reason 'missing'",
          "nothing has completed" in prereq_text(m).lower() and not any(s.get("job_id") for s in m.get("stages") or []),
          {"status": m.get("status"), "prerequisites": m.get("prerequisites")})
    # Ambiguous: a second provider key for the same requirement.
    d = submit_package(token, f"wave1-dup-{run}.tar.gz", package_v2(f"p8-d-{run}", [
        {"id": "customers", "path": "customers.csv", "data": data("D"), "template_key": cust["template_key"],
         "provides": [{"key": key, "version": "1"}]}]), cid)
    d = wait_batch(token, d["id"])
    e = submit_package(token, f"wave3-{run}.tar.gz", package_v2(f"p8-e-{run}", [
        {"id": "subscriptions", "path": "subscriptions.csv", "data": data("E"), "template_key": subs["template_key"],
         "requires": [{"key": key, "version": "1"}]}]), cid)
    e = wait_batch(token, e["id"], 45, until=lambda x: "more than one qualified completion" in prereq_text(x).lower())
    c.add("ambiguous providers: stage refused with every candidate named",
          "more than one qualified completion" in prereq_text(e).lower() and not any(s.get("job_id") for s in e.get("stages") or []),
          {"status": e.get("status"), "prerequisites": e.get("prerequisites")})
    # Invalidation: provider F's reconciliation finds discrepancies.
    ikey = f"inv-{run}"
    f = submit_package(token, f"inv-{run}.tar.gz", package_v2(f"p8-f-{run}", [
        {"id": "customers", "path": "customers.csv", "data": data("F"), "template_key": cust["template_key"],
         "provides": [{"key": ikey, "version": "1"}]}]), cid)
    f = wait_batch(token, f["id"])
    f_job = (f.get("stages") or [{}])[0].get("job_id")
    h.dest_reset()  # the destination loses F's records
    api("POST", f"/jobs/{f_job}/reconciliations", token, {"verify": True})
    rec = wait_rec(token, f_job)
    c.add("reconciliation of the provider found discrepancies", rec.get("verdict") == "discrepancies",
          {k: rec.get(k) for k in ("status", "verdict", "counts_json", "error")})
    g = submit_package(token, f"inv-dep-{run}.tar.gz", package_v2(f"p8-g-{run}", [
        {"id": "subscriptions", "path": "subscriptions.csv", "data": data("G"), "template_key": subs["template_key"],
         "requires": [{"key": ikey, "version": "1"}]}]), cid)
    g = wait_batch(token, g["id"], 45, until=lambda x: "found discrepancies" in prereq_text(x).lower())
    c.add("invalidated evidence blocks a new dependent",
          "found discrepancies" in prereq_text(g).lower() and not any(s.get("job_id") for s in g.get("stages") or []),
          {"status": g.get("status"), "prerequisites": g.get("prerequisites")})
    # Invalidating evidence a dependent already claimed marks that dependent affected.
    a_job_id = (a.get("stages") or [{}])[0].get("job_id")
    api("POST", f"/jobs/{a_job_id}/reconciliations", token, {"verify": True})
    rec_a = wait_rec(token, a_job_id)
    b_after = api("GET", f"/batches/{b['id']}", token)
    claim_states = [cl.get("status") or cl.get("state") for cl in b_after.get("prerequisites") or []]
    c.add("a dependent that already claimed withdrawn evidence is marked affected",
          rec_a.get("verdict") == "discrepancies" and "affected" in json.dumps(b_after.get("prerequisites") or []),
          {"provider_reconciliation": rec_a.get("verdict"), "claims": claim_states,
           "claim": (b_after.get("prerequisites") or [None])[0]})
    graph = api("GET", f"/dependencies?campaign_id={cid}", token)
    c.add("dependency graph lists the campaign's keys", key in json.dumps(graph) and ikey in json.dumps(graph),
          {"nodes": len(graph.get("nodes") or []), "sample": (graph.get("nodes") or [])[:3]})
    for x in (m, e, g):
        terminate_batch(x)
    return result(c, campaign=cid, batches={"A": a["id"], "B": b["id"], "B_ui": b2["id"], "missing": m["id"],
                                            "D": d["id"], "ambiguous": e["id"], "F": f["id"], "invalidated": g["id"]})


# (a) Jobs: live progress, Running now + destination capacity, exceptions grouped by cause with bulk retry.


@check("jobs-live", "Jobs: live x of y / % / rate / ETA, Running now with parallel jobs and destination capacity")
def check_jobs_live() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-live-{run}"
    cols = ["external_id", "email", "name", "country"]
    qkey = f"p8-live-{run}"
    jobs, tpls = [], []
    h.dest_reset()
    for n in range(3):
        s = simple_schema(f"p8-live-{run}-{n}", "live", tenant, cols, independent=True, max_parallel=8)
        s["destination"]["quota"] = {"key": qkey, "requestsPerSecond": 30}
        tpls.append(create_template(token, f"P8 live {run} #{n}", s))
    rows = 1500
    for n, t in enumerate(tpls):
        up = upload_bytes(token, f"live-{run}-{n}.csv",
                          csv_bytes(cols, [[f"L{n}-{run}-{i}", "l@x.test", "L", "PT"] for i in range(rows)]), "text/csv")
        jobs.append(start_job(token, t["id"], up["source_ref"]))
    t0 = time.time()
    first_total_at = first_rate_at = first_eta_at = None
    eta_predictions: list[tuple[float, float]] = []
    running_snap = capacity_snap = None
    progress_snap = None
    while time.time() - t0 < 600:
        p = api("GET", f"/jobs/{jobs[0]['id']}/progress", token)
        el = time.time() - t0
        tot = p.get("expected") or p.get("total") or (p.get("counts") or {}).get("expected")
        if tot and first_total_at is None:
            first_total_at = el
        if p.get("rate_rps"):
            first_rate_at = first_rate_at or el
        eta = p.get("eta_seconds")
        if eta:
            first_eta_at = first_eta_at or el
            eta_predictions.append((el, float(eta)))
        if running_snap is None and el > 20:
            running_snap = api("GET", "/jobs/running", token)
            capacity_snap = api("GET", "/destinations/capacity", token)
            progress_snap = p
        st = api("GET", f"/jobs/{jobs[0]['id']}", token)
        if st.get("status") in h.TERMINAL:
            break
        time.sleep(2)
    finish = time.time() - t0
    for j in jobs:
        wait_job(token, j["id"], 900, interval=3)
    c.add("total known within 10 s (x of y)", first_total_at is not None and first_total_at <= 10,
          {"first_total_at_s": first_total_at, "progress": progress_snap})
    c.add("rate and ETA within 30 s", first_rate_at is not None and first_eta_at is not None and max(first_rate_at, first_eta_at) <= 30,
          {"rate_at_s": first_rate_at, "eta_at_s": first_eta_at})
    early = [(t, e) for t, e in eta_predictions if 30 <= t <= 60]
    errs = [abs((t + e) - finish) / finish for t, e in early]
    c.add("ETA (30-60 s in) within 20% of the actual finish", bool(errs) and max(errs) <= 0.2,
          {"finish_s": round(finish, 1), "predictions": early[:5], "max_error": round(max(errs), 3) if errs else None})
    listed = {r.get("id") for r in (running_snap or {}).get("items", [])}
    c.add("Running now lists the parallel jobs", {j["id"] for j in jobs} <= listed,
          {"listed": sorted(x for x in listed if x), "jobs": [j["id"] for j in jobs]})
    caps = (capacity_snap or {}).get("items", [])
    mine = next((d for d in caps if qkey in json.dumps(d)), None)
    c.add("destination capacity shows the shared limit and each job's share",
          mine is not None and len(mine.get("jobs") or mine.get("shares") or []) >= 2, mine or caps[:2])
    rec = receipts(tenant, "live")
    c.add("every row of the three jobs arrived exactly once", len(rec) == 3 * rows and len({r["external_id"] for r in rec}) == 3 * rows,
          {"receipts": len(rec)})
    return result(c, jobs=[j["id"] for j in jobs], running=running_snap, capacity=capacity_snap,
                  numbers={"finish_s": round(finish, 1), "first_total_at_s": first_total_at, "first_rate_at_s": first_rate_at,
                           "first_eta_at_s": first_eta_at, "eta_samples": eta_predictions[:12]})


@check("exceptions", "Exceptions grouped by cause; bulk retry of one cause sends each record once")
def check_exceptions() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-exc-{run}"
    cols = ["external_id", "email", "name", "country"]
    tpl = create_template(token, f"P8 exceptions {run}", simple_schema(f"p8-exc-{run}", "exc", tenant, cols,
                                                                        extra={"retry": {"maxAttempts": 1}}))
    rows = [[f"X-{run}-{i:02d}", "x@x.test", "X", "PT"] for i in range(30)]
    reject = [r[0] for r in rows[:6]]       # 422: stays failed
    conflict = [r[0] for r in rows[6:14]]   # 409: bulk-retried after the cause is fixed
    down = [r[0] for r in rows[14:17]]      # 503: unresolved (may have been applied), refused by bulk retry
    faults = [{"id": f"rej-{i}", "external_id": x, "action": "reject", "status": 422} for i, x in enumerate(reject)]
    faults += [{"id": f"cfl-{i}", "external_id": x, "action": "reject", "status": 409} for i, x in enumerate(conflict)]
    faults += [{"id": f"err-{i}", "external_id": x, "action": "server_error", "status": 503} for i, x in enumerate(down)]
    h.dest_reset(faults=faults)
    up = upload_bytes(token, f"exc-{run}.csv", csv_bytes(cols, rows), "text/csv")
    job = wait_job(token, start_job(token, tpl["id"], up["source_ref"])["id"], 300)
    statuses: dict[str, int] = {}
    for r in h.job_rows(token, job["id"]):
        statuses[r["status"]] = statuses.get(r["status"], 0) + 1
    c.add("job finished with failed and unresolved rows", job["status"] == "failed", {"status": job["status"], "rows": statuses})
    groups = api("GET", "/exceptions/groups", token)
    gitems = groups.get("items", groups) if isinstance(groups, dict) else groups
    mine = [g for g in gitems if any(code in json.dumps(g) for code in ("422", "409", "503"))]
    c.add("failures are grouped by cause (422, 409, 503 each its own group)", len(mine) >= 3,
          [{k: g.get(k) for k in ("key", "label", "title", "kind", "count", "retryable")} for g in mine][:8])
    g409 = next((g for g in mine if "409" in json.dumps(g)), None)
    g503 = next((g for g in mine if "503" in json.dumps(g)), None)
    h.ok(*h.http("PUT", f"{h.DEST_ADMIN}/_admin/faults", body=[f for f in faults if f["id"].startswith("rej")]), "faults")
    refused = api("POST", "/exceptions/bulk", token, {"group": g503.get("key"), "action": "retry"}) if g503 else None
    c.add("bulk retry refuses unresolved (503) rows with the reason, sends nothing",
          bool(refused) and refused.get("queued") == 0 and refused.get("skipped_total") == refused.get("requested") >= len(down),
          {k: (v[:1] if isinstance(v, list) else v) for k, v in (refused or {}).items()})
    bulk = api("POST", "/exceptions/bulk", token, {"group": g409.get("key"), "action": "retry"}) if g409 else None
    deadline = time.monotonic() + 180
    rr: dict[str, str] = {}
    while time.monotonic() < deadline:
        rr = {r["row_json"]["external_id"]: r["status"] for r in h.job_rows(token, job["id"])}
        if all(rr[x] == "succeeded" for x in conflict):
            break
        time.sleep(3)
    c.add("bulk retry of the 409 cause succeeded every record of that cause", all(rr[x] == "succeeded" for x in conflict),
          {"bulk": {k: v for k, v in (bulk or {}).items() if k != "skipped"}, "statuses": {x: rr[x] for x in conflict}})
    c.add("422 records untouched by that bulk retry", all(rr[x] == "failed" for x in reject), {x: rr[x] for x in reject})
    c.add("503 records still unresolved", all(rr[x] == "unresolved" for x in down), {x: rr[x] for x in down})
    rec = receipts(tenant, "exc")
    by: dict[str, int] = {}
    for r in rec:
        by[r["external_id"]] = by.get(r["external_id"], 0) + 1
    c.add("every succeeded record has exactly one receipt; failed ones none",
          all(by.get(x) == 1 for x, st in rr.items() if st == "succeeded") and not any(by.get(x) for x in reject + down),
          {"receipts": len(rec), "dupes": [k for k, v in by.items() if v > 1]})
    return result(c, job=job["id"], groups=mine, numbers={"rows": statuses})


# (e) Activity trail, versions, make active, Run again; executive numbers.


@check("versions", "Activity with before/after; template versions, make active, Run again; executive numbers")
def check_versions() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-ver-{run}"
    # A column only this template has, so the file matches it and nothing else.
    cols = ["external_id", "email", "name", "country", f"crm_ref_{run}"]
    camp = api("POST", "/campaigns", token, {"name": f"P8 versions {run}"})
    s1 = simple_schema(f"p8-ver-{run}", "ver", tenant, cols)
    v1 = api("POST", "/rule-templates", token, {"name": f"P8 CRM customers {run}", "schema_json": s1,
                                               "template_key": f"p8ver{run}"})
    api("POST", f"/rule-templates/{v1['id']}/publish", token)
    data = csv_bytes(cols, [[f"V-{run}-{i}", f"v{i}@x.test", f"name {i}", "pt", f"R{i}"] for i in range(8)])
    up = upload_bytes(token, f"crm-customers-{run}.csv", data, "text/csv")
    h.dest_reset()
    j1 = wait_job(token, start_job(token, v1["id"], up["source_ref"], campaign_id=camp["id"])["id"], 300)
    c.add("job on v1 succeeded", j1["status"] == "succeeded", j1.get("totals_json"))
    s2 = json.loads(json.dumps(s1))
    s2["mapping"]["payload"]["name"] = {"$from": "name", "$steps": [{"fn": "builtin.uppercase"}]}
    v2 = api("POST", f"/rule-templates/{v1['id']}/versions", token, {"name": f"P8 CRM customers {run}", "schema_json": s2})
    api("POST", f"/rule-templates/{v2['id']}/publish", token)
    versions = api("GET", f"/rule-templates/{v2['id']}/versions", token)
    vitems = versions.get("items", versions) if isinstance(versions, dict) else versions
    v2row = next((v for v in vitems if v.get("version") == 2), {})
    c.add("Versions lists v1 and v2 with v2 active and a readable change summary",
          len(vitems) >= 2 and v2row.get("active") and ("name" in json.dumps(v2row.get("changes") or v2row.get("summary"))),
          {"v2": {k: v2row.get(k) for k in ("version", "published", "active", "summary", "changes", "jobs_count")}})
    act = api("GET", f"/rule-templates/{v2['id']}/activity", token)
    aitems = act.get("items", act) if isinstance(act, dict) else act
    with_changes = [a for a in aitems if a.get("changes")]
    c.add("template Activity shows who and the before/after of the change",
          bool(with_changes) and any(a.get("actor_email") or a.get("actor_name") or a.get("actor") for a in aitems),
          [{k: a.get(k) for k in ("action", "summary", "changes", "actor_email", "actor_name", "at", "created_at")} for a in aitems][:5])
    # Make v1 active again; new uploads use it.
    api("POST", f"/rule-templates/{v1['id']}/activate", token, {"reason": "P8: roll back to v1"})
    listed = api("GET", "/rule-templates?published=true", token)
    lid = next((t["id"] for t in listed.get("items", []) if t.get("template_key") == v1["template_key"]), None)
    c.add("the published list (Upload's template choices) returns the active v1", lid == v1["id"], {"listed": lid, "v1": v1["id"], "v2": v2["id"]})
    up2 = upload_bytes(token, f"crm-customers-next-{run}.csv",
                       csv_bytes(cols, [[f"W-{run}-{i}", f"w{i}@x.test", f"w {i}", "pt", f"S{i}"] for i in range(3)]), "text/csv")
    match = api("POST", "/templates/match", token, {"source_ref": up2["source_ref"]})
    c.add("Upload auto-match picks the ACTIVE version (v1) after Make v1 active", match.get("best_template_id") == v1["id"],
          {"best_template_id": match.get("best_template_id"), "v1": v1["id"], "v2": v2["id"],
           "candidates": [{k: x.get(k) for k in ("template_id", "version", "score")} for x in (match.get("candidates") or [])][:4]})
    # Run again with v2 on the same file.
    rr = api("POST", f"/jobs/{j1['id']}/rerun", token, {"rule_template_id": v2["id"], "execution_mode": "standard"})
    rid = (rr.get("job") or rr).get("id")
    j2 = wait_job(token, rid, 300)
    c.add("Run again on v2 reused the file without re-upload and succeeded",
          j2["status"] == "succeeded" and j2.get("rule_template_id") == v2["id"]
          and json.dumps(j2.get("source_ref"), sort_keys=True) == json.dumps(j1.get("source_ref"), sort_keys=True),
          {"rerun_response": {k: rr.get(k) for k in rr if k != "job"}, "job": {k: j2.get(k) for k in ("id", "status", "rule_template_id")}})
    ja = api("GET", f"/jobs/{j1['id']}/activity", token)
    jitems = ja.get("items", ja) if isinstance(ja, dict) else ja
    c.add("original job's Activity records the Run again", any("rerun" in json.dumps(a).lower() or "run again" in json.dumps(a).lower()
                                                              for a in jitems),
          [{k: a.get(k) for k in ("action", "summary")} for a in jitems][:6])
    # Executive numbers before and after reconciliation, scoped to the campaign.
    ex1 = api("GET", f"/reports/executive?campaign_id={camp['id']}", token)
    obj = next((o for o in ex1.get("objects", {}).get("items", ex1.get("objects", [])) if "CRM customers" in json.dumps(o)), None) \
        if isinstance(ex1.get("objects"), (list, dict)) else None
    rows1 = ex1.get("rows") or {}
    c.add("executive overview names what was migrated (template, file, destination, planned, status)",
          obj is not None, {"object": obj, "rows": rows1})
    c.add("not reconciled yet: reconciled = 0 while migrated > 0",
          (rows1.get("reconciled") or 0) == 0 and (rows1.get("processed") or rows1.get("migrated") or 0) > 0, rows1)
    api("POST", f"/jobs/{j1['id']}/reconciliations", token, {"verify": False})
    rec = wait_rec(token, j1["id"])
    ex2 = api("GET", f"/reports/executive?campaign_id={camp['id']}", token)
    rows2 = ex2.get("rows") or {}
    c.add("after a clean reconciliation of job 1, reconciled counts its 8 records",
          rec.get("verdict") == "clean" and rows2.get("reconciled") == 8, {"rec": rec.get("verdict"), "rows": rows2})
    tp = ex2.get("throughput") or {}
    c.add("committed rows per hour/day include the short jobs (DEF-005)",
          sum((x.get("rows") or x.get("committed") or 0) for x in (tp.get("hourly") or tp.get("hourly_committed_rows") or [])) >= 8
          or sum((x.get("rows") or x.get("committed") or 0) for x in (tp.get("daily_committed_rows") or [])) >= 8,
          {k: (v if not isinstance(v, list) else v[-3:]) for k, v in tp.items()})
    return result(c, campaign=camp["id"], v1=v1["id"], v2=v2["id"], jobs=[j1["id"], j2["id"]], executive=ex2)


# (k) Notifications and reconciliation evidence download.


class Receiver:
    def __init__(self, port: int) -> None:
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        self.hits: list[dict] = []
        outer = self

        class H(BaseHTTPRequestHandler):
            def do_POST(self) -> None:  # noqa: N802
                body = self.rfile.read(int(self.headers.get("content-length") or 0))
                outer.hits.append({"path": self.path, "headers": dict(self.headers), "body": body.decode(errors="replace")})
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"ok")

            def log_message(self, *a: Any) -> None:
                pass

        self.srv = ThreadingHTTPServer(("0.0.0.0", port), H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.srv.shutdown()


@check("notifications", "Signed webhook on a failed job (test send + real event); reconciliation evidence download")
def check_notifications() -> dict:
    import hashlib
    c = Checks()
    token = h.login("org-a")
    run = uid()
    port = int(os.environ.get("P8_RECEIVER_PORT", "18555"))
    recv = Receiver(port)
    try:
        ch = api("POST", "/notification-channels", token, {
            "name": f"P8 webhook {run}", "kind": "webhook", "url": f"http://host.docker.internal:{port}/hook/{run}",
            "signing_secret": "p8-signing-secret-0123456789abcdef", "events": ["job.failed"]})
        cid = ch.get("id") or (ch.get("channel") or {}).get("id")
        test = api("POST", f"/notification-channels/{cid}/test", token, {}, expect_ok=False)
        time.sleep(3)
        c.add("Send test reaches the receiver", any(f"/hook/{run}" in x["path"] for x in recv.hits),
              {"test": test, "hits": len(recv.hits)})
        tenant = f"p8-ntf-{run}"
        cols = ["external_id", "email", "name", "country"]
        tpl = create_template(token, f"P8 notify {run}", simple_schema(f"p8-ntf-{run}", "ntf", tenant, cols,
                                                                        extra={"retry": {"maxAttempts": 1}}))
        h.dest_reset(faults=[{"id": "all", "tenant": tenant, "action": "reject", "status": 422}])
        up = upload_bytes(token, f"ntf-{run}.csv", csv_bytes(cols, [[f"N-{run}-{i}", "n@x.test", "N", "PT"] for i in range(3)]))
        job = wait_job(token, start_job(token, tpl["id"], up["source_ref"])["id"], 300)
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline and not any(f"\"{job['id']}\"" in x["body"] or f"/jobs/{job['id']}" in x["body"]
                                                      for x in recv.hits):
            time.sleep(2)
        hit = next((x for x in recv.hits if f"/jobs/{job['id']}" in x["body"] or f"\"{job['id']}\"" in x["body"]), None)
        c.add("job.failed delivered to the webhook", hit is not None, {"job": job["id"], "hits": [x["body"][:300] for x in recv.hits][-3:]})
        sig = {k.lower(): v for k, v in (hit or {}).get("headers", {}).items() if "sign" in k.lower() or "event" in k.lower()}
        c.add("delivery is signed", bool(sig), sig)
        deliveries = api("GET", "/notification-deliveries", token)
        ditems = deliveries.get("items", deliveries) if isinstance(deliveries, dict) else deliveries
        c.add("delivery recorded as delivered", any(d.get("status") in ("delivered", "succeeded", "sent") for d in ditems),
              [{k: d.get(k) for k in ("id", "status", "event_type", "attempts", "last_error")} for d in ditems][:4])
    finally:
        recv.close()
    # Evidence download: a clean job reconciled, sealed evidence verifies against its digest.
    tenant = f"p8-evd-{run}"
    cols = ["external_id", "email", "name", "country"]
    tpl = create_template(token, f"P8 evidence {run}", simple_schema(f"p8-evd-{run}", "evd", tenant, cols))
    h.dest_reset()
    up = upload_bytes(token, f"evd-{run}.csv", csv_bytes(cols, [[f"E-{run}-{i}", "e@x.test", "E", "PT"] for i in range(5)]))
    job = wait_job(token, start_job(token, tpl["id"], up["source_ref"])["id"], 300)
    api("POST", f"/jobs/{job['id']}/reconciliations", token, {"verify": False})
    rec = wait_rec(token, job["id"])
    def download(fmt: str) -> tuple[int, bytes, dict]:
        req = h.urllib.request.Request(f"{API}/jobs/{job['id']}/evidence?format={fmt}",
                                       headers={"authorization": f"Bearer {token}"})
        try:
            with h.urllib.request.urlopen(req, timeout=60) as resp:
                return resp.status, resp.read(), dict(resp.headers)
        except h.urllib.error.HTTPError as e:
            return e.code, e.read(), dict(e.headers)

    st, blob, hdrs = download("csv")
    digest = hashlib.sha256(blob).hexdigest()
    c.add("evidence CSV downloads (200) for a reconciled job", st == 200 and len(blob) > 0,
          {"status": st, "headers": {k: v for k, v in hdrs.items() if k.lower().startswith(("content", "x-evidence"))},
           "bytes": len(blob)})
    sealed = api("GET", f"/jobs/{job['id']}/reconciliations/{rec['revision']}", token)
    c.add("the first download seals the rows section; it matches the downloaded CSV",
          digest == sealed.get("evidence_sha256") and sealed.get("evidence_sealed_at"),
          {"downloaded": digest, "sealed": sealed.get("evidence_sha256"), "sealed_at": sealed.get("evidence_sealed_at")})
    st2, blob2, _ = download("csv")
    c.add("a second download reproduces the sealed bytes", st2 == 200 and hashlib.sha256(blob2).hexdigest() == digest,
          {"status": st2})
    st3, bundle, _ = download("json")
    c.add("the JSON bundle downloads and carries the sealed checksum", st3 == 200 and digest in bundle.decode(errors="replace"),
          {"status": st3, "bytes": len(bundle)})
    return result(c, evidence_job=job["id"], reconciliation={"revision": rec.get("revision"), "verdict": rec.get("verdict"),
                                                              "evidence_sha256": sealed.get("evidence_sha256")})


# (j) BL-009: service account + API key; the MCP server over stdio and HTTP.


@check("mcp", "BL-009: service account key; MCP server (stdio + HTTP) drives dry-run, a test job and progress; "
              "live job refused on a version no person approved")
def check_mcp() -> dict:
    c = Checks()
    token = h.login("org-a")
    run = uid()
    tenant = f"p8-mcp-{run}"
    cols = ["external_id", "email", "name", "country"]
    person_tpl = create_template(token, f"P8 MCP person-approved {run}", simple_schema(f"p8-mcp-{run}", "mcp", tenant, cols))
    sa = api("POST", "/service-accounts", token, {"name": f"p8-agent-{run}", "role": "editor",
                                                  "description": "P8 qualification agent"})
    key = api("POST", f"/service-accounts/{sa['id']}/keys", token, {
        "name": "p8", "expires_in_days": 1,
        "scopes": ["templates:write", "python:read", "dry_run", "files:write", "preflight:write", "jobs:write",
                   "exceptions:read", "batches:read", "schedules:trigger", "mapping_suggestions"]})
    mpk = key["key"]
    c.add("API key issued once, prefixed mpk_", mpk.startswith("mpk_"), {k: v for k, v in key.items() if k != "key"})
    # The key creates and publishes its own template: no person approved that version.
    agent_tpl = api("POST", "/rule-templates", mpk, {"name": f"P8 MCP agent-made {run}",
                                                     "schema_json": simple_schema(f"p8-mcpa-{run}", "mcp", tenant, cols)})
    st, pub = api("POST", f"/rule-templates/{agent_tpl['id']}/publish", mpk, expect_ok=False)
    c.add("the key can create and publish a template (scope templates:write)", st < 300, {"status": st, "body": pub})
    st, refused = api("POST", "/service-accounts", mpk, {"name": "nope", "role": "admin"}, expect_ok=False)
    c.add("a key can never manage service accounts", st in (401, 403), {"status": st})
    env = {**os.environ, "MIGRATION_API_URL": API, "MIGRATION_API_KEY": mpk,
           "P8_TEMPLATE_ID": str(person_tpl["id"]), "P8_AGENT_TEMPLATE_ID": str(agent_tpl["id"])}
    mcp_dir = h.REPO / "apps" / "mcp-server"
    res = subprocess.run(["node", "scripts/live-check.mjs"], cwd=mcp_dir, env=env, capture_output=True, text=True,
                         timeout=600, check=False)
    try:
        report = json.loads(res.stdout)
    except json.JSONDecodeError:
        report = {"stdout": res.stdout[-2000:], "stderr": res.stderr[-2000:], "runs": []}
    for r in report.get("runs", []):
        for chk in r.get("checks", []):
            c.add(chk["check"], chk["passed"], chk.get("detail") if not chk["passed"] else None)
    if not report.get("runs"):
        c.add("MCP live check ran", False, report)
    jobs = [r.get("job_id") for r in report.get("runs", []) if r.get("job_id")]
    acts = api("GET", f"/activity?q={run}&page_size=50", token)
    aitems = acts.get("items", []) if isinstance(acts, dict) else acts
    c.add("Activity shows the service account as the actor of the agent's work",
          any(f"p8-agent-{run}" in json.dumps(a) for a in aitems),
          [{k: a.get(k) for k in ("action", "summary", "actor_name", "actor_email")} for a in aitems][:5])
    return result(c, service_account=sa.get("id"), key_prefix=key.get("prefix"), templates=[person_tpl["id"], agent_tpl["id"]],
                  mcp_jobs=jobs, report={k: v for k, v in report.items() if k != "runs"})


# Demo data for screenshots (not a check): readable names, every job state,
# a plan, users per role. Run after the checks above, which add the rest.

DEMO_USERS = [("designer@example.com", "editor"), ("operator@example.com", "operator"),
              ("viewer@example.com", "viewer")]


@check("demo", "demo data for README screenshots: role users, CRS campaign, pipeline template, plan, "
               "a running, a paused and a cancelled job (not a check; always passes)")
def demo_data() -> dict:
    c = Checks()
    token = h.login("org-a")
    for email, role in DEMO_USERS:
        h.admin_cli("create-user", "--org", "1", "--email", email, "--role", role, "--password", "demo1234")
    existing = api("GET", "/campaigns", token)
    camp = next((x for x in (existing.get("items", existing) if isinstance(existing, dict) else existing)
                 if x.get("name") == "CRS cutover wave 1"), None) \
        or api("POST", "/campaigns", token, {"name": "CRS cutover wave 1"})
    tenant = "crs-demo"
    module = f"hotel_helpers_{uid()}"
    api("POST", "/python-modules", token, {"name": module, "source": PY_MODULE, "version": "1.0.0",
                                           "filename": "hotel_helpers.py", "description": "Phone and initials helpers"})
    cols = ["external_id", "first_name", "last_name", "phone", "arrival_date"]
    s = simple_schema(f"crs_guests_{uid()}", "guests", tenant, cols, independent=True, max_parallel=8)
    s["mapping"] = {"payload": {
        "external_id": {"$from": "external_id"},
        "first_name": {"$from": "first_name", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.title"}]},
        "last_name": {"$from": "last_name", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.uppercase"}]},
        "phone": {"$from": "phone", "$steps": [{"fn": "builtin.trim"}, lib_step(module, "normalize_phone", default_country="PT")]},
        "arrival": {"$from": "arrival_date", "$steps": [
            {"fn": "builtin.date_format", "args": {"input": "%Y-%m-%d", "output": "%d/%m/%Y"}}]},
        "initials": {"$from": ["first_name", "last_name"], "$steps": [
            {"fn": "builtin.join", "args": {"separator": " "}}, {"fn": "python", "code": "result = ''.join(w[0] for w in value.split()).upper()"}]},
    }}
    guests = create_template(token, "CRS guests", s)
    plain = simple_schema(f"crs_reservations_{uid()}", "reservations", tenant, ["external_id", "email", "name", "country"],
                          independent=True, max_parallel=4)
    plain["destination"]["quota"] = {"key": "crs-demo-slow", "requestsPerSecond": 1}
    slow = create_template(token, "CRS reservations", plain)
    rows = [[f"G-{i:05d}", f" guest{i} ", f"family{i} ", "0912345%03d" % (i % 1000), f"2026-12-{(i % 28) + 1:02d}"]
            for i in range(200)]
    up = upload_bytes(token, "crs_guests_wave1.csv", csv_bytes(cols, rows), "text/csv")
    done = wait_job(token, start_job(token, guests["id"], up["source_ref"], campaign_id=camp["id"])["id"], 600)
    res = ["external_id,email,name,country\n"] + [f"R-{i:06d},r{i}@crs.test,Reservation {i},PT\n" for i in range(100000)]
    big = upload_bytes(token, "crs_reservations_full.csv", "".join(res).encode(), "text/csv")
    running = start_job(token, slow["id"], big["source_ref"], campaign_id=camp["id"])
    paused = start_job(token, slow["id"], big["source_ref"], campaign_id=camp["id"])
    time.sleep(15)
    api("POST", f"/jobs/{paused['id']}/pause", token, expect_ok=False)
    cancelled = start_job(token, slow["id"], big["source_ref"], campaign_id=camp["id"])
    time.sleep(5)
    api("POST", f"/jobs/{cancelled['id']}/cancel", token, expect_ok=False)
    created_plan = api("POST", "/plans", token, {
        "name": "CRS cutover", "description": "Guests first, then reservations", "campaign_id": camp["id"],
        "steps": [{"step_key": "guests", "label": "Guests", "default_template_key": guests["template_key"],
                   "file_pattern": "guests*.csv"},
                  {"step_key": "reservations", "label": "Reservations", "depends_on": ["guests"],
                   "default_template_key": slow["template_key"], "file_pattern": "reservations*.csv"}]})
    plan = created_plan.get("plan", created_plan)
    st, pub = api("POST", f"/plans/{plan['id']}/publish", token, expect_ok=False)
    up2 = upload_bytes(token, "guests_wave1.csv", csv_bytes(cols, rows[:20]), "text/csv")
    st2, prun = api("POST", f"/plans/{plan['id']}/runs", token, {"source_ref": up2["source_ref"], "step_key": "guests"},
                    expect_ok=False)
    c.add("demo data created", True)
    return result(c, campaign=camp["id"], templates={"guests": guests["id"], "reservations": slow["id"]},
                  module=module, jobs={"succeeded": done["id"], "running": running["id"], "paused": paused["id"],
                                       "cancelled": cancelled["id"]},
                  plan={"id": plan["id"], "publish": st, "run": [st2, prun]}, users=[u for u, _ in DEMO_USERS])


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list")
    r = sub.add_parser("run")
    r.add_argument("checks", nargs="*")
    args = p.parse_args()
    if args.cmd == "list":
        for n, (d, _) in CHECKS.items():
            print(f"{n:22} {d}")
        return 0
    h.preflight()
    OUT.mkdir(exist_ok=True)
    failed = []
    for name in args.checks or list(CHECKS):
        desc, fn = CHECKS[name]
        print(f"==> {name}: {desc}", flush=True)
        started = time.time()
        try:
            res = fn()
        except Exception as e:  # noqa: BLE001 - evidence must record any failure
            res = {"passed": False, "error": f"{type(e).__name__}: {e}"}
        res.update({"check": name, "duration_s": round(time.time() - started, 1), "git_sha": h.git_sha()})
        (OUT / f"p8-{name}.json").write_text(json.dumps(res, indent=2, default=str))
        for c in res.get("checks", []):
            print(f"    [{'PASS' if c['passed'] else 'FAIL'}] {c['check']}"
                  + ("" if c["passed"] else f": {json.dumps(c['detail'], default=str)[:600]}"), flush=True)
        if "numbers" in res:
            print(f"    numbers: {json.dumps(res['numbers'], default=str)[:800]}")
        if "error" in res:
            print(f"    [ERROR] {res['error']}")
        print(f"    => {'PASSED' if res['passed'] else 'FAILED'} ({res['duration_s']}s)", flush=True)
        if not res["passed"]:
            failed.append(name)
    print(f"\n{len(args.checks or CHECKS) - len(failed)} passed, {len(failed)} failed: {failed}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
