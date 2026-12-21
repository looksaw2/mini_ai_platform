ALTER TABLE cluster_jobs
    ADD COLUMN workload_kind TEXT NOT NULL DEFAULT 'job',
    ADD COLUMN manifest_yaml TEXT,
    ADD CONSTRAINT cluster_jobs_workload_kind_check
        CHECK (workload_kind IN ('job', 'deployment')),
    ADD CONSTRAINT cluster_jobs_manifest_kind_check
        CHECK (workload_kind = 'job' OR manifest_yaml IS NOT NULL);
