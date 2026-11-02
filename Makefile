SHELL := /usr/bin/env bash
COMPOSE := docker compose -f infra/docker-compose.yml
COMPOSE_HUB := docker compose -f infra/docker-compose.yml -f infra/docker-compose.hub.yml
PROJECT := migration-platform
HUB_IMAGE_PREFIX ?= rajivravindran
IMAGE_TAG ?= demo

.PHONY: harness-up harness-setup harness harness-ci harness-unit help up hub-up hub-pull hub-push demo-pack down nuke logs ps build rebuild seed smoke test test-rust test-go test-py test-web test-schema test-mcp test-rust-service-accounts lint fmt keys

help:
	@echo "Migration Platform — laptop developer targets"
	@echo
	@echo "  make keys        Generate dev JWT RSA keypair into infra/secrets/"
	@echo "  make up          Start the full stack (compose, builds locally)"
	@echo "  make hub-pull    Pull app images from Docker Hub"
	@echo "  make hub-up      Start stack using Hub images (no local build)"
	@echo "  make hub-push    Build x86-64 + arm64 images and push them to Docker Hub"
	@echo "  make demo-pack   Zip infra/demo-pack for sharing (no git needed)"
	@echo "  make down        Stop and remove the stack (keeps volumes)"
	@echo "  make nuke        Stop and remove the stack INCLUDING volumes"
	@echo "  make ps          Show service status"
	@echo "  make logs s=api  Tail logs for a service"
	@echo "  make build       Build all images"
	@echo "  make rebuild     Force rebuild of all images"
	@echo "  make seed        Create demo org, admin user, sample template + CSV"
	@echo "  make smoke       Run the k6 smoke: 1,000 rows to the harness fixture (make harness-up, seed)"
	@echo "  make test        Run all unit/integration tests"
	@echo "  make harness-up  Stack + destination fixture; then make harness-setup harness"
	@echo
	@echo "Hub defaults: HUB_IMAGE_PREFIX=$(HUB_IMAGE_PREFIX) IMAGE_TAG=$(IMAGE_TAG)"
	@echo

keys:
	@mkdir -p infra/secrets
	@test -f infra/secrets/jwt_private.pem || ( \
	    openssl genpkey -algorithm RSA -out infra/secrets/jwt_private.pem -pkeyopt rsa_keygen_bits:2048 && \
	    openssl rsa -in infra/secrets/jwt_private.pem -pubout -out infra/secrets/jwt_public.pem && \
	    echo "Generated dev JWT keypair under infra/secrets/" )

up: keys
	$(COMPOSE) up -d --build
	@echo "\nMigration Platform is starting..."
	@echo "  Web:      http://localhost:3000"
	@echo "  API:      http://localhost:8080"
	@echo "  Temporal: http://localhost:8233"
	@echo "  Grafana:  http://localhost:3001"
	@echo "  MinIO:    http://localhost:9001 (minio / minio123)"

hub-pull:
	@for s in api orchestrator transform-worker web; do \
	  echo "Pulling $(HUB_IMAGE_PREFIX)/migration-$$s:$(IMAGE_TAG)"; \
	  docker pull "$(HUB_IMAGE_PREFIX)/migration-$$s:$(IMAGE_TAG)"; \
	done

hub-up: keys hub-pull
	HUB_IMAGE_PREFIX=$(HUB_IMAGE_PREFIX) IMAGE_TAG=$(IMAGE_TAG) $(COMPOSE_HUB) up -d --no-build
	@echo "\nMigration Platform is starting from Docker Hub ($(HUB_IMAGE_PREFIX)/*:$(IMAGE_TAG))..."
	@echo "  Web:      http://localhost:3000"
	@echo "  API:      http://localhost:8080"
	@echo "  Temporal: http://localhost:8233"
	@echo "  Grafana:  http://localhost:3001"
	@echo "  MinIO:    http://localhost:9001 (minio / minio123)"
	@echo "Next: make seed   # admin@example.com / admin123"

# Publish multi-arch app images to Docker Hub. Needs `docker login` and a
# buildx builder with QEMU (Docker Desktop has one; on Linux run
# `docker run --privileged --rm tonistiigi/binfmt --install all` once, then
# `docker buildx create --use`). Single-arch pushes from a laptop leave arm64
# users running under emulation or failing outright; this target does not.
HUB_PLATFORMS ?= linux/amd64,linux/arm64
hub-push:
	docker buildx build --platform $(HUB_PLATFORMS) --push \
	  -f apps/api/Dockerfile --target final \
	  -t $(HUB_IMAGE_PREFIX)/migration-api:$(IMAGE_TAG) .
	docker buildx build --platform $(HUB_PLATFORMS) --push \
	  -f apps/orchestrator-go/Dockerfile \
	  -t $(HUB_IMAGE_PREFIX)/migration-orchestrator:$(IMAGE_TAG) .
	docker buildx build --platform $(HUB_PLATFORMS) --push \
	  -f apps/transform-worker/Dockerfile \
	  -t $(HUB_IMAGE_PREFIX)/migration-transform-worker:$(IMAGE_TAG) .
	docker buildx build --platform $(HUB_PLATFORMS) --push \
	  -f apps/web/Dockerfile \
	  -t $(HUB_IMAGE_PREFIX)/migration-web:$(IMAGE_TAG) .
	@echo "Pushed $(HUB_IMAGE_PREFIX)/migration-*:$(IMAGE_TAG) for $(HUB_PLATFORMS)"

