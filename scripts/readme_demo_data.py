#!/usr/bin/env python3
"""Synthetic demo data for the README screenshots (a hotel CRS cutover).

Adds, to a local stack started with the harness overlay (it needs the test-only
destination fixture), the objects the README feature tour shows:

- the "CRS cutover wave 1" campaign (created when missing);
- Python library module ``hotel_helpers`` 1.0.0 and 1.1.0;
- data key ``guest-pii`` (rotated once) and destination credential
  ``crs_api_token`` (a random value nobody needs to know);
- templates: "CRS guest profiles" (v1 and v2: builtin, inline Python, library
  and Protect steps; record identity; read-back reconciliation; bearer auth,
  idempotency header and quota), "CRS stays" ($lookup of the guest profile),
  "CRS loyalty members", and "CRS room types" / "CRS rate plans" /
  "CRS offers" for packages;
- jobs in the campaign: a pilot on v1, wave 1 on v2 (reconciled with
  read-back, evidence sealed), stays with children waiting for a parent, and
  loyalty members rejected 422 / 409 / 503 by fixture fault rules (scoped to
  this script's tenant and cleared afterwards);
- version 2 packages with cross-package prerequisites, one of them waiting for
  a prerequisite nobody provides;
- an OpenAPI spec, an SLA target per CRS template and a webhook channel.

Everything is synthetic. Objects found by name or key are reused, so the
script can be run again. Files the screenshot run uploads are written to
``tests/harness/out/readme-files/`` (git-ignored).

It builds on the P8 demo data (role users designer@ / operator@ /
viewer@example.com, the 100,000-row "CRS reservations" job and the
"CRS cutover" plan). From a fresh stack:

    make harness-up && make seed && make harness-setup
    python3 tests/harness/p8_live.py run demo
    python3 scripts/readme_demo_data.py
    cd apps/web && README_SHOTS=1 npx playwright test e2e/readme-screenshots.spec.ts
    cd ../.. && python3 scripts/compress_png.py docs/images/readme

Environment: MP_API (http://localhost:8080), MP_DEST_ADMIN
(http://localhost:18099), MP_DEST (http://destination-fixture:8099),
MP_EMAIL / MP_PASSWORD (admin@example.com / admin123).
"""

from __future__ import annotations

import csv
import io
import json
import os
import secrets
import sys
import tarfile
import time
import urllib.error
import urllib.request
import uuid
from hashlib import sha256
from pathlib import Path
from typing import Any

API = os.environ.get("MP_API", "http://localhost:8080")
DEST_ADMIN = os.environ.get("MP_DEST_ADMIN", "http://localhost:18099")
DEST = os.environ.get("MP_DEST", "http://destination-fixture:8099")
EMAIL = os.environ.get("MP_EMAIL", "admin@example.com")
PASSWORD = os.environ.get("MP_PASSWORD", "admin123")
TENANT = "crs-readme"
CAMPAIGN = "CRS cutover wave 1"
REPO = Path(__file__).resolve().parent.parent
FILES = REPO / "tests" / "harness" / "out" / "readme-files"


# --------------------------------------------------------------------------- http


def http(method: str, url: str, token: str | None = None, body: Any = None, raw: bytes | None = None,
         headers: dict[str, str] | None = None, timeout: float = 60) -> tuple[int, Any]:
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
            status, text = resp.status, resp.read().decode()
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode()
    try:
        return status, json.loads(text) if text else None
    except json.JSONDecodeError:
        return status, text


def api(method: str, path: str, token: str, body: Any = None, ok: tuple[int, ...] = ()) -> Any:
    status, payload = http(method, f"{API}{path}", token, body)
    if status >= 300 and status not in ok:
        raise SystemExit(f"{method} {path}: HTTP {status}: {payload}")
    return payload


def items(payload: Any) -> list[dict]:
    return payload.get("items", []) if isinstance(payload, dict) else payload


