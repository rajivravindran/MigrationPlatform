# Security

## Threat model

The platform handles potentially sensitive source data (PII, financial
records) and downstream API credentials. The assumed attacker is a
low-privilege cluster tenant, a malicious template author, or a stolen
user session. We defend in depth across auth, secret handling, sandboxing,
transport, and audit.

## Authentication

- JWT RS256, 1h access token TTL. Refresh via re-login.
- Passwords hashed with **Argon2id**: m=65_536, t=3, p=1.
- Signing key stored in the cluster Secret `migration-platform`; rotated via
  `migration-admin rotate-jwt`, with zero-downtime dual-kid publication at
  `/.well-known/jwks.json`.
- `/auth/login` is rate limited (10/min/IP) and logs failed attempts to the
  audit log.

## Authorization

Roles (least → most privileged):

| Role       | Capabilities                                                             |
| ---------- | ------------------------------------------------------------------------ |
| `viewer`   | Read templates, jobs, schedules, rows, connectors (sans secrets).        |
| `operator` | viewer + start/pause/resume/cancel/retry jobs + trigger schedules.       |
| `editor`   | operator + create/update templates, connectors, schedules (incl. publish). |
| `admin`    | editor + user management, delete, rotate secrets.                        |

Release promotion ([promotion.md](promotion.md)): editors may export and
verify bundles; only admins import, approve, reject, activate and manage
bindings. In a `production` installation the approver must differ from the
importer and must cite UAT evidence. Bundles never contain secret values: export
refuses literal credentials and any decrypted secret value of the organization.

Enforced by an `axum` middleware that inspects the JWT `role` claim and
rejects with `403 forbidden.insufficient_role`.

### Source ownership

Jobs, samples, batches and schedules can only name sources owned by the
caller's organization ([ADR 0001](adr/0001-source-identity.md)): uploads are
registered in `sources`, connectors are looked up by `(id, org_id)`, and
watched or staged object locations must start with `orgs/{org_id}/`.
The worker re-checks ownership and object version before every read, loads
connector credentials itself (they never enter workflow history) and fetches
remote sources through the SSRF-guarded egress client.

| Setting (orchestrator) | Default | Effect |
| ---------------------- | ------- | ------ |
| `ALLOW_LOCAL_SOURCE_PATHS` | `false` | `true` lets ingest read worker-local `path` sources. Never set in shared deployments. |
| `WATCH_ALLOWED_BUCKETS` (API and orchestrator) | empty | Buckets besides `MINIO_BUCKET` that watched/SFTP-staging connectors may use. Prefixes must still start with `orgs/{org_id}/`. |
| `ALLOW_PRIVATE_DESTINATIONS` | `false` | `true` disables the private-address egress block for destinations and remote sources (dev compose only). |

## Secret handling

- User-provided secrets (Salesforce refresh tokens, custom API keys, etc.)
  are encrypted **before** hitting the database with **AES-GCM-256**.
- Key material is read from `AES_MASTER_KEY` (32 bytes hex, required).
- Ciphertext layout: `nonce (12B) || ct || tag (16B)`.
- `AES_MASTER_KEY_PREV` supports rolling key rotation: reads attempt current
  then previous; writes always use current. After `migration-admin rotate-secrets`
  re-wraps all rows, remove the previous key from the Secret.
- Connector secrets are encrypted at rest. Destination secrets
  (`PUT /secrets/{name}`) are write-only: list/get return metadata, never
  the value. `CallEndpoint` decrypts `auth.secretRef` at send time; the
  value does not enter workflow history, job rows or the audit log.
- OAuth2 client credentials (`auth.type: oauth2_client`): `secretRef`
  names the client secret. The worker exchanges it at `tokenUrl` (https;
  http only with `ALLOW_PRIVATE_DESTINATIONS`; no embedded credentials;
  same egress-guarded client as destination calls). Access tokens are
  cached in worker memory only, keyed by org, token URL, client, scope,
  audience and a digest of the secret. Secrets and tokens are never put in
  activity input/output, errors, logs or audit; destination responses
  that echo a credential are redacted before they are stored.
