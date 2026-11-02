#!/usr/bin/env bash
# docs/runbooks/restore.md, steps 2-8, translated from kubectl to Compose (project mpp8).
# Every step echoes what it does; a failing step stops the script (set -e) unless noted.
set -uo pipefail
cd /home/rajivravindran/MigrationPlatform/.claude/worktrees/agent-a9501f627eaed5af8
BR=/tmp/claude-1000/-home-rajivravindran-MigrationPlatform/1afe9581-2cbc-44d5-9208-82c946b4e300/scratchpad/br
TS=$(cat "$BR/ts")
export COMPOSE_PROJECT_NAME=mpp8
DC="docker compose -f infra/docker-compose.yml -f infra/docker-compose.harness.yml"
API=http://localhost:8080
ORG=1
TOKEN=$(API=$API ./scripts/login.sh)
psqlc() { docker exec mpp8-postgres-1 psql -U postgres -v ON_ERROR_STOP=1 "$@"; }

echo "== step 2: pause enabled schedules (list kept for step 8)"
curl -fsS -H "Authorization: Bearer $TOKEN" "$API/schedules" \
  | jq -r '.items[] | select(.enabled) | .id' > "$BR/enabled-schedules-org-$ORG.txt"
cat "$BR/enabled-schedules-org-$ORG.txt"
while read -r id; do
  curl -fsS -X POST -H "Authorization: Bearer $TOKEN" "$API/schedules/$id/pause" | jq -c '{id, enabled}'
done < "$BR/enabled-schedules-org-$ORG.txt"

echo "== step 3: stop the application (kubectl scale --replicas=0 on Compose)"
$DC stop api orchestrator transform-worker

echo "== step 4: fetch the dump from the backups bucket into the Postgres container"
cid=$(docker create --network mpp8_migration --entrypoint /bin/sh minio/mc:RELEASE.2024-10-08T09-37-26Z -c \
  "mc alias set local http://minio:9000 minio minio123 >/dev/null && mc cp local/migration-backups/pg/migration-$TS.dump /tmp/migration.dump")
docker start -a "$cid"
docker cp "$cid:/tmp/migration.dump" "$BR/fetched.dump"
docker rm "$cid" >/dev/null
sha256sum "$BR/fetched.dump"
docker cp "$BR/fetched.dump" mpp8-postgres-1:/tmp/migration.dump

echo "== step 5: restore into migration_restore, verify, swap"
psqlc -d postgres -c "DROP DATABASE IF EXISTS migration_restore"
psqlc -d postgres -c "CREATE DATABASE migration_restore"
start=$(date +%s.%N)
docker exec mpp8-postgres-1 pg_restore -U postgres --clean --if-exists --no-owner --jobs=4 \
  --dbname=migration_restore /tmp/migration.dump
echo "pg_restore exit $? in $(echo "$(date +%s.%N) - $start" | bc) s"
psqlc -d migration_restore -At -c "SELECT count(*) FROM jobs;" -c "SELECT count(*) FROM job_rows;" -c "SELECT max(created_at) FROM jobs;"
echo "-- swap"
if ! psqlc -d postgres -c "ALTER DATABASE migration RENAME TO migration_old;"; then
  echo "!! rename refused; sessions still on migration:"
  psqlc -d postgres -At -c "select application_name, client_addr, usename from pg_stat_activity where datname = 'migration'"
  echo "-- stopping postgres-exporter (holds a session on migration) and retrying"
  $DC stop postgres-exporter
  psqlc -d postgres -c "ALTER DATABASE migration RENAME TO migration_old;" || exit 1
fi
psqlc -d postgres -c "ALTER DATABASE migration_restore RENAME TO migration;" || exit 1

echo "== step 6: re-run migrations (the migrate image runs migration-admin migrate)"
$DC run --rm --no-deps migrate

echo "== step 8: start the application and resume the paused schedules"
$DC start postgres-exporter api orchestrator transform-worker
for i in $(seq 1 60); do curl -fsS "$API/healthz" >/dev/null 2>&1 && break; sleep 2; done
TOKEN=$(API=$API ./scripts/login.sh)
while read -r id; do
  curl -fsS -X POST -H "Authorization: Bearer $TOKEN" "$API/schedules/$id/resume" | jq -c '{id, enabled}'
done < "$BR/enabled-schedules-org-$ORG.txt"
echo "== done"
