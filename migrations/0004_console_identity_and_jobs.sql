CREATE TABLE oidc_login_attempts (
    browser_id UUID PRIMARY KEY,
    state TEXT NOT NULL,
    nonce TEXT NOT NULL,
    verifier TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE console_sessions (
    id UUID PRIMARY KEY,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    username TEXT NOT NULL,
    admin BOOLEAN NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE cluster_jobs (
    id UUID PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    owner TEXT NOT NULL,
    request_id UUID NOT NULL,
    name TEXT NOT NULL,
    gpu_count SMALLINT NOT NULL CHECK (gpu_count > 0),
    job_uid TEXT,
    canceled BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (cluster_id, owner, request_id)
);

CREATE INDEX cluster_jobs_overview ON cluster_jobs (cluster_id, owner, created_at);
