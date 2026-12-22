ALTER TABLE tasks
    ADD COLUMN run_started_at TIMESTAMPTZ,
    ADD COLUMN terminal_at TIMESTAMPTZ,
    ADD COLUMN runtime_estimate_ms BIGINT
        CHECK (runtime_estimate_ms IS NULL OR runtime_estimate_ms BETWEEN 1 AND 2147483647),
    ADD COLUMN allocated_resource_name TEXT,
    ADD COLUMN allocated_model TEXT,
    ADD COLUMN transient_contention BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN transient_contention_at TIMESTAMPTZ;

-- Existing rows remain valid: nullable columns deliberately do not invent
-- start or terminal times for work that predates this migration.

CREATE INDEX tasks_completed_runtime_history_idx
    ON tasks (allocated_resource_name, allocated_model, gpu_count, terminal_at DESC)
    WHERE status = 'COMPLETED' AND run_started_at IS NOT NULL AND terminal_at IS NOT NULL;
