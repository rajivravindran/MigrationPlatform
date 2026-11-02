# URL templating

The destination URL, query string, and HTTP headers can all be templated
per-row using the same value-expression grammar as the JSON payload mapping.
This lets a single rule template fan out to row-specific endpoints without
writing custom Python.

> Path/query/header values are rendered **deterministically** in the workflow
> before the HTTP activity runs. The fully-rendered URL is included in the
> idempotency key, so retries always reach the same target.

## Grammar

A `valueExpr` is one of:

| Form                       | Meaning                                          |
| -------------------------- | ------------------------------------------------ |
| `"some-string"`            | Literal string used as-is.                       |
| `{ "$from": "fieldName" }` | Pulled from the (preprocessed) row field.        |
| `{ "$literal": "abc" }`    | Explicit literal — handy when a string would otherwise be ambiguous. |

`pathParams` and `headers` accept a single `valueExpr` per key.
`queryParams` additionally accepts an array of `valueExpr` to repeat the same
key (`?tag=a&tag=b`).

## Destination shape

```jsonc
{
  "destination": {
    "type": "http",
    "method": "GET",
    "url": "https://api.example.com/v1/users/{userId}/orders",
    "pathParams": {
      "userId": { "$from": "id" }
    },
    "queryParams": {
      "region": { "$from": "country" },
      "since":  { "$literal": "2024-01-01" },
      "tag":    [{ "$from": "tag1" }, { "$from": "tag2" }, "static"]
    },
    "headers": {
      "X-Tenant-Id": { "$from": "tenant" },
      "X-Trace":     "static-value"
    }
  }
}
```

For a row `{"id":"u1","country":"usa","tenant":"acme","tag1":"a","tag2":"b"}`
the orchestrator calls:

```
GET https://api.example.com/v1/users/u1/orders?region=usa&since=2024-01-01&tag=a&tag=b&tag=static
X-Tenant-Id: acme
X-Trace: static-value
```

## Rendering rules

- **Path params** use `url.PathEscape` (RFC 3986 path segment) — slashes are
  escaped. Use multiple placeholders if you need to span path segments.
- **Query params** use Go's `url.Values.Encode` (`application/x-www-form-urlencoded`).
- **Outer key order** for path/query is sorted to keep the rendered URL —
  and therefore the idempotency key — stable across runs.
- **Missing `$from`**:
  - In `pathParams` → row is **failed deterministically** (no retry,
    `last_error: pathParam "X" has no value in row`).
  - In `queryParams` and `headers` → that single value is **omitted**.
- **Unresolved `{placeholder}`** left in the URL after substitution → row is
  failed deterministically.
