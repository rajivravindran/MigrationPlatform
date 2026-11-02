# Connectors

Connectors decouple the orchestrator from source specifics. They all
implement the Go interface:

```go
type SourceConnector interface {
    Open(ctx context.Context, ref SourceRef, offset Offset) (Iter, error)
}
type Iter interface {
    Next(ctx context.Context) (Row, Offset, bool, error)
    Close() error
}
```

The platform ships six first-class implementations.

## CSV

- Streams rows without buffering the whole file.
- Configurable delimiter, quote char, header toggle.
- Resume: byte-offset + record index; partial uploads continue from the
  last flushed boundary.

`source_ref` (upload, as returned by `POST /files`; see `docs/api.md`):
```json
{ "source_id": 17 }
```

`rule_template.source`:
```json
{ "type":"csv",
  "schema":[{ "name":"email","type":"string"}, ...],
  "options": { "header": true, "delimiter": "," } }
```

## JSON

- Accepts a top-level JSON **array**; anything else errors with
  `connector.json.expected_array`.
- Row numbering is array index.
- Resume: array index.

## XML

- Streaming record parser via `encoding/xml`; user specifies the record
  element name in `options.record_tag` (e.g. `"Order"`).
- Attributes are exposed as `@attr_name`; inner text lives under the
  element's tag.
- Resume: record index.

## Salesforce

- OAuth2 client-credentials flow; the client secret is stored encrypted on
  the connector (AES-GCM) and loaded by the `Ingest` activity, never passed
  through workflow input.
- Every query runs as a Bulk API 2.0 query job, read in 2,000-record result
  pages and resumable mid-page (see Offsets below).
- Incremental mode: `cursorField` and `cursor` add `cursorField >= cursor`
  to the SOQL. The cursor is not advanced automatically.
- Rate limiting: not implemented. API-limit errors fail the `Ingest`
  activity and are retried by its Temporal retry policy.

Config:
```json
{
  "instance_url": "https://acme.my.salesforce.com",
  "client_id": "<consumer-key>",
  "username": "svc@acme.com",
  "soql": "SELECT Id, Email, Country, Amount FROM Account WHERE SystemModstamp > {{ cursor }}",
  "cursor_field": "SystemModstamp"
}
```

Bootstrap: create the connector (`POST /connectors` or the UI) with the
config above and the client secret as `secret`; it is encrypted with the
master key. There is no interactive OAuth sign-in:
`GET /connectors/salesforce/oauth/callback` is a placeholder that only logs
the redirect.

## Watched prefix (MinIO/S3)

- Lists a bucket prefix matching a glob (basename or full-key `path.Match`).
- Used with a **Schedule**: each fire runs `WatchPrefixWorkflow`, which starts
  **one MigrationWorkflow / job per newly seen plain file**, or **one
  BatchWorkflow / batch per archive** (`.tar.gz` / `.tgz` / `.zip` with root
  `manifest.json`). Idempotency is keyed by `key+etag`.
- Configurable sort (`lexical` or `mtime`) and glob (`*.csv`, `*`, `*.tar.gz`, …).
- Cursor: `config_json.cursor.seen` map of object key → etag.
- `prefix` must start with `orgs/{org_id}/`, in `MINIO_BUCKET` or a bucket
  listed in `WATCH_ALLOWED_BUCKETS` (ADR 0001).

Config:
```json
{
  "bucket":"migration",
  "prefix":"orgs/1/incoming/",
  "glob":"*",
  "sort":"mtime"
}
```

### Intake priority (BL-007)

Every file or package a watched prefix or SFTP path picks up gets a
priority band: **P0** (starts first), **P1** (the default) or **P2**
(starts last). The band is decided once, when the job or package is
recorded, from the first of these that applies:

1. the schedule's `priority` (see [scheduling](scheduling.md#intake-priority-and-the-admission-queue-bl-007));
2. the connector's `priority` (one band for everything it picks up);
3. the connector's `priority_rules`, first match wins;
4. the object's user metadata `priority` (`x-amz-meta-priority: P0`) or,
   failing that, an object tag `priority` (object store only; staged SFTP
   files carry no metadata);
5. otherwise **P1**.

```json
{
  "bucket":"migration",
  "prefix":"orgs/1/incoming/",
  "glob":"*",
  "sort":"mtime",
  "priority_rules":[
    { "pattern":"*.vip.csv", "priority":"P0" },
    { "pattern":"orgs/1/incoming/bulk/*", "priority":"P2" }
  ]
}
```

