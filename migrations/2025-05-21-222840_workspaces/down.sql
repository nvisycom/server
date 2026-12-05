-- Revert the workspaces tables.
-- Objects are dropped in reverse order of creation.

DROP TABLE IF EXISTS workspace_invites;
DROP TABLE IF EXISTS workspace_members;

ALTER TABLE account_notifications DROP COLUMN IF EXISTS workspace_id;

DROP TABLE IF EXISTS workspaces;

DROP TYPE IF EXISTS INVITE_STATUS;
DROP TYPE IF EXISTS WORKSPACE_ROLE;
