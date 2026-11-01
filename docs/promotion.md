# Promotion between installations (P3)

Status: **implemented-unverified**. Route-level tests pass against real Postgres (separate databases per installation); no promotion has run through GitHub or between deployed installations yet.

Development, UAT and Production are separate installations. They exchange approved definitions as **release bundles**: immutable, digest-addressed JSON files that GitHub stores and CI validates. A bundle carries definitions only. It never carries credentials, customer data, responses or execution state.

```
Dev (export) ──PR──▶ GitHub CI (verify, publish artifact) ──file──▶ UAT (import → approve → activate → test)
                                                             └────▶ Prod (import → second-admin approval citing UAT evidence → activate)
```

## Installation identity

| Setting | Values | Effect |
|---|---|---|
| `INSTALLATION_ENVIRONMENT` | `development`, `uat`, `production` | Recorded in the database at first start (a new installation with no value is recorded as `development`); after that the recorded environment is authoritative, an unset value keeps it and a different value stops the API (see `GET /installation`). Release rules use the recorded environment: UAT and Production require an admin approval before a release is activated, and Production also requires the approver to differ from the importer and to cite UAT evidence. |
| `INSTALLATION_ID` | any name (default `local`) | Recorded as provenance in exported bundles and import results. |

The environment comes from installation configuration, never from the bundle. `GET /releases/installation` reports it.

## Bundle format v1

Schema: [`packages/rule-schema/schema/release-bundle.schema.json`](../packages/rule-schema/schema/release-bundle.schema.json). Code: `apps/api/src/releases/bundle.rs`.

```json
{
  "format": "migration-platform/release-bundle",
  "formatVersion": 1,
  "digest": "sha256:<hex>",
  "content": {
    "runtime": {"api": "0.1.0", "transformRuntime": "python-restricted/1"},
    "schemas": [{"name": "rule-template", "sha256": "sha256:…"}],
    "templates": [{"key": "rt_contacts", "name": "Contacts", "definition": {…}, "bindings": {"connector": null}, "sha256": "sha256:…"}],
    "plans": [{"key": "plan_…", "name": "Wave 1", "description": null, "steps": [{"key": "contacts", "dependsOn": [], "template": "rt_contacts", "filePattern": "contacts_*.csv", "completionRule": "strict", "maxFailedPct": null, "label": null, "position": null}], "sha256": "sha256:…"}],
    "transforms": [{"template": "rt_contacts", "pointer": "/mapping/payload/upper/$py", "language": "python", "sha256": "sha256:…"}],
    "fixtures": [{"template": "rt_contacts", "name": "two contacts", "synthetic": true, "rows": [{…}], "expected": [{…}], "sha256": "sha256:…"}],
    "dependencies": [{"plan": "plan_…", "step": "contacts", "template": "rt_contacts", "templateSha256": "sha256:…"}],
    "bindings": {"secrets": ["crm.key"], "connectors": [], "destinations": ["crm"]},
    "capabilities": ["auth:bearer", "delivery:idempotent", "plans", "source:csv", "transform:python"]
  },
  "provenance": {"label": "wave 1", "author": "dev@example.com", "commit": "abc1234", "sourceEnvironment": "development", "sourceInstallation": "dev-1", "templateVersions": {"rt_contacts": 3}, "planVersions": {"plan_…": 2}}
}
```

| Part | Meaning |
|---|---|
| `digest` | SHA-256 of the **canonical JSON** of `content`: object keys sorted bytewise at every level, no whitespace, serde_json number/string encoding. This is the release identity. |
| `content.templates` | Latest **published** version of each selected template, with installation-local identifiers replaced by logical references (below). Local version numbers are not part of the identity. |
| `content.plans` | Latest published version of each selected plan (steps, dependencies, completion rules, canvas positions). Templates a plan uses are included automatically. |
| `content.transforms` | Index of every Python transformation (`$py` expressions and preprocess `code`) with the SHA-256 of its code. The code itself is inside the template definition. |
| `content.fixtures` | **Synthetic** test rows supplied at export (never taken from jobs). Optional `expected` first-step payloads. Limits: 50 fixtures, 200 rows each, 1 MiB in total. |
| `content.dependencies` | Plan step → template, pinned to the template's checksum. |
| `content.schemas`, `runtime` | Rule-template schema checksum, API version and transformation runtime the definitions were built for. |
| `content.bindings` | Logical names the target must resolve. |
| `content.capabilities` | What the content needs (source types, auth types, delivery modes, Python, multi-step, plans, export columns). |
| `provenance` | Claims about origin. **Not covered by the digest**: two exports of the same definitions by different people have the same digest. The importer records its own commit, user and time. |
| `sha256` (items) | Checksum of each item without its own `sha256` field. |

