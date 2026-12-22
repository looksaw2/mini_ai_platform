ALTER TABLE tasks
    ADD COLUMN priority SMALLINT NOT NULL DEFAULT 0
        CHECK (priority BETWEEN -100 AND 100),
    ADD COLUMN queued_at TIMESTAMPTZ NOT NULL DEFAULT statement_timestamp();

CREATE INDEX tasks_queued_priority_idx
    ON tasks (priority DESC, queue_seq ASC)
    WHERE status = 'QUEUED';
