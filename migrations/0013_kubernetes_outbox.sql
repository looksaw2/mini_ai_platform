ALTER TABLE cluster_jobs
    ADD COLUMN cancel_requested BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN job_generation BIGINT,
    ADD COLUMN observed_status TEXT NOT NULL DEFAULT 'UNCONFIRMED',
    ADD COLUMN last_observed_at TIMESTAMPTZ,
    ADD COLUMN last_error TEXT,
    ADD COLUMN outbox_dead BOOLEAN NOT NULL DEFAULT FALSE;

CREATE TABLE kubernetes_outbox (
    id UUID PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    job_id UUID NOT NULL REFERENCES cluster_jobs(id) ON DELETE CASCADE,
    action TEXT NOT NULL CHECK (action IN ('create', 'cancel')),
    state TEXT NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'processing', 'done', 'dead')),
    attempts BIGINT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    available_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    lease_token UUID,
    lease_until TIMESTAMPTZ,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (job_id, action),
    CHECK ((state = 'processing') = (lease_token IS NOT NULL AND lease_until IS NOT NULL))
);

CREATE INDEX kubernetes_outbox_claim_idx
    ON kubernetes_outbox (cluster_id, available_at, created_at)
    WHERE state IN ('pending', 'processing');

CREATE INDEX kubernetes_outbox_dead_idx
    ON kubernetes_outbox (cluster_id, job_id, created_at)
    WHERE state = 'dead';
