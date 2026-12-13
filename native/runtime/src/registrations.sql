-- History still owns the original workspace ID. Registration is a separate
-- capability, never inferred from the presence of a row in workspaces.
CREATE TABLE IF NOT EXISTS native_registrations (
    workspace_id TEXT PRIMARY KEY NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
    directory_identity TEXT,
    removed_at TEXT,
    original_root TEXT,
    linked_to TEXT REFERENCES workspaces(id) ON DELETE RESTRICT
);
CREATE VIEW IF NOT EXISTS registered_workspaces AS
    SELECT w.* FROM workspaces w
    LEFT JOIN native_registrations r ON r.workspace_id = w.id
    WHERE r.removed_at IS NULL;
CREATE INDEX IF NOT EXISTS native_removed_projects
    ON native_registrations(original_root) WHERE removed_at IS NOT NULL;

-- Only Doctor's read projections use this view. Registration, jobs and
-- approvals always require a current workspace ID, even after a relink.
CREATE VIEW IF NOT EXISTS workspace_history AS
    WITH RECURSIVE history(current_id, source_id) AS (
        SELECT id, id FROM registered_workspaces
        UNION
        SELECT h.current_id, r.workspace_id FROM history h
        JOIN native_registrations r ON r.linked_to = h.source_id
        WHERE r.removed_at IS NOT NULL
    )
    SELECT current_id, source_id FROM history;
