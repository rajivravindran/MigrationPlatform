# ADR 0009: Business-key relationships across records, stages and jobs

- Status: accepted, implemented-unverified (R10; relationship checks for R11,
  blocked records for R12). Not run on the live stack.
- Date: 2026-11-02

## Context

A billing migration creates customers, then subscriptions that must point
at the customer's new id, then invoices that point at both. Before R10 the
only way to carry an id was `$fromResponse`, which reads an earlier call of
the *same row*. A subscription row could not find the customer created by
another row, another file of the package, or an earlier job. Teams worked
around it with lookup calls against the destination or by pre-joining
files, and nothing stopped a child from being sent with a missing,
failed or unresolved parent. Rows now run in parallel chunks across workers
(DEF-009/DEF-012), so any per-row database lookup would multiply quickly.

## Decision

### 1. The business-key map

Table `business_keys` (migration `0032`), primary key
`(org_id, campaign_id, entity, business_key)`, with the confirmed
`destination_id`, receipt status and receipt, the row that holds the key
(`job_id`, `row_index`, step, attempt), the installation `environment`
(ADR 0007) and a `state`:

| state | meaning | written by |
|---|---|---|
| `pending` | the identity step of a row is being sent | ledger, in the transaction that opens the attempt |
| `confirmed` | a recorded, succeeded receipt carries the destination id | ledger, in the transaction that records the receipt |
| `failed` | the row was refused (or the receipt had no id) | ledger on a 4xx; `PersistOutcome` for other failures |
| `unresolved` | the row's effect is unknown | ledger / `PersistOutcome` |
| `blocked` | the row itself waits for its parent | `PersistOutcome` |

Scope is organization **and campaign**; the environment is the
installation's, so a database never mixes environments. Every statement
reads or writes through `jobs` (`JOIN jobs j ON j.org_id = k.org_id AND
j.campaign_id = k.campaign_id`), so a job cannot see or claim another
tenant's or campaign's keys. A foreign key `(campaign_id, org_id)` keeps a
row from naming another organization's campaign.

Only the ledger confirms. A confirmed mapping is never replaced by a claim;
a claim replaces only the row's own claim or a `failed`/`blocked` one (no
record exists for those). Another row's `pending` or `unresolved` claim is
kept, because that row's record may exist.

### 2. Declaring identity

```json
"identity": {
  "entity": "customer",
  "key": { "$from": "customer_number" },
  "step": "createCustomer",
  "idPath": "$.data.id",
  "onDuplicate": "fail"
}
```

`key` is a source field, a literal, or a list of these (a composite key,
joined with `|`); it never reads a step response or Python, so keys can be
rendered before anything is sent and batched. `step` defaults to
`reconciliation.step`, then the last step; `idPath` defaults to
`reconciliation.idPath` and is required one way or the other. A row whose
key renders empty (a missing or blank field) is migrated but not mapped:
nothing can look it up. The JSON
Schema, the API (`validate_identity`), Zod, Python and the orchestrator all
check the declaration.

### 3. Duplicate keys

When the identity step is about to be sent, the ledger reads and locks the
key and applies the policy (`decideKeyClaim`):

| key held by | `fail` (default) | `first_wins` | `latest_wins` |
|---|---|---|---|
| nobody / this row | send | send | send |
| another row, confirmed | refuse, nothing sent, row failed | skip, nothing sent, row `skipped` | send; the new record holds the key |
| another row, pending (live) | wait (retryable `BusinessKeyBusy`) | wait | send |
| another row, pending past the lease, or unresolved | refuse | refuse | send |
| another row, failed / blocked | send (take over) | send | send |

A refusal is deterministic: the message starts `duplicate business key`,
names the record that holds the key and says nothing was sent. In a
sequential template the earlier row wins; in an independent template the
row whose claim commits first wins, and the other is still refused or
reported. If a race slips through (a stale claim was taken over and the
other row confirmed meanwhile), the receipt is recorded — the record
exists — the key stays with the first record, and the row fails with
`… which is a duplicate` (reconciliation reports it `mismatched`).

`first_wins` is the setting for re-running a file into the same campaign:
records already migrated are skipped and represented by the first record.

### 4. Looking a parent up: `$lookup`

```json
{ "$lookup": { "entity": "customer", "key": { "$from": "customer_number" } } }
```

Options: `field` (`id`, default, or `receipt`), `path` (JSONPath into the
confirmed receipt, with `field: "receipt"`), `optional` (a row with no value
for the key has no parent: `null` in a body, omitted in a path, query or
header). It is a value expression everywhere `$from` is — body values,
field-pipeline inputs, path/query/header values, delivery lookups and
`reconciliation.verify` — and distinct from `$fromResponse`, which still
chains calls of one row.

Resolution is batched:

- **Chunks** (the default execution): the chunk renders the keys of every
  row it will run and reads them in one statement per 5,000 references
  (`unnest` join on the primary key). A row re-reads only a miss of the
  template's *own* entity (a hierarchy inside one file whose parent was
  confirmed earlier in the same run); other misses are not re-read.
