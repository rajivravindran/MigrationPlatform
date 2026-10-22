-- P2 / R09: repeatable mapping tests and full-source preflight.

-- Named sample inputs plus representative step responses for a template.
-- Fixtures belong to the template key so they can be re-run against every
-- later version; template_version records the version they were saved with.
CREATE TABLE template_fixtures (
  id                BIGSERIAL PRIMARY KEY,
  org_id            BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  template_key      TEXT NOT NULL,
  template_version  INT NOT NULL,
  name              TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 120),
  description       TEXT,
  -- Array of input row objects (at most 20, enforced by the API).
  rows              JSONB NOT NULL CHECK (jsonb_typeof(rows) = 'array'),
  -- {stepName: response body} used for every row.
  responses         JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(responses) = 'object'),
  -- Optional per-row overrides, aligned with rows: [{stepName: body}, ...].
  row_responses     JSONB NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(row_responses) = 'array'),
  -- Optional expected payloads, aligned with rows: [{stepName: payload}, ...].
  expected          JSONB NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(expected) = 'array'),
  created_by        BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
  UNIQUE (org_id, template_key, name)
);

-- One full-source validation of a registered source against an exact
-- template version (rule_templates rows are immutable versions). Preflight
-- never calls a destination; summary holds the PreflightWorkflow result.
CREATE TABLE preflight_runs (
  id                     BIGSERIAL PRIMARY KEY,
  org_id                 BIGINT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
  rule_template_id       BIGINT NOT NULL REFERENCES rule_templates(id) ON DELETE CASCADE,
  rule_template_version  INT NOT NULL,
  source_id              BIGINT REFERENCES sources(id) ON DELETE SET NULL,
  source_ref             JSONB NOT NULL,
  fixture_id             BIGINT REFERENCES template_fixtures(id) ON DELETE SET NULL,
  evaluate_rows          BIGINT CHECK (evaluate_rows IS NULL OR evaluate_rows > 0),
  status                 TEXT NOT NULL DEFAULT 'pending'
                         CHECK (status IN ('pending', 'running', 'completed', 'failed')),
  summary                JSONB,
  last_error             TEXT,
  temporal_workflow_id   TEXT UNIQUE,
  created_by             BIGINT REFERENCES users(id) ON DELETE SET NULL,
  created_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
  finished_at            TIMESTAMPTZ
);
CREATE INDEX preflight_runs_lookup_idx
  ON preflight_runs (org_id, rule_template_id, source_id, created_at DESC);