Export is deterministic: items are sorted by key, dependency lists are sorted, and nothing time-dependent is inside `content`. The same definitions, fixtures and bindings always produce the same digest; exporting an activated release again from UAT reproduces the Development digest (tested).

### Logical references

| Local identifier | In the bundle | Resolved on import/activation |
|---|---|---|
| Destination base URL (`destination.url`, `delivery.lookup.url`, per step) | `binding://<name>/rest/of/path` | `release_bindings` row of kind `destination` (required). Export fails when a destination URL matches no destination binding. |
| `auth.secretRef` (local secret name) | logical secret name (a `secret` binding maps local → logical; default same name) | `secret` binding or same name; must be an active destination secret. |
| `source.connectorId` (numeric id) | removed; `bindings.connector` = logical connector name | `connector` binding or same-named connector → its local id. |
| Template / plan row ids, version numbers, user ids | not included (versions appear only in `provenance`) | new local versions on activation |

Bindings are per installation and managed by admins (Releases → Bindings, or `PUT /release-bindings/{kind}/{name}`).

### What is never in a bundle

Secret values, connector configuration, job rows, payloads, responses, results, schedules, sources, execution history and installation-local ids. Export enforces this by construction (it reads only published definitions and caller-supplied fixtures) and by three checks: literal credential headers (`Authorization`, `Cookie`, `X-Api-Key`, names containing token/secret/password) and secret-looking `source.options` keys are refused; strings that look like private keys or cloud/API tokens are refused; and the serialized bundle is compared against every decrypted secret value of the organization (values of 6+ characters, raw and JSON-escaped) — a match fails the export. Fixtures are labelled synthetic; the platform cannot prove a human did not paste real records, so reviewers must check fixtures in the pull request.

## Verification

`verify_bundle` (used by import, activation, `POST /releases/verify` and the offline CLI) checks, in order: `format`, supported `formatVersion` (else *incompatible bundle format version*), JSON Schema, the content digest (*digest mismatch … the bundle was modified after export*), every item checksum, transform checksums against the code in the definitions, that definitions use only logical URLs and no `connectorId`, credential heuristics, template validity against this build's rule schema and runtime rules (with placeholder bindings), plan validity (unique steps, known dependencies, no cycles, templates present in the bundle), dependency checksums, fixture tests, that declared `bindings` and `capabilities` equal what the content requires, and compatibility: same API major version (same minor while 0.x), same transformation runtime, and every capability supported here. A different rule-schema checksum is a warning, because definitions are re-validated against the local schema.

Fixture tests: each row must supply every field the mapping or destination reads via `$from`; rows may only use fields the template's `source.schema` declares (when declared); when `expected` is present, the first step's payload rendered from each row must match for every key computed without `$py` or `$fromResponse`.

## Import, approval, activation

| Step | Who | What happens |
|---|---|---|
| Import (`POST /releases/import`, `migration-admin release-import`) | admin | Full verification, then local binding resolution: every missing destination binding, secret or connector is listed in one 422. Every template is resolved and validated against this installation. Only then is the bundle stored in `releases` with provenance (bundle author, commit — request value or bundle claim —, source environment/installation, importing user, time, verification report, resolved binding names). Status `pending_approval` in UAT/Prod, `ready` in Development. Re-importing a stored digest returns the existing release (`already_imported: true`) and changes nothing. Rejected imports are written to `audit_log` (`import_rejected`) with the reasons. Nothing is usable yet. |
| Approve / reject (`POST /releases/{id}/approve`, `/reject`) | admin | Appends to `release_approvals` (append-only, enforced by trigger) with digest, environment, approver, note and evidence. Production: approver ≠ importer, and `evidence` (the UAT release/executions that validated this digest) is required. Rejection needs a reason, can withdraw an approval, and blocks activation. |
| Activate (`POST /releases/{id}/activate`) | admin | Requires `approved` (or `ready` in Development) **and** a latest approval record of `approved` when the installation requires approval. Re-verifies the stored bundle and re-resolves bindings (a revoked secret or deleted binding fails with 422). For each template, the latest published version of its key is reused when identical; otherwise a new published version is inserted (`rule_templates.release_id` records the release); either way that version becomes the template's active version (DEF-016). Plans likewise (`plans.release_id`). Recorded in `release_activations` with the local ids/versions. |
| Revert | admin | Activate an earlier release again. Its definitions become the latest published versions for future executions. Existing and running executions keep the versions they pinned; data already written to destinations is **not** rolled back. |

