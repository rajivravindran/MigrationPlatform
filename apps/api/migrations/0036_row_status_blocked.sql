-- no-transaction
-- R10 (ADR 0009): a row whose $lookup parent is absent, failed, unresolved
-- or itself blocked is "blocked": nothing is sent, the reason names the
-- parent, and it is retried once the parent resolves. Enum values need a
-- migration of their own (Postgres 11 refuses ALTER TYPE ... ADD VALUE in
-- any transaction block, including a multi-statement migration); the rest
-- of R10's schema is migration 0032. Numbered 0036 because 0033-0035 are
-- reserved for parallel work; renumber at merge if needed.
ALTER TYPE row_status ADD VALUE IF NOT EXISTS 'blocked';
