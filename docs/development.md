# Development guide

## Prerequisites

| Tool                  | Version  | Notes                                  |
| --------------------- | -------- | -------------------------------------- |
| Docker Engine         | 24+      | Docker Desktop on macOS/Windows works. |
| Docker Compose plugin | v2.20+   | Shipped with Docker Desktop.           |
| Rust                  | 1.92     | For `apps/api`. CI pins 1.92.0 (`rustfmt`, `clippy`). |
| Go                    | 1.22+    | For `apps/orchestrator-go`. CI uses 1.22 and golangci-lint 1.61. |
| Python                | 3.12     | For `apps/transform-worker`.           |
| Node.js               | 20 LTS / 24 | `apps/web` builds on 20 (the image); its unit tests need 22.18+ (CI uses 24). |
| Make                  | any      | Top-level workflow.                    |
| k6                    | 0.49+    | Optional, for the smoke test.          |
| golangci-lint         | 1.61     | Optional locally; CI runs it. 1.61 cannot load the Go 1.24+ standard library: run it with Go 1.22 or 1.23 on `PATH` (`GOTOOLCHAIN=go1.22.12`). |

## Laptop quickstart

```bash
make up              # JWT keys, build images, start Docker Compose
make seed            # Demo org, admin user, published template
make logs s=api      # Tail one service
make down            # Stop (keeps volumes); `make nuke` also deletes volumes
```

Default credentials created by `make seed`:
- Email: `admin@example.com`
- Password: `admin123`

Visit:
- UI: http://localhost:3000
- OpenAPI (partial, hand-written): http://localhost:8080/openapi.json
- Grafana: http://localhost:3001 (anonymous admin, dev only)
- Temporal UI: http://localhost:8233
- Postgres: `localhost:55432` (`postgres` / `postgres`, database `migration`);
  Redis: `localhost:56379`; MinIO: http://localhost:9001 (`minio` / `minio123`)

## Makefile targets

```
make help
```

Main ones:

- `make up` / `down` / `nuke` / `ps` / `logs s=<service>` / `build` / `rebuild`
- `make hub-pull` / `hub-up` / `hub-push`, `make demo-pack`
- `make seed` — idempotent seed script
- `make fmt` — format Rust (`cargo fmt`), Go (`gofmt`) and Python (`ruff format`)
- `make lint` — clippy as CI runs it, golangci-lint, ruff, `next lint`
- `make test` — unit tests on the host toolchains: `test-rust`, `test-go`,
  `test-py`, `test-web`, `test-schema`, `test-mcp`
- `make test-rust-service-accounts` — the service-account route tests (Docker)
- `make smoke` — k6 smoke against the running stack (k6 installed locally;
  `ROWS`, `API`, `RULE_TEMPLATE_ID` override the defaults)
- `make harness-up` / `harness-setup` / `harness` / `harness-ci` /
  `harness-unit` — the integrity harness (`tests/harness/README.md`)

Migrations run in the compose `migrate` service on `make up`. Playwright:
`cd apps/web && npx playwright test`. The admin CLI runs inside the API
container:
`docker compose -f infra/docker-compose.yml exec -T api /app/migration-admin help`.

## Repository layout

```
MigrationPlatform/
├── apps/
│   ├── api/                  # Rust axum API + sqlx migrations + admin CLI
│   ├── mcp-server/           # Optional MCP server for agents (TypeScript, BL-009)
│   ├── orchestrator-go/      # Go Temporal worker + connectors
│   ├── transform-worker/     # Python sandboxed transform worker
│   └── web/                  # Next.js UI
├── packages/
│   └── rule-schema/          # Rule template + release bundle JSON Schemas, TS validator
├── infra/
│   ├── docker-compose.yml    # Dev + laptop stack
│   ├── k8s/helm/             # Kubernetes Helm chart
│   ├── otel-collector.yaml   # OTLP receive + export config
│   ├── prometheus.yml        # Scrape targets
│   └── grafana/              # Dashboards + alerts + datasources
├── scripts/
│   ├── seed.sh               # Laptop demo data seeder
│   └── login.sh              # Convenience token fetch
├── tests/
│   └── load/                 # k6 smoke + 10M row plan
├── docs/                     # This documentation
└── .github/workflows/        # CI + image build
```

## Running individual services natively

Sometimes it's faster to run one service outside Compose while using
Compose for its dependencies.

### Rust API

