-- DEF-013: destination credentials page. A free-text type hint ("CRM
-- bearer token", "OHIP OAuth2 client secret") and who last created,
-- rotated or revoked each secret. Values stay write-only.

ALTER TABLE secrets
  ADD COLUMN label      TEXT CHECK (label IS NULL OR char_length(label) <= 120),
  ADD COLUMN updated_by BIGINT REFERENCES users(id) ON DELETE SET NULL;