- **Workflow path** (`$py` templates, chunks disabled): one
  `ResolveLookups` activity per ingest batch; retries read their row's
  references.

### 5. Blocked rows and stage dependencies

A child cannot be written with an absent, failed, unresolved, pending or
blocked parent. Rendering such a `$lookup` returns a blocked error; the row
gets status `blocked` (new `row_status` value), **nothing is sent**, its
error names the parent and why (`parent customer "C-7" is failed: status
422: …`), and it claims its own key `blocked` so its children report the
chain. Blocked rows count against the job like failed rows (the job and any
plan step that needs it do not succeed) and appear in the exception queue
as kind `blocked`, grouped by the parent's cause, retryable.

A blocked row is retried

- at the end of its own run: `ListResolvableBlockedRows` pages through the
  job's blocked rows, checks their parents in one lookup per page, and the
  rows whose parents are now all confirmed are retried (two passes of up to
  250 rows; each pass can unblock one more level of a hierarchy);
- by retry-all, single-row retry and bulk retry in Exceptions, which now
  include blocked rows (a blocked row sent nothing, so no confirmation is
  needed).

Stage order stays the batch/plan dependency graph's job: put parents in an
earlier stage (`dependsOn`/`requires`) so children rarely block. R10 makes
the dependency safe when the order is wrong, partial or restarted; it does
not reorder stages.

### 6. Links and reconciliation

Every `$lookup` a row resolves is recorded in `job_rows.links_json` (entity,
key, destination id used, the parent's job and row). A resumed retry merges
its links with the earlier ones by `(entity, key)`.

Reconciliation (`ReconcilePage`) reads the page's links and the business-key
map in one lookup and runs `CheckLinks`: a record that otherwise matched is
`mismatched` with basis `relationship` when a parent link no longer equals
the confirmed parent (re-pointed by `latest_wins`) or the parent is no
longer confirmed. `verify.compare[].expect` may be a `$lookup`, so a
read-back compares the parent id the destination holds with the confirmed
parent. A `first_wins` skip is `matched` with basis `relationship`; a
blocked row is `missing` (nothing sent).

## Consequences

- Templates without `identity` or `$lookup` are unchanged: no extra query,
  no new activity, no version marker. Workflows gate the new commands with
  `GetVersion("business-key-relationships")`, consulted only for templates
  that use the feature.
- The identity step adds one locked read and one upsert to the ledger's
  begin transaction, and one upsert to the finish transaction. A chunk adds
  one read for all its rows' parents.
- A key's record is identified by the identity step's receipt; a
  lookup-found receipt (ADR 0003 `lookup` mode) must carry the id at the
  same `idPath`, otherwise the key is claimed `failed` with that reason.
- Business keys are retained with the organization; deleting a campaign
  deletes its map. Retention per campaign is R16.
- Schema: migration `0032` (map, links, basis, live totals) and `0036`
  (the `blocked` row status; an enum value needs a migration of its own on
  Postgres 11, which CI's route tests use). `0036` is numbered after
  migrations reserved for parallel work; sqlx and the Go test helper apply
  by version, so the gap is harmless, but renumber at merge if needed.
- `bump_job_outcome_revision` (0027) is redefined in `0032` to count
  blocked rows; a later migration that redefines it must keep that case.

## Interaction with `$crypto` (BL-005)

- **Supported:** a field pipeline whose input is a `$lookup` and whose last
  step is `$crypto` (the slot's input is the resolved parent value, e.g. a
  ciphertext in the parent's confirmed receipt to decrypt, or the parent id
  to tokenize). A blocked parent blocks the row before any crypto slot is
  rendered.
- **Refused on save, with a specific message** (`check_lookup_crypto_nesting`
  in the API, before the schema): a standalone `$crypto` whose input is a
  `$lookup` (its input stays `$from` or `$fromResponse`; use the pipeline
  form), and a `$lookup` key built from `$crypto` (keys come from source
  fields and literals). Path, query and header values cannot hold a
  pipeline, so the designer drops protection when such a value is switched
  to a parent lookup.
- The identity step's receipt is scrubbed of decrypted values before the
  ledger records it, so the business-key map and `field: "receipt"`
  lookups never hold a decrypted value; key-conflict messages are scrubbed
  too.
- Templates with `$crypto` (BL-005) or `$steps` pipelines (DEF-017) do not
  run in row chunks; their lookups are batched per ingest batch on the
  per-row path.

## Alternatives considered

- **Look the parent up at the destination per child** (a GET by business
  key). Rejected as the primary mechanism: one extra call per child at the
  destination's rate limit, and it cannot tell "not migrated yet" from
  "failed". Remains possible with `delivery.lookup`.
- **Derive the map from `job_rows` responses at query time.** Rejected: an
  unbounded scan over every job of the campaign per chunk, and no place to
  record pending or duplicate claims atomically with the ledger.
- **Fail (not block) a row with a missing parent.** Rejected: it mixes
  "the destination refused this record" with "this record has not been
  tried", and makes reordering or a late parent permanent.