# Shareable zip: compose + scripts only. Recipients need Docker, not git.
# Tracked copy lives at infra/migration-demo-pack.zip (dist/ is gitignored).
demo-pack:
	@mkdir -p dist
	@rm -f dist/migration-demo-pack.zip infra/migration-demo-pack.zip
	@cd infra && zip -r ../dist/migration-demo-pack.zip demo-pack \
	  -x 'demo-pack/secrets/*' 'demo-pack/**/*.pem' 'demo-pack/**/.DS_Store'
	@cp dist/migration-demo-pack.zip infra/migration-demo-pack.zip
	@echo "Wrote infra/migration-demo-pack.zip (and dist/ copy)."
	@echo "Recipient: unzip && cd demo-pack && ./up.sh"

down:
	$(COMPOSE) down

nuke:
	$(COMPOSE) down -v --remove-orphans

ps:
	$(COMPOSE) ps

logs:
	@[ -n "$(s)" ] || { echo "usage: make logs s=<service>"; exit 1; }
	$(COMPOSE) logs -f $(s)

build:
	$(COMPOSE) build

rebuild:
	$(COMPOSE) build --no-cache

seed:
	./scripts/seed.sh

# Laptop smoke (tests/load/README.md): the CI compose-smoke k6 step. Needs the
# stack with the harness overlay (make harness-up), seeded, and k6. Rows go to
# the destination fixture (DEST_URL); `make smoke DEST_URL= RULE_TEMPLATE_ID=<id>`
# runs an existing template instead. The target used to run
# tests/load/smoke-compose.js, which does not exist (DEF-026).
SMOKE_CSV ?= /tmp/migration-smoke.csv
smoke:
	python3 tests/load/generate_csv.py --rows $${ROWS:-1000} --out $(SMOKE_CSV)
	API=$${API:-http://localhost:8080}; \
	  API=$$API TOKEN=$$(API=$$API ./scripts/login.sh) \
	  RULE_TEMPLATE_ID=$${RULE_TEMPLATE_ID:-1} SOURCE_CSV=$(SMOKE_CSV) \
	  DEST_URL=$${DEST_URL-http://destination-fixture:8099/v1/smoke} \
	  k6 run tests/load/smoke_laptop.js

test: test-rust test-go test-py test-web test-schema test-mcp

test-rust:
	cargo test --manifest-path apps/api/Cargo.toml

test-go:
	cd apps/orchestrator-go && go test ./...

test-py:
	cd apps/transform-worker && python -m pytest

# The unit tests run TypeScript through Node's type stripping (Node 22.18+).
test-web:
	cd apps/web && npm ci && npm run lint && npm run build && npm test && npm run test:unit

test-schema:
	cd packages/rule-schema && npm ci && npm test && npm run build

# MCP server (BL-009): typecheck, schema unit tests, and integration against a
# stubbed API over in-memory, streamable HTTP and stdio transports.
test-mcp:
	cd apps/mcp-server && npm ci && npm run typecheck && npm test

# Service-account / API-key route tests need Docker (testcontainers).
test-rust-service-accounts:
	cargo test --manifest-path apps/api/Cargo.toml --test service_accounts -- --ignored

HARNESS_COMPOSE := docker compose -f infra/docker-compose.yml -f infra/docker-compose.harness.yml

harness-up: keys
	$(HARNESS_COMPOSE) up -d --build

harness-setup:
	python3 tests/harness/harness.py setup

# Same scenario set as the compose-smoke job (continue-as-new is on demand).
HARNESS_CI_SCENARIOS := source-authz ordinary python-transforms forced-failure throttle-recovers \
	ambiguous-idempotent ambiguous-lookup ambiguous-manual destination-auth \
	retry-serialized ingest-failure terminated-workflow export-recovery

harness:
	python3 tests/harness/harness.py run

harness-ci:
	python3 tests/harness/harness.py run $(HARNESS_CI_SCENARIOS)

harness-unit:
	cd tests/harness/destination && go test -race ./...
	python3 -m unittest discover -s tests/harness -p 'test_*.py'

# The same checks as CI (.github/workflows/ci.yml).
lint:
	cargo fmt --manifest-path apps/api/Cargo.toml --all -- --check
	cargo clippy --manifest-path apps/api/Cargo.toml --all-targets -- -D warnings
	cd apps/orchestrator-go && go vet ./... && golangci-lint run ./...
	cd apps/transform-worker && ruff check migration_worker tests
	cd apps/web && npm run lint

fmt:
	cargo fmt --manifest-path apps/api/Cargo.toml
	cd apps/orchestrator-go && gofmt -w .
	cd apps/transform-worker && ruff format .
