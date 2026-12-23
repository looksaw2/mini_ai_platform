ALTER TABLE tasks
    ADD COLUMN created_at TIMESTAMPTZ NOT NULL DEFAULT statement_timestamp();

CREATE INDEX tasks_created_at_id_idx ON tasks (created_at DESC, id DESC);
CREATE INDEX tasks_status_created_at_id_idx ON tasks (status, created_at DESC, id DESC);
CREATE INDEX tasks_assigned_node_created_at_id_idx
    ON tasks (assigned_node_id, created_at DESC, id DESC)
    WHERE assigned_node_id IS NOT NULL;
CREATE INDEX tasks_accelerator_created_at_id_idx
    ON tasks (allocated_resource_name, allocated_model, created_at DESC, id DESC)
    WHERE allocated_resource_name IS NOT NULL;

CREATE TABLE task_transitions (
    sequence BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    task_id UUID NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    from_status TEXT,
    to_status TEXT NOT NULL CHECK (to_status IN ('QUEUED', 'RUNNING', 'COMPLETED', 'CANCELED', 'FAILED')),
    changed_at TIMESTAMPTZ NOT NULL,
    node_id TEXT,
    attempt_count INTEGER NOT NULL CHECK (attempt_count >= 0),
    failure_reason TEXT
);

CREATE INDEX task_transitions_task_sequence_idx ON task_transitions (task_id, sequence);

-- Existing rows get one explicitly current-state snapshot. Earlier transitions
-- cannot be reconstructed from the legacy schema.
INSERT INTO task_transitions (task_id, from_status, to_status, changed_at, node_id, attempt_count, failure_reason)
SELECT id, NULL, status,
       CASE status
           WHEN 'RUNNING' THEN COALESCE(run_started_at, created_at)
           WHEN 'COMPLETED' THEN COALESCE(terminal_at, created_at)
           WHEN 'CANCELED' THEN COALESCE(terminal_at, created_at)
           WHEN 'FAILED' THEN COALESCE(terminal_at, created_at)
           ELSE COALESCE(queued_at, created_at)
       END,
       assigned_node_id, attempt_count, last_failure_reason
FROM tasks;

CREATE FUNCTION record_task_status_transition() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        INSERT INTO task_transitions
            (task_id, from_status, to_status, changed_at, node_id, attempt_count, failure_reason)
        VALUES
            (NEW.id, NULL, NEW.status, NEW.created_at, NEW.assigned_node_id,
             NEW.attempt_count, NEW.last_failure_reason);
    ELSIF NEW.status IS DISTINCT FROM OLD.status THEN
        INSERT INTO task_transitions
            (task_id, from_status, to_status, changed_at, node_id, attempt_count, failure_reason)
        VALUES
            (NEW.id, OLD.status, NEW.status, statement_timestamp(), NEW.assigned_node_id,
             NEW.attempt_count, NEW.last_failure_reason);
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER tasks_status_transition_audit
AFTER INSERT OR UPDATE OF status ON tasks
FOR EACH ROW EXECUTE FUNCTION record_task_status_transition();
