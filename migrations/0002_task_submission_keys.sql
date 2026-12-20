CREATE TABLE task_submission_keys (
    idempotency_key TEXT COLLATE "C" PRIMARY KEY,
    request_body TEXT COLLATE "C" NOT NULL,
    task_id UUID NOT NULL UNIQUE REFERENCES tasks(id) ON DELETE CASCADE
);