- `POST /destinations/test` (admin/editor) runs in the orchestrator: an
  OAuth2 token request, or a HEAD/GET with the auth header. It never sends
  a write method and does not follow redirects. Audited without values.
- `record_audit` stores the `before_json` / `after_json` it is given. Callers
  must not pass secret values. There is no automatic redaction layer.

## Python sandbox (`$py`)

User-written expressions run in a sidecar Python worker. RestrictedPython
is a guard, not the isolation boundary; the child process and container are.

- Each call is `python -I sandbox_child.py` in its own process group, with
  an empty environment. The parent always kills and reaps the group.
- `RestrictedPython` plus a custom policy: no `import` / `open` / `getattr`
  / `__import__`; no walking into module objects (closes `re.enum.bltns`);
  `_getitem_` only on dict/list/tuple/str/range/`re.Match`.
- Child rlimits (defaults, overridable): `RLIMIT_CPU = 2s`,
  `RLIMIT_AS = 256 MiB`, `RLIMIT_NOFILE = 16`, `RLIMIT_FSIZE = 0`.
  There is no `RLIMIT_NPROC=0` and no seccomp in the Dockerfile.
- Wall clock `SANDBOX_TIMEOUT_S` (default 2s) and output cap
  `SANDBOX_MAX_OUTPUT_BYTES` (default 1 MiB).
- Previews and preflights (`POST /dry-run`, `POST /preflight`) run the same
  sandbox with the same limits through the `preview_preprocess_batch` /
  `preview_render_batch` activities, so `POST /dry-run` (inline, possibly
  unsaved Python) is limited to admin/editor. Errors are returned to the
  caller as data, truncated to 500 characters.
- Tests in `apps/transform-worker/tests/test_sandbox*.py` cover indexing,
  known escapes and process cleanup. Do not claim "40+ patterns" or
  network-blocking seccomp.

## Destination endpoints

- HTTPS only. Outbound HTTP->HTTPS is rejected unless `destination.allow_http`
  is explicitly set (emits a template-publish warning).
- DNS pinning: the orchestrator resolves the destination host once per job
  and re-uses the resolution; prevents `example.com` swapping to internal
  addresses mid-job.
- Private IPs (RFC1918, 169.254.*, 127.*) are rejected with
  `destination.private_address_forbidden` unless the template is marked
  `internal: true` (admin-only).
- Static request headers are allowed; values are template-rendered but not
  arbitrary code.

## Transport

- API serves TLS in production (ingress-managed certs).
- Strict HTTP headers via middleware:
  - `Strict-Transport-Security: max-age=63072000; includeSubDomains; preload`
  - `Content-Security-Policy: default-src 'none'; connect-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; frame-ancestors 'none'`
  - `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`
  - `Referrer-Policy: no-referrer`
  - `Permissions-Policy: geolocation=(), microphone=(), camera=()`
- CSRF: login/logout + mutating endpoints require a bearer token, not
  cookies, which sidesteps CSRF; the `/api/files` browser-proxy endpoint
  is same-origin-only.
- NetworkPolicies restrict which pods can talk to Postgres/Redis/Temporal.

## Audit log

Every mutating API call writes to `audit_log`:

```
audit_log(id, occurred_at, actor_user_id, actor_ip, request_id,
          action, resource_type, resource_id, diff_json, outcome)
```

Retention: 180 days by default; export via `migration-admin audit export`.

## Secure defaults checklist

- Strong admin password enforced at `create-user`.
- MinIO keys rotated on first boot (`scripts/seed.sh` warns if default).
- Temporal connection uses TLS + server-name verification in prod values.
- All Dockerfiles run as non-root (`uid=10001`).
- Read-only root filesystem enforced in Helm `securityContext`.
- No `:latest` tags anywhere; images are pinned + signed via cosign.