```bash
cd apps/api
export DATABASE_URL=postgres://postgres:postgres@localhost:55432/migration
export REDIS_URL=redis://localhost:56379/0
export TEMPORAL_ADDRESS=localhost:7233
export MASTER_KEY=dev-master-key-change-me-000000000000000000000000  # compose's dev key
export JWT_PRIVATE_KEY_PATH=../../infra/secrets/jwt_private.pem          # `make keys`
export JWT_PUBLIC_KEY_PATH=../../infra/secrets/jwt_public.pem
export MINIO_ENDPOINT=http://localhost:9000
export MINIO_ACCESS_KEY=minio
export MINIO_SECRET_KEY=minio123
export ORCHESTRATOR_BRIDGE_URL=http://localhost:7070 BRIDGE_TOKEN=...      # optional; unset = stub mode
cargo run --bin migration-api
```

Use the same `MASTER_KEY` as the stack you share a database with: values
stored with one key do not open with another. Without the JWT paths the API
generates a throwaway keypair at boot.

### Go orchestrator

```bash
cd apps/orchestrator-go
export DATABASE_URL=postgres://postgres:postgres@localhost:55432/migration
export REDIS_URL=redis://localhost:56379/0
export TEMPORAL_ADDRESS=localhost:7233
export MASTER_KEY=dev-master-key-change-me-000000000000000000000000
export BRIDGE_TOKEN=<the same BRIDGE_TOKEN as the API>
go run ./cmd/worker
```

### Python transform worker

```bash
cd apps/transform-worker
pip install -e .
python -m migration_worker.worker
```

### Next.js UI

```bash
cd apps/web
npm install
NEXT_PUBLIC_API_URL=http://localhost:8080 npm run dev
```

## Tests

| Suite                   | Command                                           |
| ----------------------- | ------------------------------------------------- |
| Rust unit + integration | `cargo test --manifest-path apps/api/Cargo.toml`  |
| Go                      | `cd apps/orchestrator-go && go test ./...`        |
| Python                  | `cd apps/transform-worker && pytest`              |
| Web                     | `cd apps/web && npm run lint && npm run build && npm test && npm run test:unit` (the unit tests need Node 22.18+) |
| Rule schema             | `cd packages/rule-schema && npm ci && npm test && npm run build` |
| Harness unit            | `make harness-unit`                               |
| Master-key rotation     | `cargo test --manifest-path apps/api/Cargo.toml --test master_key_rotation -- --ignored` (Docker or `TEST_DATABASE_URL`) |
| MCP server              | `make test-mcp` (`cd apps/mcp-server && npm ci && npm run typecheck && npm test`): tool schemas, rule-schema validation, and the server against a stubbed API over in-memory, streamable HTTP and stdio |
| Service accounts / keys | `make test-rust-service-accounts` (`cargo test --manifest-path apps/api/Cargo.toml --test service_accounts -- --ignored`, Docker) |
| Playwright e2e          | `cd apps/web && npx playwright test`              |
| k6 smoke                | `make smoke` (stack running and seeded)           |

Rust integration tests spin up a real Postgres via `testcontainers`; no
manual setup needed.

## Debugging tips

- **SSE stream stops mid-job**: the API sends a keep-alive every 15 s; a
  proxy with a shorter idle timeout (or buffering) in front of
  `GET /jobs/{id}/stream` cuts it.
- **Templates fail to validate**: the error names the failing node in
  `error.message` (and `error.details` for `422`); use the designer's
  validation before saving.
- **Job stuck in `pending`**: confirm an orchestrator worker polls the task
  queue `migration` (rows run on `migration-row-chunks`) in Temporal UI, and
  check the intake queue (`ADMISSION_MAX_RUNNING`).
- **Python timeouts / OOM**: Grafana "Migration Platform — Python Sandbox";
  frequent ones mean a `$py` snippet exceeds `SANDBOX_TIMEOUT_S`,
  `SANDBOX_CPU_SECONDS` or `SANDBOX_MEMORY_BYTES`.

## Conventions

- Commit messages: conventional (`feat(api): ...`, `fix(orch): ...`).
- Every mutating endpoint writes an audit log row.
- Feature flags live in `apps/api/src/config.rs`; prefer env-configurable
  toggles over branches.


## Integration tests without Docker

Both the API route tests and the orchestrator's database tests can run against
any Postgres you point them at (a fresh database is created per test from
`apps/api/migrations`):

```
export TEST_DATABASE_URL=postgres://postgres@127.0.0.1:5432/postgres     # Rust
cargo test -p migration-api --tests -- --ignored

export MP_TEST_DATABASE_URL=postgres://postgres@127.0.0.1:5432/postgres  # Go
export MP_TEST_S3_ENDPOINT=http://127.0.0.1:9000                          # MinIO or `moto_server`
cd apps/orchestrator-go && go test -tags integration ./internal/... -run 'TestPG|TestObjectReads'
```

Without `TEST_DATABASE_URL` the Rust harness starts Postgres through
testcontainers as before. The Go integration tests skip when their variables
are unset.
