# Input file sampling

The Designer UI lets you upload a sample input file and have the column palette
auto-derived. Sampling runs **server-side** so the browser never has to load a
multi-gigabyte file.

## Endpoint

```
POST /files/sample
Authorization: Bearer <jwt>
Content-Type:  application/json

{
  "bucket":     "migration",          // optional; defaults to the configured upload bucket
  "key":        "uploads/ab/abcd...", // required; key returned by POST /files
  "format":     "csv",                // optional; sniffed from key suffix when omitted
  "rows":       25,                   // optional; clamped to [1, 200], default 25
  "record_tag": "record"              // XML only; element name that delimits one row
}
```

`format` accepts `csv`, `json`, `ndjson` (alias `jsonl`), or `xml`. When omitted
we fall back to the file extension (`.csv|.tsv` -> csv, `.json` -> json,
`.ndjson|.jsonl` -> ndjson, `.xml` -> xml). Pass it explicitly for files with
exotic suffixes.

### Response

```json
{
  "format":     "csv",
  "row_count":  25,
  "truncated":  false,
  "bytes_read": 4137,
  "columns": [
    { "name": "id",     "type": "integer",  "nullable": false },
    { "name": "email",  "type": "string",   "nullable": true  },
    { "name": "joined", "type": "datetime", "nullable": false }
  ],
  "rows": [
    { "id": 1, "email": "ada@example.com", "joined": "2024-01-01" },
    ...
  ],
  "source": { "bucket": "migration", "key": "uploads/ab/abcd..." }
}
```

* `columns[].type` is one of `string | integer | number | boolean | datetime`.
* `nullable` is `true` if at least one sampled value for that column was empty.
* `truncated` is `true` when the source file was larger than the 8 MiB sample
  window or had more than `rows` records. The schema is still trustworthy --
  it's inferred from whatever fit -- but the user should be warned that columns
  appearing only later in the file won't be present.

### Errors

| Status | Code                | When                                           |
| ------ | ------------------- | ---------------------------------------------- |
| 400    | `bad_request`       | missing `key`, unknown `format`, etc.          |
| 401    | `unauthorized`      | no/invalid JWT                                 |
| 403    | `forbidden`         | role lacks read access                         |
| 422    | `validation_failed` | file is empty or structurally invalid          |
| 502    | `external_error`    | object storage (MinIO/S3) read failed          |

## Limits

| Knob                 | Default | Hard ceiling |
| -------------------- | ------- | ------------ |
| Rows returned        | 25      | 200          |
| Bytes read from S3   | 8 MiB   | 8 MiB        |

We deliberately keep these tight: the goal is "give me a column palette in
under a second", not "load the whole file".

## Type inference rules

