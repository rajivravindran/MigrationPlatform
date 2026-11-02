# Security

## Threat model

The platform handles potentially sensitive source data (PII, financial
records) and downstream API credentials. The assumed attacker is a
low-privilege cluster tenant, a malicious template author, or a stolen
user session. We defend in depth across auth, secret handling, sandboxing,
transport, and audit. The platform master key protects the platform's own
credentials; organization data keys protect field values in the data plane
and are used only inside the orchestrator (see
[Field-level data keys](#field-level-data-keys-crypto-bl-005)).

## Authentication

- JWT RS256, 12h token lifetime (`apps/api/src/security/jwt.rs`). There is
  no refresh token: sign in again.
- Passwords hashed with **Argon2id** at the `argon2` crate's defaults
  (m = 19 MiB, t = 2, p = 1).
- The RSA signing keypair is read from `JWT_PRIVATE_KEY_PATH` /
  `JWT_PUBLIC_KEY_PATH` (Helm: `secrets.jwtPrivateKey` /
  `secrets.jwtPublicKey`, mounted at `/run/secrets/`; compose: `make keys`).
  Without them the API generates a throwaway pair at boot and every token
  dies on restart, so production must set them. To rotate, replace both
  files and restart the API; tokens signed with the old key stop working at
  once and everyone signs in again (there is no second key, no `kid` and no
  JWKS endpoint).
- Failed sign-ins are recorded in Activity (`auth login_failed`: the email
  tried and the reason, never the password). The API does not rate-limit
  `/auth/login`; put a limit on the ingress in front of it.
- Machines (agents, the MCP server, CI) do not log in: they use a service
  account's API key as the bearer credential. See
  [Service accounts and API keys](#service-accounts-and-api-keys-bl-009).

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

Enforced in each handler (`require_role` on the `role` claim of the JWT or
API key), which rejects with `403` and error code `forbidden`.

### Service accounts and API keys (BL-009)

Machine identities for agents, the MCP server ([agents.md](agents.md)) and
CI. A **service account** belongs to one organization, has a role like a
person, and is backed by a `users` row of `account_kind = 'service'` with
no email and a password hash Argon2 can never produce, so it can never sign
in with a password. Everything it does is checked and audited like a
person's action; Activity names the service account as the actor.

**API keys.** A key looks like `mpk_<10 chars>_<40 chars>` (alphanumeric,
about 238 bits of randomness in the secret part).

| Property | How |
| -------- | --- |
| Hashed at rest | Only the SHA-256 of the full key is stored (`api_keys.key_hash`). A key is a high-entropy random secret, not a password, so a fast hash is enough; the comparison is constant-time. |
| Shown once | The full key is returned only by the call that issues it (UI, `POST /service-accounts/{id}/keys`, `migration-admin create-service-account`). It cannot be read back. |
| Recognisable | The prefix (`mpk_` + 10 characters) is stored in clear, unique, shown in the UI and recorded in Activity, so a leaked key can be identified and revoked without anyone seeing the secret. |
| Revocable | `DELETE /service-accounts/{id}/keys/{key_id}`, or disable the whole account. Both are checked on every request, so they take effect on the next one. |
| Expiring | Optional lifetime of 1–3650 days. Expired keys are refused. |
| Last used | `last_used_at` is updated at most once a minute, off the request path. |
| Audited | Account create / update / disable / enable and key issue / revoke are Activity entries (`service_account`, `api_key`) naming the key by prefix. The key is never logged or recorded. |

**Authentication.** A bearer credential starting with `mpk_` is treated as
an API key, anything else as a JWT; both go through the same extractor
(`AuthUser`) and end in the same claims, so every handler's
`require_role` and organization filter apply unchanged. A request runs with
the account's **current** role (changing it takes effect at once). Unknown,
malformed, forged (right prefix, wrong secret), revoked or expired keys and
keys of disabled accounts are `401`.

**Scopes.** On top of the role, each key lists the areas of the API it may
call (`templates:read`, `jobs:write`, `dry_run`, …; table in
[api.md](api.md#service-accounts-and-api-keys-bl-009)). The scope is checked
from the method and path before the handler runs; a route without a listed
scope needs `*`, so a key gets nothing it was not explicitly given,
including routes added later. Missing scope: `403`.

**What keys can never do.**

- Manage service accounts or keys (create, change, issue, revoke): those
  routes require a signed-in administrator, so a leaked key cannot mint a
  longer-lived one or re-enable itself.
- Manage data keys or destination credentials: every `/crypto-keys` and
  `/secrets` route (reads included) refuses API keys, so a key can neither
  rotate, revoke or create a data key nor replace a credential with one it
  controls.
- Reopen a dependency completion or acknowledge an affected dependent
  (`POST /dependencies/...`): both record a person's judgement. The
  dependency graph itself is readable with `batches:read`, business-key
  relationships with `jobs:read`.
- Start a live (`standard`) job — `POST /jobs` or `POST /jobs/{id}/rerun` —
  on a template version that no person published, made active, or
  activated in a release. They may run `test` executions and publish drafts
  for testing;
  promotion to live work stays a human decision. (`trigger_schedule` runs a
  schedule a person configured; do not give agents `schedules:write`.)
- Read credential values: destination secrets are write-only for everyone.

**Handling keys.** Issue one key per consumer (one per MCP server
deployment or CI pipeline), with the least role and scopes, and an expiry.
Store it in the consumer's secret store (`MIGRATION_API_KEY`), never in a
repository, template, prompt or chat. Rotate by issuing a new key, switching
the consumer, then revoking the old key. Revoke immediately on suspicion;
**Settings → Service accounts** shows when each key was last used.

**MCP server.** The optional MCP server ([install.md](install.md#mcp-server-for-agents-bl-009))
is a client of this API and has no privileges of its own. Over streamable
HTTP it refuses anonymous callers: a caller sends its own key (passed
through), or a shared host token that maps to the server's configured key.
It binds to `127.0.0.1` by default and can check `Host` headers
(`MIGRATION_MCP_ALLOWED_HOSTS`) against DNS rebinding. It validates every
tool input against a strict schema and every template against
`packages/rule-schema` before calling the API, and reads local files only
inside `MIGRATION_MCP_UPLOAD_DIR` when the operator sets it.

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
- Key material is read from `MASTER_KEY` (required by the API and the
  orchestrator): base64 of 32 random bytes (`openssl rand -base64 32`). Any
  other string of at least 32 characters is accepted and SHA-256-hashed
  into a key (convenient for development, weaker for production).
- Stored as two columns: `ciphertext` (AES-GCM output, ending in the 16-byte
  tag) and the 12-byte `nonce`.
- `MASTER_KEY_PREV` supports rolling rotation: the API and the orchestrator
  try `MASTER_KEY` first and then `MASTER_KEY_PREV` when reading; writes
  always use `MASTER_KEY`. `migration-admin rotate-secrets` re-wraps every
  stored value under `MASTER_KEY`; then remove `MASTER_KEY_PREV`
  ([operations.md](operations.md#rotating-the-master-key)).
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

## Field-level data keys (`$crypto`, BL-005)

**Threat model: two kinds of keys.** The platform master key
(`MASTER_KEY`) protects the platform's *own* secrets at
rest: connector credentials, destination credentials, the LLM key, and the
data keys themselves. It never touches customer field values. **Data keys**
(DEKs) are organization-owned keys on the *data plane*: `$crypto` steps use
them to encrypt or tokenize a source field before it is sent, or to decrypt
or detokenize a value from a previous response before it is used. Each DEK
is 32 random bytes generated by the API, wrapped with the master key
(AES-256-GCM, same layout as secrets), and unwrapped only inside the
orchestrator's `CallEndpoint` activity for the call that needs it. Someone
who reads the database without the master key learns neither the DEKs nor
the protected values. Someone who holds the master key *and* the database
can unwrap every DEK, so the master key stays the root of trust until an
external KMS is supported (P1). A template author can use a key by name
but can never read it: the API never returns key material, and decrypted
values never reach workflow history, job records or the audit log unless a
step opts in (`persistDecrypted`).

**Where crypto runs.** Only in `CallEndpoint` (Go, trusted). The workflow
renders each `$crypto` value as a *slot* (operation, key name, input) and a
reserved marker (`__mpcrypto_N__`) in the request; the activity loads the
key of the job's organization by name, unwraps the version it needs,
computes the results, substitutes them into a copy of the request used only
for sending, and zeroes the keys. The Python sandbox never sees a `$crypto`
step (the transform worker refuses one if it arrives). Templates with
`$crypto` do not run in row chunks. A source value that contains the marker
text fails the row before anything is sent.

| What | Where it may appear |
| ---- | ------------------- |
| DEK, lookup key | Postgres (wrapped), `CallEndpoint` memory for one call. Never in workflow inputs, activity inputs or results, history, logs, audit, API responses. |
| Encrypt / tokenize **input** (source value) | Where source values already are: the ingested rows in history, `job_rows.row_json`, the slot of the `CallEndpoint` input. |
| Ciphertext / token **output** | The request sent to the destination. Job records show `<encrypted with KEY>` / `<tokenized with KEY>`. |
| Decrypt / detokenize **output** (plaintext) | `CallEndpoint` memory and the request sent. Removed from the response, the operation receipt and every error message (including transport errors that quote the URL) before they leave the activity, unless the step sets `persistDecrypted: true`. Job records show `<decrypted with KEY>`. |

**Idempotency and retries.** The workflow's request carries markers, so on
its own a changed protected value (a corrected source field) would look
like the same request. The activity therefore derives the idempotency key
it sends, and the operation ledger's payload digest, from the rendered key
plus an HMAC of each protected value (the input for encrypt/tokenize, the
result for decrypt/detokenize) under the data key's lookup key. An
unchanged value replays its receipt; a changed value is a new intent
(ADR 0003). The HMAC is keyed and mixed with the per-row key, so the
idempotency header reveals nothing about a low-entropy value and equal
values in different rows are not linkable.

**Formats.**

- Ciphertext: `mpenc1:<keyVersion>:<base64url(nonce 12B || ct || tag 16B)>`,
  AES-256-GCM with additional data `mpenc1:<keyRef>:<keyVersion>`, so a
  ciphertext opens only under the key and version it names. Strings are
  encrypted as their UTF-8 bytes, other JSON values as their JSON text;
  decrypt returns text. `null` stays `null`.
- Token: `tok1_` + 26 lowercase base32 characters (128 random bits). It
  carries no information about the value or the key. The vault
  (`crypto_tokens`) keys rows by `HMAC-SHA256(lookup key, plaintext)`, so a
  plaintext always gets the same token for a key, and stores the plaintext
  sealed with the DEK version current when the token was issued. The lookup
  key is per data key and does not change on rotation, so tokens survive
  rotation. Concurrent first tokenizations of one value converge on one
  row.

**Key lifecycle** (`/crypto-keys`, admin; editors read): create (version
1), rotate (a new current version; every earlier version is kept so older
ciphertexts and vault rows still decrypt), revoke (every `$crypto` use
fails before sending, `CryptoKeyUnavailable`, non-retryable; material is
kept, there is no un-revoke in P0). Every change is audited as
`crypto_key` create / rotate / revoke with name, label and version only.
A master-key change must re-wrap `crypto_key_versions.ciphertext` and
`crypto_keys.lookup_ciphertext` along with the secrets;
`migration-admin rotate-secrets` does all three.

**Preview and dry-run** never run crypto: values show as labelled
placeholders (`<encrypted with pii-field-key>`), and pipeline steps before
a Protect step still run and trace. Running crypto in the preview would put
decrypted sample values on screen and needs key access from the preview
path; we chose not to.

**Known P0 limits.**

- `job_rows.row_json` keeps the source record as read (retries re-render
  from it), so a field that a template encrypts is still stored there in
  the clear, as it is in the uploaded file. It never holds a *decrypted*
  value. Protecting source fields at rest is P1.
- Values shorter than four characters are scrubbed only where they are a
  whole JSON value, not inside longer text, so short decrypted values are
  not over-redacted from unrelated text.
- Keys are platform-held (wrapped by the master key). External KMS / HSM
  (AWS KMS, GCP KMS, Azure Key Vault, Vault transit) and dual control are
  not built.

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

- Destination URLs may be `http` or `https`; use `https`. OAuth2 token
  URLs must be `https` (`http` only with `ALLOW_PRIVATE_DESTINATIONS`).
- Private and internal addresses (loopback, RFC1918, link-local including
  cloud metadata, CGNAT, unique-local IPv6) are refused when the
  orchestrator dials, on the *resolved* IP of every connection and
  redirect (at most 5), which also defeats DNS rebinding
  (`internal/security/ssrf.go`). The only switch is
  `ALLOW_PRIVATE_DESTINATIONS=true` on the orchestrator, for development.
- Static request headers are allowed; values are template-rendered but not
  arbitrary code.

## Transport

- API serves TLS in production (ingress-managed certs).
- HTTP headers set by the API middleware (`middleware/security_headers.rs`):
  - `Strict-Transport-Security: max-age=63072000; includeSubDomains; preload`
  - `Content-Security-Policy: default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'self'`
  - `X-Content-Type-Options: nosniff`
  - `Referrer-Policy: strict-origin-when-cross-origin`
  - `Permissions-Policy: geolocation=(), camera=(), microphone=()`
- CSRF: mutating endpoints require a bearer token, not cookies, which
  sidesteps CSRF; the `/api/files` browser-proxy endpoint
  is same-origin-only.
- NetworkPolicies restrict which pods can talk to Postgres/Redis/Temporal.

## Audit log

Mutating API calls write to `audit_log` (shown as **Activity**): `org_id`,
`ts`, `actor` and the actor's name, email and role, `ip`, `entity`,
`entity_id`, `action`, `before_json` / `after_json`, a readable `summary`
and `changes`, and the hash chain (`seq`, `prev_hash`, `hash`). The chain
is per organization and tamper-evident: `GET /activity/verify` or
`migration-admin audit-verify --org <id>` re-checks it.

Retention: `AUDIT_RETENTION_DAYS` (default 2555, seven years); nothing is
removed automatically. `migration-admin audit-prune --org <id> [--days n]`
removes older entries and records that it did. Export:
`GET /activity/export.csv` (Activity → Export CSV).

## Secure defaults checklist

- `create-user` does not check password strength, and `scripts/seed.sh`
  creates `admin@example.com` / `admin123` for demos: set a strong password
  for every real account.
- Compose and the chart ship development MinIO credentials
  (`minio` / `minio123`); change them (`minio.auth.*`) before production.
- The chart does not configure TLS to Temporal; the bundled Temporal is
  reached inside the cluster network (NetworkPolicy).
- The API, license server, orchestrator and transform worker images run as
  `uid=10001`; the MCP server image runs as `node`. The web image runs as
  root in its container; the chart's `securityContext` (`runAsNonRoot`,
  `runAsUser: 10001`, `readOnlyRootFilesystem`) applies to the API,
  orchestrator and transform worker.
- No `:latest` tags in compose or the chart; images are tagged. They are
  not signed.
