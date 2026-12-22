ALTER TABLE tasks ADD COLUMN auto_complete_at TIMESTAMPTZ,
    ADD CONSTRAINT only_running_tasks_have_deadlines
    CHECK (auto_complete_at IS NULL OR status = 'RUNNING');

CREATE INDEX simulation_deadlines ON tasks (auto_complete_at)
    WHERE auto_complete_at IS NOT NULL;
