ALTER TABLE nodes
    ADD COLUMN labels JSONB NOT NULL DEFAULT '{}'::jsonb
        CHECK (jsonb_typeof(labels) = 'object');

ALTER TABLE simulated_gpus
    ADD COLUMN resource_name TEXT NOT NULL DEFAULT 'nvidia.com/gpu'
        CHECK (resource_name <> '' AND length(resource_name) <= 253),
    ADD COLUMN model TEXT NOT NULL DEFAULT 'unspecified'
        CHECK (model <> '' AND length(model) <= 128),
    ADD COLUMN memory_mib INTEGER
        CHECK (memory_mib IS NULL OR memory_mib > 0);

ALTER TABLE simulated_gpus DROP CONSTRAINT simulated_gpus_pkey;
ALTER TABLE simulated_gpus
    ADD PRIMARY KEY (node_id, resource_name, model, gpu_index);

CREATE INDEX simulated_gpus_free_pool_idx
    ON simulated_gpus (resource_name, model, node_id, gpu_index)
    WHERE task_id IS NULL;

CREATE INDEX nodes_labels_gin_idx ON nodes USING GIN (labels);

ALTER TABLE tasks
    ADD COLUMN resource_name TEXT
        CHECK (resource_name IS NULL OR (resource_name <> '' AND length(resource_name) <= 253)),
    ADD COLUMN accelerator_model TEXT
        CHECK (accelerator_model IS NULL OR (accelerator_model <> '' AND length(accelerator_model) <= 128)),
    ADD COLUMN min_memory_mib INTEGER
        CHECK (min_memory_mib IS NULL OR min_memory_mib > 0),
    ADD COLUMN required_labels JSONB NOT NULL DEFAULT '{}'::jsonb
        CHECK (jsonb_typeof(required_labels) = 'object');

CREATE INDEX tasks_queued_accelerator_idx
    ON tasks (resource_name, accelerator_model, gpu_count, queue_seq)
    WHERE status = 'QUEUED';