def upload(token: str, name: str, data: bytes) -> dict:
    boundary = uuid.uuid4().hex
    body = (f"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n"
            f"Content-Type: application/octet-stream\r\n\r\n").encode() + data + f"\r\n--{boundary}--\r\n".encode()
    status, payload = http("POST", f"{API}/files", token, raw=body,
                           headers={"content-type": f"multipart/form-data; boundary={boundary}"}, timeout=120)
    if status >= 300:
        raise SystemExit(f"upload {name}: HTTP {status}: {payload}")
    return payload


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
            info.mtime = 1793577600  # fixed, so the archive (and its hash) is stable
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def wait(token: str, path: str, done: Any, timeout_s: int = 600) -> dict:
    deadline = time.time() + timeout_s
    while True:
        obj = api("GET", path, token)
        if done(obj):
            return obj
        if time.time() > deadline:
            raise SystemExit(f"timed out waiting for {path}: {obj.get('status')}")
        time.sleep(2)


def wait_job(token: str, job_id: int, timeout_s: int = 600) -> dict:
    return wait(token, f"/jobs/{job_id}", lambda j: j["status"] in ("succeeded", "failed", "cancelled"), timeout_s)


def find_job(token: str, campaign_id: int, filename: str) -> dict | None:
    page = api("GET", f"/jobs?campaign_id={campaign_id}&q={filename}&page=1&page_size=50&status=all", token)
    hits = [j for j in items(page) if (j.get("source") or {}).get("filename") == filename]
    return min(hits, key=lambda j: j["id"]) if hits else None


def run_once(token: str, campaign_id: int, template_id: int, filename: str, data: bytes, **extra: Any) -> dict:
    existing = find_job(token, campaign_id, filename)
    if existing:
        return existing
    up = upload(token, filename, data)
    job = api("POST", "/jobs", token, {"rule_template_id": template_id, "source_ref": up["source_ref"],
                                       "campaign_id": campaign_id, **extra})
    return wait_job(token, job["id"])


# ---------------------------------------------------------------------- content

HOTEL_HELPERS_1_0 = '''"""Hotel helpers: phone numbers and initials for guest profiles."""
import re

DIAL_CODES = {"PT": "351", "ES": "34", "GB": "44", "FR": "33", "DE": "49"}


def normalize_phone(value, row, default_country="PT"):
    """Phone number in E.164, e.g. +351912345678."""
    raw = str(value or "").strip()
    digits = re.sub(r"[^0-9]", "", raw)
    if raw.startswith("+"):
        return "+" + digits
    if digits.startswith("00"):
        return "+" + digits[2:]
    country = (row.get("country") or default_country).upper()
    return "+" + DIAL_CODES.get(country, DIAL_CODES[default_country]) + digits.lstrip("0")


def initials(value, row):
    """First letter of each word, upper case."""
    return "".join(w[0].upper() for w in str(value).split() if w)
'''

HOTEL_HELPERS_1_1 = HOTEL_HELPERS_1_0 + '''

def loyalty_tier(value, row, gold_from=5000, silver_from=1000):
    """Loyalty tier from a points balance."""
    points = int(str(value or "0").strip() or 0)
    if points >= gold_from:
        return "GOLD"
    if points >= silver_from:
        return "SILVER"
    return "BLUE"
'''

OPENAPI = {
    "openapi": "3.0.3",
    "info": {"title": "CRS API (synthetic)", "version": "1.0.0"},
    "servers": [{"url": DEST}],
    "paths": {
        "/v1/profiles": {
            "post": {"operationId": "createProfile", "summary": "Create a guest profile",
                     "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Profile"}}}},
                     "responses": {"201": {"description": "Created"}}},
            "get": {"operationId": "findProfiles", "summary": "Find guest profiles by external id",
                    "parameters": [{"name": "external_id", "in": "query", "schema": {"type": "string"}}],
                    "responses": {"200": {"description": "Matching profiles"}}}},
        "/v1/stays": {
            "post": {"operationId": "createStay", "summary": "Create a stay for a guest profile",
                     "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Stay"}}}},
                     "responses": {"201": {"description": "Created"}}}},
    },
    "components": {"schemas": {
        "Profile": {"type": "object", "required": ["external_id"], "properties": {
            "external_id": {"type": "string"}, "first_name": {"type": "string"}, "last_name": {"type": "string"},
            "email": {"type": "string", "format": "email"}, "phone": {"type": "string"},
            "country": {"type": "string"}, "passport": {"type": "string"}}},
        "Stay": {"type": "object", "required": ["external_id", "guest_id"], "properties": {
            "external_id": {"type": "string"}, "guest_id": {"type": "string"}, "room_type": {"type": "string"},
            "nights": {"type": "integer"}, "arrival": {"type": "string"}}},
    }},
}

