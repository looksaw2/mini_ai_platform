//! Platform use cases and ports. Adapters implement these contracts.

pub mod identity;
pub mod jobs;
pub mod kubernetes_console;
pub mod simulation;

use platform_domain::task::InputError;

type ErrorSource = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug)]
pub enum StoreError {
    Unavailable(ErrorSource),
    Database(ErrorSource),
    Commit(ErrorSource),
    InvalidSubmissionJson,
    InvalidManifest,
    InvalidSubmission(InputError),
    IdempotencyKeyConflict,
    NotFound,
    NodeNotFound,
    InvalidNodeCapacity,
    InvalidNodeLocation,
    NodeInUse,
    QueueWouldStrand,
    Invariant,
}
