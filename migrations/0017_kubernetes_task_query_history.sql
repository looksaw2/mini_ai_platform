ALTER TABLE cluster_jobs
    ADD COLUMN current_node TEXT,
    ADD COLUMN resource_name TEXT,
    ADD COLUMN model TEXT,
    ADD COLUMN priority_value INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN priority_class_name TEXT,
    ADD COLUMN attempt_count SMALLINT NOT NULL DEFAULT 0 CHECK (attempt_count >= 0);

CREATE INDEX cluster_jobs_status_created_at_id_idx
    ON cluster_jobs (cluster_id, owner, observed_status, created_at DESC, id DESC);
CREATE INDEX cluster_jobs_node_gin_idx
    ON cluster_jobs USING GIN (string_to_array(current_node, ','))
    WHERE current_node IS NOT NULL;
CREATE INDEX cluster_jobs_resource_model_created_at_id_idx
    ON cluster_jobs (cluster_id, owner, resource_name, model, created_at DESC, id DESC)
    WHERE resource_name IS NOT NULL;

CREATE TABLE cluster_job_transitions (
    sequence BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    job_id UUID NOT NULL REFERENCES cluster_jobs(id) ON DELETE CASCADE,
    from_status TEXT,
    to_status TEXT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL,
    node_id TEXT,
    attempt SMALLINT NOT NULL CHECK (attempt >= 0),
    job_uid TEXT,
    job_generation BIGINT
);

CREATE INDEX cluster_job_transitions_task_sequence_idx
    ON cluster_job_transitions (job_id, sequence);

INSERT INTO cluster_job_transitions
    (job_id, from_status, to_status, changed_at, node_id, attempt, job_uid, job_generation)
SELECT id, NULL,
       CASE WHEN canceled THEN 'CANCELED'
            WHEN cancel_requested THEN 'CANCELING'
            ELSE observed_status END,
       COALESCE(last_observed_at, created_at), current_node,
       CASE WHEN observed_status = 'RUNNING' THEN 1 ELSE 0 END,
       job_uid, job_generation
FROM cluster_jobs;

UPDATE cluster_jobs SET attempt_count = CASE WHEN observed_status = 'RUNNING' THEN 1 ELSE 0 END;

CREATE FUNCTION set_cluster_job_attempt_count() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    previous_status TEXT;
    next_status TEXT;
BEGIN
    IF TG_OP = 'INSERT' THEN
        next_status := CASE WHEN NEW.canceled THEN 'CANCELED'
                            WHEN NEW.cancel_requested THEN 'CANCELING'
                            ELSE NEW.observed_status END;
        NEW.attempt_count := CASE WHEN next_status = 'RUNNING' THEN 1 ELSE 0 END;
    ELSE
        previous_status := CASE WHEN OLD.canceled THEN 'CANCELED'
                                WHEN OLD.cancel_requested THEN 'CANCELING'
                                ELSE OLD.observed_status END;
        next_status := CASE WHEN NEW.canceled THEN 'CANCELED'
                            WHEN NEW.cancel_requested THEN 'CANCELING'
                            ELSE NEW.observed_status END;
        NEW.attempt_count := OLD.attempt_count;
        IF previous_status <> 'RUNNING' AND next_status = 'RUNNING' THEN
            NEW.attempt_count := OLD.attempt_count + 1;
        END IF;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER cluster_jobs_attempt_count
BEFORE INSERT OR UPDATE OF observed_status, canceled, cancel_requested
ON cluster_jobs
FOR EACH ROW EXECUTE FUNCTION set_cluster_job_attempt_count();

CREATE FUNCTION record_cluster_job_transition() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    previous_status TEXT;
    next_status TEXT;
BEGIN
    IF TG_OP = 'INSERT' THEN
        previous_status := NULL;
    ELSE
        previous_status := CASE WHEN OLD.canceled THEN 'CANCELED'
                                WHEN OLD.cancel_requested THEN 'CANCELING'
                                ELSE OLD.observed_status END;
        IF previous_status IS NOT DISTINCT FROM (
             CASE WHEN NEW.canceled THEN 'CANCELED'
                  WHEN NEW.cancel_requested THEN 'CANCELING'
                  ELSE NEW.observed_status END)
           AND NEW.job_uid IS NOT DISTINCT FROM OLD.job_uid
           AND NEW.job_generation IS NOT DISTINCT FROM OLD.job_generation
           AND NEW.current_node IS NOT DISTINCT FROM OLD.current_node THEN
            RETURN NEW;
        END IF;
    END IF;
    next_status := CASE WHEN NEW.canceled THEN 'CANCELED'
                        WHEN NEW.cancel_requested THEN 'CANCELING'
                        ELSE NEW.observed_status END;
    INSERT INTO cluster_job_transitions
        (job_id, from_status, to_status, changed_at, node_id, attempt, job_uid, job_generation)
    VALUES
        (NEW.id, previous_status, next_status, statement_timestamp(), NEW.current_node,
         NEW.attempt_count, NEW.job_uid, NEW.job_generation);
    RETURN NEW;
END;
$$;

CREATE TRIGGER cluster_jobs_transition_audit
AFTER INSERT OR UPDATE OF observed_status, job_uid, job_generation, canceled, cancel_requested, current_node
ON cluster_jobs
FOR EACH ROW EXECUTE FUNCTION record_cluster_job_transition();