Inference is intentionally strict and deterministic -- a single non-conforming
value collapses a column to `string`. This keeps the user safe from the
classic CSV pitfall ("the first 25 rows look like ints, the 26th is `N/A`,
now everything is broken").

| Inferred type | Rule                                                           |
| ------------- | -------------------------------------------------------------- |
| `string`      | any value is an identifier: a leading `+` (`+351912345678`), a leading zero on more than one digit (`007`, `0912345678`) or ten or more digits (DEF-007) |
| `boolean`     | every value matches `true|false|0|1` (case-insensitive)        |
| `integer`     | every value parses as `i64`                                    |
| `number`      | every value parses as `f64` (and at least one isn't an int)    |
| `datetime`    | every value parses as RFC3339 or `YYYY-MM-DD`                  |
| `string`      | anything else                                                  |

`yes/no/y/n/t/f` are **not** treated as booleans -- real CSVs use them as
free-text flags too often for that to be safe. The identifier rule applies
to CSV and XML, where every value is text; a JSON column whose values are
typed numbers (`"adults": 2`) is never an identifier. The designer shows
the inferred type as a guess and lets the user change it.

## XML specifics

The XML sampler mirrors the orchestrator's XML connector
(`apps/orchestrator-go/internal/connectors/xml.go`) so the columns you see in
the Designer match exactly what the connector will emit at run time:

* Each `<recordTag>` element is one row.
* Element children appear under their tag name; if a child has only text
  content, the value is hoisted to a string.
* Attributes appear under `@name` keys.
* Repeated children collapse to the *first* occurrence in the preview (and the
  column type is held at `string`) so the dry-run table stays flat.

Pass a custom `record_tag` to override the default of `record`.

## Designer flow

In the Designer (`/templates/[id]`), click **Sample input file** in the
toolbar. The browser:

1. Uploads the file to MinIO via `POST /files` (existing endpoint).
2. Calls `POST /files/sample` with the returned `{bucket, key}`.
3. If you already have source fields on the canvas, prompts you to confirm
   "replace N existing source fields with M columns from `<filename>`?".
4. Drops any mapping edges that pointed at fields that are no longer present.
5. Pre-fills the **Preview** sample rows with the first 5 sampled rows so you
   can immediately hit **Run preview** and see real, file-shaped output.
6. Shows a small badge above the canvas reporting the file name, row count,
   and whether the sample was truncated.

Sampling never mutates the saved template -- it just stages columns and
preview rows in the editor. You still have to click **Save version**.

## Preview (dry run)

`POST /dry-run` (API reference: [`api.md`](./api.md#post-dry-run)) renders up
to 20 rows through the same code a job uses, by running the orchestrator's
`PreviewWorkflow` through the internal bridge:

1. Preprocess steps run on the Python transform worker (`transforms` queue,
   activity `preview_preprocess_batch`) with the job's sandbox and limits
   (`SANDBOX_TIMEOUT_S`, `SANDBOX_CPU_SECONDS`, `SANDBOX_MEMORY_BYTES`,
   output cap; see [`security.md`](./security.md#python-sandbox-py)).
2. Each step renders with the orchestrator's renderer (`$from`, `$literal`,
   `$fromResponse`, URL/path/query/header templating).
3. Remaining `$py` expressions run on the transform worker
   (`preview_render_batch`).

The preview activities differ from the job ones in one way: a failing row or
expression is reported as data (per row, per value location) instead of
failing the batch, so every problem in the sample is visible at once.

`CallEndpoint` is never executed. Instead, the response of step *S* is the
fixture supplied for *S* (`responses`, or `row_responses[i]` for one row). It
becomes readable by later steps only after *S* is rendered, as in a job.
References to a step without a fixture render as
`<placeholder: response of S at PATH>` and are listed in that step's
`placeholders`; a JSONPath that matches nothing in a supplied fixture is a
`mapping` error, exactly as a job would fail. When a step has errors and does
not `continue` on failure, later steps carry `not_reached`.

Without an orchestrator bridge (`ORCHESTRATOR_BRIDGE_URL` unset) the API
falls back to a local renderer and says so (`engine: "local-placeholder"`);
Python and responses are then placeholders. A configured bridge that cannot
run the preview returns `422` with the reason, for example
`transform worker unavailable` when nothing polls the `transforms` queue.

### Fixtures

A fixture is a named set of sample rows, step responses and optional
expected payloads saved for a template key (`template_fixtures`). The
designer can save the last preview's payloads as the expectation; running
the fixture (`POST /rule-templates/{id}/fixtures/{fid}/run`) previews the
stored version and lists every differing JSON path, so a mapping test is
repeatable across versions.

## Preflight

`POST /preflight` validates a whole uploaded file against an exact template
version and records the result in `preflight_runs`. It runs as the
orchestrator's `PreflightWorkflow` (task queue `migration`) and never calls a
destination:

1. **Structural scan** (`PreflightScan` activity) streams every record once
   with the same parser settings as the ingest connector, after the same
   organization/source authorization as a job. CSV parsing continues past
   bad quoting so all parse errors are listed; JSON and XML stop at a fatal
   error. Checks: parse errors, header/columns, ragged CSV rows, required
   fields (`source.options.required`), declared types (the strict rules
   above).
2. **Evaluation** reads rows with the job's own `Ingest` activity (pinned to
   the scanned object version), then preprocessing, rendering and `$py` as in
   a preview, with the fixture's responses if `fixture_id` is given.
   Evaluation stops at the first parse error, because a job stops reading
   there, and at `evaluate_rows` when set.

The run continues as new to keep workflow history bounded, writes progress
to `preflight_runs.summary` every few batches and the final summary at the
end. If the workflow fails, `status` is `failed` with `last_error`.

### Summary

| Field | Meaning |
| ----- | ------- |
| `verdict` | `passed`, `warnings` (warnings only) or `failed` (any error) |
| `records` | Data records read by the scan, including unparseable ones |
| `parse_errors`, `parse_stopped` | Parse errors; whether the scan could not continue |
| `ingest_stops_at_row` | First record a job could not read (0: reads to the end) |
| `rows_with_errors` | Records with a structural error |
| `evaluated`, `evaluated_with_errors` | Rows evaluated; how many produced an error |
| `errors`, `warnings`, `issue_counts` | Exact counts, by issue kind |
| `issues`, `issues_truncated` | First 500 issues: `kind`, `severity`, `row` (1-based record, 0 for file-level), `line` (CSV/XML), `field`, `step`, `message` |
| `columns` | `declared`, `present`, `missing`, `extra` |
| `source_version` | Object ETag the scan read |
| `coverage` | `structural`, `evaluation` and `unvalidated` (what this preflight did not check) |

Issue kinds: `parse_error`, `missing_column` (error when the mapping reads
it or it is required, warning when only declared), `extra_column` (warning),
`ragged_row`, `required_empty`, `type_mismatch`, `preprocess_error`,
`python_error`, `mapping_error`, `destination_error` (URL/header could not be
built), `ingest_stopped`, `empty_source` (warning).

`coverage.unvalidated` always states that destination acceptance (server
validation, duplicate keys, quotas, auth) is not checked, and adds limits
such as an evaluation row limit, records after the first parse error,
response placeholders and unrendered delivery lookups. A passed preflight is
therefore not a guarantee that the destination accepts every row.

Preflight is bound to a template **version** row (versions are immutable)
and a registered source; a changed file is a new source, and a changed
template is a new version, so neither silently inherits an old result.

The scan reads JSON as a top-level array or JSON Lines, and applies the
template's file options (`delimiter`, `header`, `recordTag`), exactly like
the job's connector.

Limitations: only uploaded csv/json/xml files (not connectors); JSON Lines
records have no line numbers; a preflight whose worker is lost stays
`running` (no reconciler yet).
