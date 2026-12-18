CREATE TABLE nodes (
    id TEXT PRIMARY KEY,
    capacity SMALLINT NOT NULL CHECK (capacity > 0)
);

CREATE TABLE tasks (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL CHECK (btrim(name) <> ''),
    gpu_count SMALLINT NOT NULL CHECK (gpu_count BETWEEN 1 AND 4),
    queue_seq BIGINT GENERATED ALWAYS AS IDENTITY UNIQUE NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('QUEUED', 'RUNNING', 'COMPLETED', 'CANCELED')),
    assigned_node_id TEXT REFERENCES nodes(id),
    CONSTRAINT task_assignment_matches_state CHECK (
        (status = 'QUEUED' AND assigned_node_id IS NULL)
        OR (status IN ('RUNNING', 'COMPLETED') AND assigned_node_id IS NOT NULL)
        OR status = 'CANCELED'
    )
);

CREATE TABLE scheduler_guard (
    id SMALLINT PRIMARY KEY CHECK (id = 1)
);

INSERT INTO nodes (id, capacity) VALUES ('node-a', 4), ('node-b', 2);
INSERT INTO scheduler_guard (id) VALUES (1);