- `priority` and each rule's `priority` accept `"P0"`/`"P1"`/`"P2"` or
  `0`/`1`/`2`. The API rejects anything else (`400`), and rejects these
  keys on connectors that are not watched.
- A rule's `pattern` is a Go `path.Match` glob, tried against the file name
  and then the full key (the remote path for SFTP), like `glob`. At most
  100 rules.
- An unreadable metadata lookup fails the start activity, which Temporal
  retries; the file is never recorded at the default band by accident.
  A setting changed outside the API that does not parse is logged and
  ignored, and the default decides.
- The job or package records `priority`, `priority_source` (`schedule`,
  `connector`, `pattern`, `metadata`, `default`) and `priority_reason` (in
  words). Stage jobs of a package take the package's band (`package`).
  A recorded band never changes; a database trigger refuses updates.

Within one schedule fire, new files and packages start highest band first,
in `sort` order within a band. Across fires and sources, which waiting job
runs next is decided by the admission queue
([scheduling](scheduling.md#intake-priority-and-the-admission-queue-bl-007)).

### Batch archives (P2 + P4a)

Archive at the watched prefix must contain root-level `manifest.json`:

```json
{
  "version": 1,
  "batchId": "optional",
  "onStageFailure": "stop",
  "stages": [
    { "id": "customers", "file": "customers.csv", "templateKey": "customer-upsert" },
    { "id": "orders", "file": "orders.csv", "templateKey": "order-upsert" }
  ]
}
```

**Scheduling**

- If **no** stage has `dependsOn`: stages run in **array order** (sequential; P2).
- If **any** stage has `dependsOn: string[]` (stage ids): `BatchWorkflow` runs a
  **DAG** (P4a). Stages with satisfied dependencies run in parallel as child
  `MigrationWorkflow`s. Unknown deps or cycles fail validation → package is
  quarantined.

```json
{
  "version": 1,
  "onStageFailure": "continue",
  "stages": [
    { "id": "customers", "file": "customers.csv", "templateKey": "customer-upsert" },
    { "id": "products", "file": "products.csv", "templateKey": "product-upsert" },
    { "id": "orders", "file": "orders.csv", "templateKey": "order-upsert",
      "dependsOn": ["customers", "products"] }
  ]
}
```

`onStageFailure` (`stop` \| `continue`, batch default or per-stage): after a
failure, `stop` skips all not-yet-started stages; `continue` keeps scheduling
siblings whose deps still succeed (dependents of a failed stage are skipped).

`templateKey` resolves to the latest **published** template in the org.
Hard caps (env-overridable): compressed 256 MiB, uncompressed 1 GiB, 1000 entries;
path traversal / symlinks rejected. Bad packages are copied to
`{parent}/failed/yyyy/mm/dd/` and marked `quarantined`. See **Batches** UI /
`GET /batches/:id`.

**Deferred (P4b):** S3/MinIO object-created event triggers (poll-based watch remains).

- Paginated GET with a JSONPath expression to extract the records array.
- Supports cursor or page-based pagination.

Config:
```json
{
  "base_url":"https://api.example.com",
  "request": { "method":"GET", "path":"/v1/customers" },
  "pagination": { "strategy":"cursor",
                   "next_field":"$.next",
                   "query_param":"cursor" },
  "records_path":"$.data"
}
```

## Offsets + resumability

Every connector returns an `Offset` with each row. `Offset.items` is the
number of rows already delivered, which is also the absolute index of the
next row. Each `Ingest` call opens the connector at the offset recorded by
the previous batch, and the connector fast-forwards to it.

- File sources (CSV, JSON, XML) re-read the object and skip `items` rows.
- Salesforce records the Bulk query job, the result page being consumed and
  the rows already taken from it (`sf_job`, `sf_locator`, `sf_skip`). The
  query is created once. While it runs, `Ingest` reports `pending` and the
  workflow waits with durable timers.

The workflow carries the offset, the next row index, the source version and
the running totals as a typed checkpoint through continue-as-new, and it
continues as new based on history size rather than a fixed batch count. A
batch that does not start at the checkpoint, or a source whose version
changed, fails the job instead of skipping or repeating rows. See
[ADR 0002](adr/0002-ingest-checkpoint.md).

## Writing a new connector

1. Implement the interface in `apps/orchestrator-go/internal/connectors/`.
2. Add a case to the `factory.go` switch.
3. Extend `config_json` validation in the Rust API
   (`apps/api/src/routes/connectors.rs`).
4. Add a golden test under `connectors/<name>_test.go`.
5. If the UI needs a new form, extend `apps/web/app/connectors/page.tsx`.