`releases.bundle_json`, `digest`, `org_id`, `imported_by` and `imported_at` cannot be updated (trigger). Executions continue to select "latest published version of a key", so activation is what changes future executions; no execution path reads a bundle directly.

## GitHub flow

1. Development: designer publishes templates/plans and exports — Releases → Export (downloads `sha256-<hex>.json`) or `migration-admin release-export --org 1 --actor dev@example.com --plan plan_… --fixtures fixtures.json --label "wave 1" --commit $(git rev-parse --short HEAD) --out-dir releases/bundles`.
2. Open a pull request adding `releases/bundles/sha256-<hex>.json`. The platform does not call GitHub; installation-managed, least-privilege GitHub credentials for automated proposals are not built.
3. `.github/workflows/release-bundle.yml` on the PR: runs the bundle unit tests, builds `migration-admin`, refuses modification/deletion/rename of bundles already on the base branch, and runs `migration-admin release-verify --file … --digest-addressed` (file name must equal the content digest) for each added bundle, uploading the JSON verification reports.
4. On merge to `main`: re-verifies, writes `sha256sum`, creates a build-provenance attestation for the bundle file and uploads `release-sha256-<hex>` (bundle + verification report) as the immutable artifact. A tag or branch alone is not release identity; the digest is.
5. UAT: admin configures bindings and destination secrets, imports the exact file, a second person or the same admin approves, activates, and runs test executions — the evidence for Production.
6. Production: import the same file (same digest), a different admin approves citing the UAT evidence, then activate. Production checks bindings and dependencies independently and creates new executions; UAT completion is not inherited.

## CLI

```
migration-admin release-verify --file <bundle.json> [--json] [--digest-addressed]   # offline, no env/DB
migration-admin release-export --org <id> --actor <email> [--template <key>]... [--plan <key>]...
                               [--all] [--fixtures <file>] [--label ..] [--commit ..] (--out <file> | --out-dir <dir>)
migration-admin release-import --org <id> --actor <admin email> --file <bundle.json> [--commit <sha>]
```

Approval and activation have no CLI command on purpose: they stay behind the API's role checks and audit.

## Failure semantics

| Situation | Result |
|---|---|
| Bundle edited after export | 422 `digest mismatch` (or item/transform checksum), nothing stored, audited |
| Unknown format version, API major/minor, transform runtime or capability | 422 naming the incompatibility |
| Missing destination binding / secret / connector | 422 listing every missing binding; nothing stored |
| Same digest imported again | 200, `already_imported: true`, no change |
| Activation without approval in UAT/Prod | 409 |
| Approval by a non-admin | 403; editors may export and verify, not import or approve |
| Production approval by the importer, or without evidence | 409 / 400 |
| Binding or secret removed after import | activation fails 422; nothing materialized |
| Destination URL without binding at export | 422 naming the URL |

## Not yet

- No GitHub API integration in the product (proposing a PR or fetching an artifact from an installation); the bundle file is moved by people or external automation. The workflow file has not run on GitHub.
- No persistent fixture store: fixtures are supplied at export time (CI keeps them alongside the bundle in the PR).
- CI fixture tests check field coverage and static payload rendering; they do not execute `$py` transformations in the sandbox or call destinations.
- No version comparison/diff view between releases.
- Approval is per installation with a single approving admin (two in Production, counting the importer). Richer approval policy (quorum, named approvers, expiry) is not built.
- The interface does not yet show which release supplied each template version on the template pages (the column `rule_templates.release_id` exists).
- Not exercised end to end between deployed installations; status remains implemented-unverified.