FIRST = ["ana", "joao", "maria", "pedro", "ines", "tiago", "sofia", "miguel", "lucia", "carlos",
         "emma", "liam", "chloe", "noah", "lea", "hugo", "clara", "jonas", "marta", "diego"]
LAST = ["silva", "santos", "ferreira", "costa", "oliveira", "martins", "rocha", "almeida", "garcia", "dubois",
        "muller", "smith", "lopez", "moreau", "schmidt", "brown", "pereira", "ribeiro", "navarro", "weber"]
COUNTRIES = ["pt", "es", "gb", "fr", "de"]

PROFILE_COLS = ["external_id", "profile_number", "first_name", "last_name", "email", "phone", "country",
                "passport_no", "points", "arrival_date"]


def profile_rows(start: int, count: int, prefix: str = "P") -> list[list[Any]]:
    rows = []
    for i in range(start, start + count):
        f, l = FIRST[i % len(FIRST)], LAST[(i * 7) % len(LAST)]
        country = COUNTRIES[i % len(COUNTRIES)]
        phone = ["0912 345 %03d" % i, "+34 612 345 %03d" % i, "00447700900%03d" % i][i % 3]
        rows.append([f"G-{prefix}{i:04d}", f"{prefix}-{i:04d}", f"  {f} ", f"{l} ",
                     f"{f.title()}.{l.title()}{i}@Example.test", phone, country, f" X{i:07d} ",
                     (i * 397) % 9000, f"2026-12-{(i % 28) + 1:02d}"])
    return rows


