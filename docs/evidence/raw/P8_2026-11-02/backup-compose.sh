#!/usr/bin/env bash
# P8 backup on Compose: what the Helm CronJob <release>-migration-platform-pg-backup
# does (pg_dump --format=custom, upload to s3://<backup.bucket>/pg/migration-<UTC ts>.dump).
set -euo pipefail
BR=/tmp/claude-1000/-home-rajivravindran-MigrationPlatform/1afe9581-2cbc-44d5-9208-82c946b4e300/scratchpad/br
cd "$BR"
TS=$(date -u +%Y%m%dT%H%M%SZ)
echo "$TS" > ts
SQL="select 'jobs',count(*) from jobs union all select 'job_rows',count(*) from job_rows
 union all select 'templates',count(*) from rule_templates union all select 'audit',count(*) from audit_log
 union all select 'recon_runs',count(*) from reconciliation_runs union all select 'schedules',count(*) from schedules
 union all select 'schedules_enabled',count(*) from schedules where enabled
 union all select 'batches',count(*) from batches union all select 'max_job',max(id) from jobs"
docker exec mpp8-postgres-1 psql -U postgres -d migration -At -F' ' -c "$SQL" > before.txt
cat before.txt
start=$(date +%s.%N)
docker exec mpp8-postgres-1 pg_dump -U postgres --format=custom -f "/tmp/migration-$TS.dump" migration
end=$(date +%s.%N)
docker cp "mpp8-postgres-1:/tmp/migration-$TS.dump" "./migration-$TS.dump"
ls -la "./migration-$TS.dump"
sha256sum "./migration-$TS.dump" | tee dump.sha256
echo "pg_dump seconds: $(echo "$end - $start" | bc)"
# Upload to the backups bucket like the CronJob (bucket created by minio-setup).
docker run --rm --network mpp8_migration -v "$BR:/backup:ro" --entrypoint /bin/sh \
  minio/mc:RELEASE.2024-10-08T09-37-26Z -c \
  "mc alias set local http://minio:9000 minio minio123 >/dev/null && mc cp /backup/migration-$TS.dump local/migration-backups/pg/migration-$TS.dump && mc ls local/migration-backups/pg/"
