ALTER TABLE nodes ADD COLUMN active BOOLEAN NOT NULL DEFAULT TRUE;

ALTER TABLE tasks DROP CONSTRAINT tasks_gpu_count_check,
    ADD CONSTRAINT tasks_gpu_count_check CHECK (gpu_count > 0);