def profiles_schema(version: int) -> dict:
    steps_last = [{"fn": "builtin.trim"}, {"fn": "builtin.uppercase" if version == 1 else "builtin.title"}]
    payload: dict[str, Any] = {
        "external_id": {"$from": "external_id"},
        "first_name": {"$from": "first_name", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.title"}]},
        "last_name": {"$from": "last_name", "$steps": steps_last},
        "display_name": {"$from": ["first_name", "last_name"], "$steps": [
            {"fn": "builtin.join", "args": {"separator": " "}},
            {"fn": "python", "code": "result = ' '.join(value.split()).title()"}]},
        "email": {"$from": "email", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.lowercase"}]},
        "phone": {"$from": "phone", "$steps": [
            {"lib": {"module": "hotel_helpers", "version": "1.0.0", "function": "normalize_phone"},
             "args": {"default_country": "PT"}}]},
        "country": {"$from": "country", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.uppercase"}]},
        "passport": {"$from": "passport_no", "$steps": [
            {"fn": "builtin.trim"}, {"$crypto": {"op": "encrypt", "keyRef": "guest-pii", "alg": "aes-gcm"}}]},
        "arrival": {"$from": "arrival_date", "$steps": [
            {"fn": "builtin.date_format", "args": {"input": "%Y-%m-%d", "output": "%d/%m/%Y"}}]},
    }
    if version >= 2:
        payload["loyalty_tier"] = {"$from": "points", "$steps": [
            {"lib": {"module": "hotel_helpers", "version": "1.1.0", "function": "loyalty_tier"},
             "args": {"gold_from": 5000}}]}
    return {
        "id": "crs_profiles", "version": version, "name": "CRS guest profiles",
        "source": {"type": "csv", "options": {"header": True, "delimiter": ","},
                   "schema": [{"name": c, "type": "integer" if c == "points" else "string"} for c in PROFILE_COLS]},
        "preprocess": [],
        "mapping": {"payload": payload},
        "destination": {
            "type": "http", "method": "POST", "url": f"{DEST}/v1/profiles",
            "headers": {"X-Tenant": TENANT},
            "auth": {"type": "bearer", "secretRef": "crs_api_token"},
            "idempotencyHeader": "Idempotency-Key",
            "quota": {"key": "crs-api", "requestsPerSecond": 20, "burst": 20},
        },
        "identity": {"entity": "guest-profile", "key": {"$from": "profile_number"}, "idPath": "$.id"},
        "reconciliation": {"idPath": "$.id", "verify": {
            "method": "GET", "url": f"{DEST}/v1/profiles", "headers": {"X-Tenant": TENANT},
            "queryParams": {"external_id": {"$from": "external_id"}}, "foundPath": "$.data[0].id",
            "compare": [{"path": "$.data[0].external_id", "expect": {"$from": "external_id"}}], "ratePerSecond": 20}},
        "execution": {"rows": "independent", "maxParallelRows": 4 if version == 1 else 8},
        "retry": {"maxAttempts": 3, "backoff": "exponential", "initialIntervalMs": 500},
    }


def simple_schema(key: str, name: str, entity: str, cols: list[str], *, quota: dict | None = None,
                  payload: dict | None = None) -> dict:
    dest: dict[str, Any] = {"type": "http", "method": "POST", "url": f"{DEST}/v1/{entity}",
                            "headers": {"X-Tenant": TENANT}, "idempotencyHeader": "Idempotency-Key"}
    if quota:
        dest["quota"] = quota
    return {
        "id": key, "version": 1, "name": name,
        "source": {"type": "csv", "options": {"header": True, "delimiter": ","},
                   "schema": [{"name": c, "type": "string"} for c in cols]},
        "preprocess": [],
        "mapping": {"payload": payload or {c: {"$from": c} for c in cols}},
        "destination": dest,
        "reconciliation": {"idPath": "$.id"},
        "execution": {"rows": "independent", "maxParallelRows": 8},
        "retry": {"maxAttempts": 3, "backoff": "fixed", "initialIntervalMs": 300},
    }


STAY_COLS = ["external_id", "stay_number", "profile_number", "room_type", "nights", "arrival_date"]


def stays_schema() -> dict:
    s = simple_schema("crs_stays", "CRS stays", "stays", STAY_COLS, payload={
        "external_id": {"$from": "external_id"},
        "guest_id": {"$lookup": {"entity": "guest-profile", "key": {"$from": "profile_number"}}},
        "room_type": {"$from": "room_type", "$steps": [{"fn": "builtin.uppercase"}]},
        "nights": {"$from": "nights", "$steps": [{"fn": "builtin.coerce", "args": {"to": "integer"}}]},
        "arrival": {"$from": "arrival_date"},
    })
    s["identity"] = {"entity": "stay", "key": {"$from": "stay_number"}, "idPath": "$.id"}
    return s


# ------------------------------------------------------------------------ steps


def template(token: str, key: str, name: str, schema: dict) -> dict:
    """The newest version of `key`, creating and publishing v1 when missing."""
    versions = items(api("GET", f"/rule-templates?template_key={key}", token))
    if versions:
        return max(versions, key=lambda t: t["version"])
    created = api("POST", "/rule-templates", token, {"name": name, "template_key": key, "schema_json": schema})
    api("POST", f"/rule-templates/{created['id']}/publish", token)
    return created


def new_version(token: str, base: dict, version: int, schema: dict) -> dict:
    versions = items(api("GET", f"/rule-templates?template_key={base['template_key']}", token))
    have = [t for t in versions if t["version"] >= version]
    if have:
        return min(have, key=lambda t: t["version"])
    created = api("POST", f"/rule-templates/{base['id']}/versions", token, {"name": base["name"], "schema_json": schema})
    api("POST", f"/rule-templates/{created['id']}/publish", token)
    return created


def package(key: str, files: list[dict]) -> bytes:
    manifest: dict[str, Any] = {"version": 2, "packageKey": key, "files": []}
    content: dict[str, bytes] = {}
    for f in files:
        entry: dict[str, Any] = {"id": f["id"], "path": f["path"], "sha256": sha256(f["data"]).hexdigest(),
                                 "template": {"key": f["template"], "version": 1}}
        for k in ("requires", "provides"):
            if f.get(k):
                entry[k] = [{"key": x, "version": "1"} for x in f[k]]
        manifest["files"].append(entry)
        content[f["path"]] = f["data"]
    return tar_gz({"manifest.json": json.dumps(manifest, indent=2).encode(), **content})


def submit_package(token: str, campaign_id: int, name: str, data: bytes, wait_done: bool = True) -> dict:
    key = name.removesuffix(".tar.gz")
    for b in items(api("GET", f"/batches?campaign_id={campaign_id}", token)):
        if b.get("batch_key") == key:
            return b
    up = upload(token, name, data)
    batch = api("POST", "/batches", token, {"source_ref": up["source_ref"], "campaign_id": campaign_id})
    if not wait_done:
        return batch
    return wait(token, f"/batches/{batch['id']}",
                lambda b: b.get("status") in ("succeeded", "failed", "partial", "quarantined", "cancelled"), 600)


def main() -> int:
    status, login = http("POST", f"{API}/auth/login", body={"email": EMAIL, "password": PASSWORD})
    if status != 200:
        print(f"login failed: {status} {login}", file=sys.stderr)
        return 1
    token = login["token"]
    FILES.mkdir(parents=True, exist_ok=True)

    camps = items(api("GET", "/campaigns", token))
    camp = next((c for c in camps if c["name"] == CAMPAIGN), None) or api("POST", "/campaigns", token, {"name": CAMPAIGN})
    cid = camp["id"]
    print(f"campaign {CAMPAIGN}: {cid}")

    for version, source in (("1.0.0", HOTEL_HELPERS_1_0), ("1.1.0", HOTEL_HELPERS_1_1)):
        api("POST", "/python-modules", token, {"name": "hotel_helpers", "version": version, "source": source,
                                               "filename": "hotel_helpers.py",
                                               "description": "Phone numbers, initials and loyalty tiers"})
    key_status, key = http("GET", f"{API}/crypto-keys/guest-pii", token)
    if key_status == 404:
        api("POST", "/crypto-keys", token, {"name": "guest-pii", "label": "Guest passport numbers"})
        api("POST", "/crypto-keys/guest-pii/rotate", token)
    for name, label in (("crs_api_token", "CRS API bearer token"), ("crs_oauth_client", "CRS OAuth2 client secret")):
        sec_status, _ = http("GET", f"{API}/secrets/{name}", token)
        if sec_status == 404:
            # Random values: the fixture accepts any bearer token, and nobody needs to know them.
            api("PUT", f"/secrets/{name}", token, {"value": secrets.token_hex(24), "label": label})
    api("POST", "/openapi-specs", token, {"name": "CRS API (synthetic)", "spec": OPENAPI})
    api("PUT", "/release-bindings/destination/crs-api", token, {"local_value": DEST})
    api("PUT", "/release-bindings/secret/crs-token", token, {"local_value": "crs_api_token"})

    # Templates.
    prof1 = template(token, "crs_profiles", "CRS guest profiles", profiles_schema(1))
    pilot = run_once(token, cid, prof1["id"], "profiles_pilot.csv", csv_bytes(PROFILE_COLS, profile_rows(1, 10)))
    prof2 = new_version(token, prof1, 2, profiles_schema(2))
    stays = template(token, "crs_stays", "CRS stays", stays_schema())
    loyalty_cols = ["external_id", "member_number", "email", "tier"]
    loyalty = template(token, "crs_loyalty", "CRS loyalty members",
                       simple_schema("crs_loyalty", "CRS loyalty members", "loyalty", loyalty_cols))
    inv = {"key": "crs-inventory", "requestsPerSecond": 4, "burst": 4}
    rooms = template(token, "crs_room_types", "CRS room types",
                     simple_schema("crs_room_types", "CRS room types", "room_types",
                                   ["external_id", "code", "name", "beds"], quota=inv))
    rates = template(token, "crs_rate_plans", "CRS rate plans",
                     simple_schema("crs_rate_plans", "CRS rate plans", "rate_plans",
                                   ["external_id", "code", "room_type", "price"]))
    offers = template(token, "crs_offers", "CRS offers",
                      simple_schema("crs_offers", "CRS offers", "offers", ["external_id", "code", "rate_plan"]))
    print("templates:", {t["name"]: t["id"] for t in (prof2, stays, loyalty, rooms, rates, offers)})

    # Wave 1 profiles on v2, reconciled with read-back; the first evidence download seals it.
    wave1 = run_once(token, cid, prof2["id"], "profiles_wave1.csv", csv_bytes(PROFILE_COLS, profile_rows(11, 60)))
    recs = api("GET", f"/jobs/{wave1['id']}/reconciliations", token)
    if not items(recs):
        api("POST", f"/jobs/{wave1['id']}/reconciliations", token, {"verify": True})
        wait(token, f"/jobs/{wave1['id']}/reconciliations/1", lambda r: r.get("status") in ("completed", "stale", "failed"))
    http("GET", f"{API}/jobs/{wave1['id']}/reconciliations/1/evidence?format=csv", token)
    for j in (pilot,):
        if not items(api("GET", f"/jobs/{j['id']}/reconciliations", token)):
            api("POST", f"/jobs/{j['id']}/reconciliations", token, {"verify": False})

    # Stays: six point at profiles nobody migrated, so they wait for their parent.
    stay_rows = [[f"S-{i:05d}", f"ST-{i:05d}", f"P-{(i % 70) + 1:04d}" if i % 13 else f"P-9{i:03d}",
                  ["dbl", "twn", "ste", "sgl"][i % 4], str((i % 6) + 1), f"2026-12-{(i % 28) + 1:02d}"]
                 for i in range(1, 81)]
    run_once(token, cid, stays["id"], "stays_wave1.csv", csv_bytes(STAY_COLS, stay_rows))

    # Loyalty members: the fixture rejects some (422, 409) and fails others (503, outcome unknown).
    if not find_job(token, cid, "loyalty_wave1.csv"):
        faults = ([{"id": f"rm-422-{i}", "tenant": TENANT, "entity": "loyalty", "external_id": f"L-{i:04d}",
                    "action": "reject", "status": 422} for i in (3, 9, 17, 24, 31)]
                  + [{"id": f"rm-409-{i}", "tenant": TENANT, "entity": "loyalty", "external_id": f"L-{i:04d}",
                      "action": "reject", "status": 409} for i in (5, 12, 27)]
                  + [{"id": f"rm-503-{i}", "tenant": TENANT, "entity": "loyalty", "external_id": f"L-{i:04d}",
                      "action": "server_error", "status": 503} for i in (14, 36)])
        st, prev = http("GET", f"{DEST_ADMIN}/_admin/faults")
        http("PUT", f"{DEST_ADMIN}/_admin/faults", body=(prev or []) + faults)
        try:
            rows = [[f"L-{i:04d}", f"M-{i:05d}", f"member{i}@example.test", ["BLUE", "SILVER", "GOLD"][i % 3]]
                    for i in range(1, 41)]
            run_once(token, cid, loyalty["id"], "loyalty_wave1.csv", csv_bytes(loyalty_cols, rows))
        finally:
            http("PUT", f"{DEST_ADMIN}/_admin/faults", body=prev or [])

    # Packages: per-file templates and dependencies; prerequisites across packages.
    room_csv = csv_bytes(["external_id", "code", "name", "beds"],
                         [[f"RT-{c}", c, n, b] for c, n, b in (("DBL", "Double", "1"), ("TWN", "Twin", "2"),
                                                                ("STE", "Suite", "1"), ("SGL", "Single", "1"))])
    rate_csv = csv_bytes(["external_id", "code", "room_type", "price"],
                         [[f"RP-{r}-{c}", f"{r}-{c}", c, p] for r, p in (("BAR", "180"), ("NRF", "150"))
                          for c in ("DBL", "TWN", "STE", "SGL")])
    offer_csv = csv_bytes(["external_id", "code", "rate_plan"],
                          [[f"OF-{i}", f"WINTER-{i}", "BAR-DBL"] for i in range(1, 7)])
    spa_csv = csv_bytes(["external_id", "code", "rate_plan"], [[f"SPA-{i}", f"SPA-{i}", "BAR-STE"] for i in range(1, 4)])
    core = package("crs-wave1-inventory", [
        {"id": "room-types", "path": "room_types.csv", "data": room_csv, "template": "crs_room_types",
         "provides": ["room-types"]},
        {"id": "rate-plans", "path": "rate_plans.csv", "data": rate_csv, "template": "crs_rate_plans",
         "requires": ["room-types"], "provides": ["rate-plans"]}])
    (FILES / "crs-wave1-inventory.tar.gz").write_bytes(core)
    submit_package(token, cid, "crs-wave1-inventory.tar.gz", core)
    offers_pkg = package("crs-wave1-offers", [
        {"id": "offers", "path": "offers.csv", "data": offer_csv, "template": "crs_offers",
         "requires": ["rate-plans"], "provides": ["offers"]}])
    submit_package(token, cid, "crs-wave1-offers.tar.gz", offers_pkg)
    spa_pkg = package("crs-wave1-spa", [
        {"id": "spa", "path": "spa_offers.csv", "data": spa_csv, "template": "crs_offers",
         "requires": ["spa-treatments"], "provides": ["spa-offers"]}])
    submit_package(token, cid, "crs-wave1-spa.tar.gz", spa_pkg, wait_done=False)

    # SLA targets: profiles within 30 minutes; the 100,000-row reservations job against a day.
    api("PUT", "/sla-targets/crs_profiles", token, {"target_minutes": 30})
    running = items(api("GET", "/jobs/running", token))
    for j in running:
        if j.get("template_name") == "CRS reservations" and j.get("template_key"):
            api("PUT", f"/sla-targets/{j['template_key']}", token, {"target_minutes": 1440})
            break

    channels = items(api("GET", "/notification-channels", token))
    if not any(c["name"] == "CRS on-call" for c in channels):
        api("POST", "/notification-channels", token, {
            "name": "CRS on-call", "kind": "webhook", "url": "http://host.docker.internal:18555/hook/crs-oncall",
            "signing_secret": secrets.token_hex(16),
            "events": ["job.failed", "job.unresolved", "job.stalled", "job.sla_at_risk", "batch.failed",
                       "plan_run.blocked"]})

    # Files the capture script uploads (it writes a fresh profiles test wave itself on every run).
    (FILES / "room_inventory_a.csv").write_bytes(csv_bytes(
        ["external_id", "code", "name", "beds"], [[f"INV-A-{i:04d}", f"R{i:04d}", f"Room {i}", "2"] for i in range(400)]))
    (FILES / "room_inventory_b.csv").write_bytes(csv_bytes(
        ["external_id", "code", "name", "beds"], [[f"INV-B-{i:04d}", f"R{i:04d}", f"Room {i}", "1"] for i in range(400)]))
    (FILES / "hotel_helpers.py").write_text(HOTEL_HELPERS_1_1)
    print(f"files for the screenshot run: {FILES}")
    print(json.dumps({"campaign": cid, "profiles": [prof1["id"], prof2["id"]], "wave1_job": wave1["id"]}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
