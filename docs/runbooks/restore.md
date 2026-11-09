# Runbook: Restore from `pg_dump` backup

Use this when a database restore is required after data loss, corruption,
or for a DR exercise.

## Prereqs

- Access to the MinIO/S3 bucket configured in the chart's `backup.bucket`
  (dumps are `pg/migration-<UTC timestamp>.dump`, see
  [operations.md](../operations.md#backups)).
- `kubectl` pointed at the target cluster/namespace. The commands below
  assume Helm release `migration`, so objects are named
  `migration-migration-platform-<component>`.
- An admin sign-in for every organization (schedules are paused through
  the API, one organization at a time).
- Appropriate approval captured in the incident channel.

## Steps

### 1. Announce + freeze

Post in the on-call channel: "Restoring Postgres from `<dump>` — paused all
schedules and scaled app pods to 0. ETA <NN> min."

### 2. Pause schedules

There is no bulk command; pause each enabled schedule through the API and
keep the list, so step 8 resumes only those (schedules someone had paused
stay paused). Per organization, with an admin token in `TOKEN`:

```bash
API=https://api.example.com
curl -fsS -H "Authorization: Bearer $TOKEN" "$API/schedules" \
  | jq -r '.items[] | select(.enabled) | .id' > enabled-schedules-org-$ORG.txt
while read -r id; do
  curl -fsS -X POST -H "Authorization: Bearer $TOKEN" "$API/schedules/$id/pause"
done < enabled-schedules-org-$ORG.txt
```

### 3. Scale down application pods

```bash
kubectl -n migration scale deploy migration-migration-platform-api --replicas=0
kubectl -n migration scale deploy migration-migration-platform-orchestrator --replicas=0
kubectl -n migration scale deploy migration-migration-platform-transform-worker --replicas=0
```

Leave Temporal, Redis, Postgres, and OTEL running.

### 4. Fetch the dump

```bash
kubectl -n migration run pg-restore --rm -it --image=postgres:16 --restart=Never -- bash
# inside the ephemeral pod:
apt-get update && apt-get install -y awscli
aws --endpoint-url https://s3.internal \
  s3 cp s3://migration-backups/pg/migration-20260417T020000Z.dump /tmp/migration.dump
```

### 5. Restore

Restore into a fresh database name first, then swap:

```bash
# bundled Postgres: <release>-postgresql; user/database from postgresql.auth.*
export PGHOST=migration-postgresql PGUSER=migration PGDATABASE=postgres
createdb migration_restore
pg_restore --clean --if-exists --no-owner --jobs=4 \
  --dbname=migration_restore /tmp/migration.dump

# verify
psql -d migration_restore -c "SELECT count(*) FROM jobs;"
psql -d migration_restore -c "SELECT count(*) FROM job_rows;"
psql -d migration_restore -c "SELECT max(created_at) FROM jobs;"

# swap (require downtime window)
# The rename is refused while any session uses `migration` ("database is
# being accessed by other users"): besides the app, a Postgres exporter or an
# open psql holds one. List them and stop them first:
psql -d postgres -c "SELECT application_name, client_addr FROM pg_stat_activity WHERE datname = 'migration';"
psql -d postgres -c "ALTER DATABASE migration RENAME TO migration_old;"
psql -d postgres -c "ALTER DATABASE migration_restore RENAME TO migration;"
```

The dump holds the platform database only. Uploaded files, results and
exports live in object storage (`MINIO_BUCKET`, `migration-results`), and
Temporal keeps its own databases (`temporal`, `temporal_visibility`): back
them up on their own schedule (for example `mc mirror` of the buckets). A
restore onto empty object storage keeps every job, template and its sealed
reconciliation evidence (built from the database), but results downloads,
row source re-reads and Run again of earlier files fail until the objects
are back.

### 6. Re-run migrations

The image's entrypoint is the API server, so name the admin binary
explicitly; `migrate` needs `DATABASE_URL` and `MASTER_KEY`:

```bash
kubectl -n migration run migrate --rm -it \
  --image=<registry>/<repository>/api:<tag> --restart=Never \
  --env=DATABASE_URL=postgres://... --env=MASTER_KEY=... \
  --command -- /app/migration-admin migrate
```

(`helm upgrade migration infra/k8s/helm --reuse-values` also works: its
`pre-upgrade` hook runs the same command.)

### 7. Reset Temporal if necessary

If the restored DB is older than the Temporal history, workflows may
reference rows that no longer exist. Reset affected Workflows:

```bash
temporal workflow reset --workflow-id <wf> --reason "post-restore cleanup" \
  --type LastWorkflowTask
```

For a full reset (rare, DR-only) recreate the Temporal namespace.

### 8. Scale up + resume

```bash
kubectl -n migration scale deploy migration-migration-platform-api --replicas=2
kubectl -n migration scale deploy migration-migration-platform-orchestrator --replicas=2
kubectl -n migration scale deploy migration-migration-platform-transform-worker --replicas=2
# per organization, the list saved in step 2:
while read -r id; do
  curl -fsS -X POST -H "Authorization: Bearer $TOKEN" "$API/schedules/$id/resume"
done < enabled-schedules-org-$ORG.txt
```

### 9. Validate

- Grafana dashboards green.
- Trigger one schedule manually, confirm a job succeeds end-to-end.
- Spot-check audit log entries match the expected timeframe.

### 10. Post-incident

- Archive the runbook timings.
- File a retro ticket with cause, remediation, prevention.
- Drop `migration_old` after 72h if everything is healthy.

## Docker Compose installations

Compose has no backup CronJob. The same steps, as exercised in the P8
qualification (`docs/evidence/P8_QUALIFICATION_2026-11-02.md`, section 5),
with `DC="docker compose -f infra/docker-compose.yml"`:

| Step | Compose equivalent |
|---|---|
| Backup | `$DC exec -T postgres pg_dump -U postgres --format=custom -f /tmp/migration-$TS.dump migration`, then copy it out (`docker cp`) and to the backups bucket (`mc cp … local/migration-backups/pg/`) |
| 2. Pause schedules | as above (API) |
| 3. Scale down | `$DC stop api orchestrator transform-worker` (and `postgres-exporter`, which holds a session on `migration`) |
| 4. Fetch | `mc cp local/migration-backups/pg/<dump> …`, `docker cp` it into the `postgres` container |
| 5. Restore | `$DC exec -T postgres createdb -U postgres migration_restore`, `pg_restore -U postgres --clean --if-exists --no-owner --jobs=4 --dbname=migration_restore /tmp/migration.dump`, verify, rename as above (`psql -U postgres -d postgres`) |
| 6. Migrations | `$DC run --rm --no-deps migrate` |
| 8. Scale up | `$DC start postgres-exporter api orchestrator transform-worker`, resume the schedules |
