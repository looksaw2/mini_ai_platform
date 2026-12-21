use async_trait::async_trait;
use platform_application::{
    StoreError,
    identity::{Identity, LoginAttempt, LoginRedirect, SessionStore, VerifiedIdentity},
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::database_error;

pub struct PgSessions {
    pool: PgPool,
}

impl PgSessions {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl SessionStore for PgSessions {
    async fn identity(&self, session: Uuid, issuer: &str) -> Result<Option<Identity>, StoreError> {
        let row: Option<(String, String, bool)> = sqlx::query_as(
            "SELECT subject, username, admin FROM console_sessions
             WHERE id = $1 AND issuer = $2 AND expires_at > now()",
        )
        .bind(session)
        .bind(issuer)
        .fetch_optional(&self.pool)
        .await
        .map_err(database_error)?;
        Ok(row.map(|(subject, username, admin)| Identity {
            subject,
            username,
            admin,
        }))
    }

    async fn save_login(
        &self,
        browser: Uuid,
        login: &LoginRedirect,
        ttl: u32,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        sqlx::query("DELETE FROM oidc_login_attempts WHERE expires_at <= now()")
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query(
            "INSERT INTO oidc_login_attempts VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5))",
        )
        .bind(browser)
        .bind(&login.state)
        .bind(&login.attempt.nonce)
        .bind(&login.attempt.verifier)
        .bind(f64::from(ttl))
        .execute(&mut *tx)
        .await.map_err(database_error)?;
        tx.commit().await.map_err(database_error)
    }

    async fn take_login(
        &self,
        browser: Uuid,
        state: &str,
    ) -> Result<Option<LoginAttempt>, StoreError> {
        let row: Option<(String, String)> = sqlx::query_as(
            "DELETE FROM oidc_login_attempts WHERE browser_id = $1 AND state = $2 AND expires_at > now()
             RETURNING nonce, verifier",
        )
        .bind(browser)
        .bind(state)
        .fetch_optional(&self.pool)
        .await.map_err(database_error)?;
        Ok(row.map(|(nonce, verifier)| LoginAttempt { nonce, verifier }))
    }

    async fn save_session(
        &self,
        session: Uuid,
        previous: Option<Uuid>,
        issuer: &str,
        user: &VerifiedIdentity,
        ttl: u32,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(database_error)?;
        sqlx::query("DELETE FROM console_sessions WHERE expires_at <= now() OR id = $1")
            .bind(previous)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query(
            "INSERT INTO console_sessions VALUES (
                 $1, $2, $3, $4, $5, least(to_timestamp($6), now() + make_interval(secs => $7))
             )",
        )
        .bind(session)
        .bind(issuer)
        .bind(&user.identity.subject)
        .bind(&user.identity.username)
        .bind(user.identity.admin)
        .bind(user.expires_at as f64)
        .bind(f64::from(ttl))
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
        tx.commit().await.map_err(database_error)
    }

    async fn remove_session(&self, session: Uuid) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM console_sessions WHERE id = $1")
            .bind(session)
            .execute(&self.pool)
            .await
            .map_err(database_error)?;
        Ok(())
    }
}