- **Coercion**: non-string row values are stringified with Go's `fmt.Sprint`
  (numbers and booleans render as you'd expect).

## `$crypto` values (BL-005)

A value can be protected with an organization **data key** (Settings → Data
keys, [API](api.md#data-keys-bl-005)). The key is named, never embedded:

```jsonc
{ "$crypto": { "op": "encrypt",    "keyRef": "pii-field-key", "alg": "aes-gcm", "$from": "aadhaar" } }
{ "$crypto": { "op": "tokenize",   "keyRef": "mrn-vault", "format": "token", "$from": "mrn" } }
{ "$crypto": { "op": "decrypt",    "keyRef": "partner-wrap", "$fromResponse": "stepA", "path": "$.encryptedId" } }
{ "$crypto": { "op": "detokenize", "keyRef": "mrn-vault", "$fromResponse": "stepA", "path": "$.mrnToken", "persistDecrypted": false } }
```

| Key | Meaning |
| --- | ------- |
| `op` | `encrypt`, `decrypt`, `tokenize` or `detokenize`. |
| `keyRef` | Data key name (`^[A-Za-z0-9_.-]{1,128}$`). |
| `alg` | Optional; `aes-gcm` is the only value. |
| `format` | Optional; `token` is the only value. |
| `persistDecrypted` | `decrypt` / `detokenize` only. Default `false`: the decrypted value is removed from the recorded response, receipt and errors. `true` keeps the destination's response as it came (it may echo the value). |
| `$from` | Input: a source field. |
| `$fromResponse` + `path` | Input: a JSONPath into an earlier step's response. |

**Where.** A standalone `$crypto` value works in the payload and in
`pathParams`, `queryParams` and `headers`. In a field pipeline it is a step
without an input, and it must be the **last** step:

```json
"mrn": {"$from": "mrn", "$steps": [
  {"fn": "builtin.trim"},
  {"$crypto": {"op": "tokenize", "keyRef": "mrn-vault"}}
]}
```

It is refused in `delivery.lookup` and `reconciliation.verify`, which are
sent without the crypto tier.

**Rendering rules.**

- The value is computed only inside the orchestrator's `CallEndpoint`
  activity when the call is sent; the workflow carries a marker and the
  key name, never the key or a decrypted value. Path values are
  path-escaped and query values query-escaped after the result is known.
- A `$from` input that is missing gives `null` in the payload; in a path
  parameter the row fails, in a query parameter or header the value is
  omitted (as for `$from`).
- Encrypt sends `mpenc1:<version>:<base64url>`; tokenize sends
  `tok1_<26 base32 chars>`, the same token for the same value and key.
  Non-text values are protected as their JSON text; decrypt and detokenize
  return text.
- Preview, dry-run and job records show `<encrypted with KEY>`,
  `<tokenized with KEY>`, `<decrypted with KEY>` or `<detokenized with KEY>`
  instead of the value. Crypto never runs in a preview.
- A source value containing the reserved text `__mpcrypto_` fails the row.
- The idempotency key sent (and the ledger's payload digest) includes a
  keyed fingerprint of each protected value: retrying the same value
  replays, a corrected value is a new intent.

The acceptance chain: step 1 sends an encrypted column, step 2 decrypts an
id from step 1's response into its path.

```json
"steps": [
  {"name": "register",
   "mapping": {"payload": {"aadhaar": {"$crypto": {"op": "encrypt", "keyRef": "pii-field-key", "$from": "aadhaar"}}}},
   "destination": {"type": "http", "method": "POST", "url": "https://registry.example.com/v1/patients"}},
  {"name": "link",
   "mapping": {"payload": {"ok": {"$literal": "1"}}},
   "destination": {"type": "http", "method": "PUT", "url": "https://partner.example.com/v1/accounts/{accountId}",
     "pathParams": {"accountId": {"$crypto": {"op": "decrypt", "keyRef": "partner-wrap",
                                              "$fromResponse": "register", "path": "$.encryptedId"}}}}}
]
```

Fixture: `packages/rule-schema/fixtures/golden_crypto.json`. Renderer:
`apps/orchestrator-go/internal/template/crypto.go`; activity:
`apps/orchestrator-go/internal/activities/crypto.go`.

## Backwards compatibility

- Pre-existing templates with no `pathParams` / `queryParams` / `headers` keep
  working unchanged.
- The previous `headers: {string -> string}` shape is still valid: a bare
  string is a valid `valueExpr`.

## UI

The Designer (`/templates/{id}`) gains three buttons next to **+ Payload key**:

- **+ Path param** — creates a node labelled `{name}`. Drag a source field
  onto it to bind.
- **+ Query param** — creates a node labelled `?name`. Multiple incoming edges
  produce repeated query keys.
- **+ Header** — creates a node for the header name. Bind a source field for
  per-row values, or leave unbound to keep an existing literal value from the
  template JSON.

The live JSON preview on the right reflects the assembled `destination`
object.

## Schema reference

The canonical JSON Schema is at
`packages/rule-schema/schema/rule-template.schema.json`; the matching Zod
types live in `packages/rule-schema/src/index.ts`. The Go renderer is
`apps/orchestrator-go/internal/template/destination.go` and is exhaustively
unit-tested in `destination_test.go`.
