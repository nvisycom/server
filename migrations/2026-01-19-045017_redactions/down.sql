-- Revert the redactions tables.
-- Objects are dropped in reverse order of creation.

DROP TABLE IF EXISTS workspace_redactions;
DROP FUNCTION IF EXISTS generate_certificate_number();
