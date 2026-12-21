use async_trait::async_trait;
use uuid::Uuid;

use crate::StoreError;

#[derive(Clone)]
pub struct Identity {
    pub subject: String,
    pub username: String,
    pub admin: bool,
}

pub struct LoginAttempt {
    pub nonce: String,
    pub verifier: String,
}

pub struct LoginRedirect {
    pub authorization_url: String,
    pub state: String,
    pub attempt: LoginAttempt,
}

pub struct VerifiedIdentity {
    pub identity: Identity,
    pub expires_at: i64,
}

#[derive(Debug)]
pub enum IdentityError {
    Unavailable,
    InvalidLogin,
}

#[async_trait]
pub trait IdentityProvider: Send + Sync {
    fn issuer(&self) -> &str;
    async fn authenticate_access_token(&self, token: &str) -> Result<Identity, IdentityError>;
    async fn start_login(&self) -> Result<LoginRedirect, IdentityError>;
    async fn verify_login(
        &self,
        code: String,
        attempt: LoginAttempt,
    ) -> Result<VerifiedIdentity, IdentityError>;
}

#[async_trait]
pub trait SessionStore: Send + Sync {
    async fn identity(&self, session: Uuid, issuer: &str) -> Result<Option<Identity>, StoreError>;
    async fn save_login(
        &self,
        browser: Uuid,
        login: &LoginRedirect,
        ttl: u32,
    ) -> Result<(), StoreError>;
    async fn take_login(
        &self,
        browser: Uuid,
        state: &str,
    ) -> Result<Option<LoginAttempt>, StoreError>;
    async fn save_session(
        &self,
        session: Uuid,
        previous: Option<Uuid>,
        issuer: &str,
        user: &VerifiedIdentity,
        ttl: u32,
    ) -> Result<(), StoreError>;
    async fn remove_session(&self, session: Uuid) -> Result<(), StoreError>;
}
