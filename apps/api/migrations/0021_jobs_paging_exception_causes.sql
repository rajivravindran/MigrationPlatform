-- WS2 (DEF-008, DEF-010, DEF-011): server-side paging for the Jobs list and
-- a job's records, and exceptions grouped by cause.

-- Jobs list: newest first per organization, and per template.
CREATE INDEX IF NOT EXISTS jobs_org_id_desc_idx ON jobs (org_id, id DESC);
CREATE INDEX IF NOT EXISTS jobs_org_template_idx ON jobs (org_id, rule_template_id, id DESC);

-- A job's records filtered by status and paged in row order. Its
-- (job_id, status) prefix serves every query the old job_rows_status_idx
-- served (counts by status, the exception queue), so that index is dropped
-- rather than maintained twice on the busiest table.
CREATE INDEX IF NOT EXISTS job_rows_status_row_idx ON job_rows (job_id, status, row_index);
DROP INDEX IF EXISTS job_rows_status_idx;

-- The cause of an exception: the HTTP status (when the error names one) and
-- the destination's message (its message/error/detail field when the body is
-- JSON) with quoted values, identifiers, e-mail addresses and numbers
-- replaced, so "email a@x.test already registered (guest 17)" and
-- "email b@y.test already registered (guest 912)" are one cause. Postgres
-- caps regex repetition counts at 255.
--
--   exception_cause('step main: status 422: {"error":"email ana@x.test already registered"}')
--     = '422 · email <email> already registered'
--
-- Used both to group (GET /exceptions/groups) and to filter one group
-- (GET /exceptions?group=), so the two always agree.
CREATE OR REPLACE FUNCTION exception_cause(err TEXT) RETURNS TEXT
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
  WITH parts AS (
    SELECT
      substring(COALESCE(err, '') FROM '(?:status|retryable|HTTP)\s+([1-5][0-9][0-9])\y') AS http,
      COALESCE(
        substring(COALESCE(err, '') FROM '"(?:message|error_description|error|detail|title|reason)"\s*:\s*"((?:[^"\\]|\\.){1,255})"'),
        substring(COALESCE(err, '') FROM '(?:status|retryable|HTTP)\s+[1-5][0-9][0-9]:?\s*(.*)$'),
        COALESCE(err, '')
      ) AS msg
  ),
  cleaned AS (
    SELECT http,
      left(btrim(
        regexp_replace(
        regexp_replace(
        regexp_replace(
        regexp_replace(
        regexp_replace(
        regexp_replace(
        -- A JSON body with no message field says nothing a person can
        -- group by; the status alone is the cause then.
        regexp_replace(lower(CASE WHEN ltrim(msg) ~ '^[[{]' THEN '' ELSE msg END), '\\"', '"', 'g'),
          '"[^"]{0,200}"|''[^'']{0,200}''', '<value>', 'g'),
          '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}', '<id>', 'g'),
          '[^\s@"'',;:<>()]+@[^\s@"'',;:<>()]+', '<email>', 'g'),
          '\y[a-z_]+[0-9][a-z0-9_-]*\y', '<id>', 'g'),
          '[0-9]+([.,][0-9]+)*', '#', 'g'),
          '\s+', ' ', 'g')
      ), 160) AS msg
    FROM parts
  )
  SELECT CASE
    WHEN http IS NOT NULL AND msg <> '' THEN http || ' · ' || msg
    WHEN http IS NOT NULL THEN http
    WHEN msg <> '' THEN msg
    ELSE 'no error recorded'
  END
  FROM cleaned
$$;

-- Stable, URL-safe key of one group: the exception kind plus its cause.
CREATE OR REPLACE FUNCTION exception_group_key(kind TEXT, err TEXT) RETURNS TEXT
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
  SELECT left(md5(COALESCE(kind, '') || '|' || exception_cause(err)), 16)
$$;
