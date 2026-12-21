use std::{env, time::Duration};

use axum::{
    Json,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use openidconnect::{
    AccessTokenHash, AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
    core::{CoreAuthenticationFlow, CoreProviderMetadata},
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use url::Url;
use uuid::Uuid;

use crate::config::positive_env;

use super::{
    ConsoleState,
    error::{ApiError, ApiErrorCode},
};

#[derive(Clone)]
pub(super) struct Oidc {
    issuer: IssuerUrl,
    client_id: ClientId,
    client_secret: ClientSecret,
    redirect: RedirectUrl,
    origin: String,
    secure: bool,
    admin_group: String,
    groups_claim: String,
    login_ttl: u32,
    session_ttl: u32,
    http: reqwest::Client,
}

#[derive(Clone, Serialize, sqlx::FromRow)]
pub(super) struct Identity {
    #[serde(skip)]
    pub subject: String,
    username: String,
    pub admin: bool,
}

#[derive(Deserialize)]
struct UserInfo {
    sub: String,
    preferred_username: Option<String>,
    #[serde(flatten)]
    additional: serde_json::Map<String, serde_json::Value>,
}

impl Oidc {
    pub fn from_env() -> Result<Option<Self>, &'static str> {
        let issuer = match env::var("OIDC_ISSUER_URL") {
            Ok(issuer) if !issuer.is_empty() => issuer,
            Ok(_) | Err(env::VarError::NotPresent) => {
                if ["OIDC_CLIENT_ID", "OIDC_CLIENT_SECRET", "OIDC_ADMIN_GROUP"]
                    .iter()
                    .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
                {
                    return Err(
                        "OIDC_ISSUER_URL is required when OIDC client settings are present",
                    );
                }
                return Ok(None);
            }
            Err(_) => return Err("OIDC_ISSUER_URL must be UTF-8"),
        };
        let issuer_url = parse_public_url(&issuer).ok_or("invalid OIDC_ISSUER_URL")?;
        let required = |name| {
            env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or(name)
        };
        let public = required("APP_PUBLIC_URL")?;
        let public = parse_public_url(&public)
            .filter(|url| url.path() == "/")
            .ok_or("invalid APP_PUBLIC_URL")?;
        let secure = public.scheme() == "https";
        if secure && issuer_url.scheme() != "https" {
            return Err("OIDC_ISSUER_URL must use HTTPS with an HTTPS APP_PUBLIC_URL");
        }
        let groups_claim = match env::var("OIDC_GROUPS_CLAIM") {
            Ok(value) if !value.trim().is_empty() => value,
            Err(env::VarError::NotPresent) => "groups".into(),
            _ => return Err("OIDC_GROUPS_CLAIM"),
        };
        Ok(Some(Self {
            issuer: IssuerUrl::new(issuer).map_err(|_| "invalid OIDC_ISSUER_URL")?,
            client_id: ClientId::new(required("OIDC_CLIENT_ID")?),
            client_secret: ClientSecret::new(required("OIDC_CLIENT_SECRET")?),
            redirect: RedirectUrl::new(public.join("api/v1/auth/callback").unwrap().into())
                .unwrap(),
            origin: public.origin().ascii_serialization(),
            secure,
            admin_group: required("OIDC_ADMIN_GROUP")?,
            groups_claim,
            login_ttl: positive_env("OIDC_LOGIN_TTL_SECONDS", 600)?,
            session_ttl: positive_env("OIDC_SESSION_TTL_SECONDS", 3600)?,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(u64::from(positive_env(
                    "OIDC_HTTP_TIMEOUT_SECONDS",
                    10,
                )?)))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| "cannot initialize OIDC HTTP client")?,
        }))
    }

    async fn metadata(&self) -> Result<CoreProviderMetadata, ApiError> {
        CoreProviderMetadata::discover_async(self.issuer.clone(), &self.http)
            .await
            .map_err(|_| oidc_unavailable())
    }

    fn cookie(&self, name: &str, value: &str, age: i64) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        format!("{name}={value}; Path=/api/v1; Max-Age={age}; HttpOnly; SameSite=Lax{secure}")
            .parse()
            .unwrap()
    }
}

fn parse_public_url(input: &str) -> Option<Url> {
    let url = Url::parse(input).ok()?;
    let valid_scheme = url.scheme() == "https"
        || (url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")));
    (valid_scheme
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn cookie_id(headers: &HeaderMap, name: &str) -> Option<Uuid> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then(|| value.parse().ok()).flatten())
}

async fn identity(
    pool: &PgPool,
    headers: &HeaderMap,
    oidc: &Oidc,
) -> Result<Option<Identity>, ApiError> {
    let Some(id) = cookie_id(headers, "console_session") else {
        return Ok(None);
    };
    Ok(sqlx::query_as(
        "SELECT subject, username, admin FROM console_sessions WHERE id = $1 AND issuer = $2 AND expires_at > now()",
    ).bind(id).bind(oidc.issuer.as_str()).fetch_optional(pool).await.map_err(crate::store::StoreError::from)?)
}

#[derive(Serialize)]
pub(super) struct Session {
    enabled: bool,
    user: Option<Identity>,
}

pub(super) async fn session(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let user = if let Some(oidc) = &state.oidc {
        identity(&state.pool, &headers, oidc).await?
    } else {
        None
    };
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Session {
            enabled: state.oidc.is_some(),
            user,
        }),
    ))
}

pub(super) async fn require_session(
    State(state): State<ConsoleState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(oidc) = &state.oidc {
        if !request.method().is_safe() {
            require_origin(oidc, request.headers())?;
        }
        let identity = identity(&state.pool, request.headers(), oidc)
            .await?
            .ok_or_else(login_required)?;
        request.extensions_mut().insert(identity);
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn require_origin(oidc: &Oidc, headers: &HeaderMap) -> Result<(), ApiError> {
    if headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        != Some(&oidc.origin)
    {
        return Err(forbidden());
    }
    Ok(())
}

pub(super) fn login_required() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::LoginRequired,
        "请先登录。",
    )
}

pub(super) fn forbidden() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        ApiErrorCode::Forbidden,
        "没有权限执行此操作。",
    )
}

fn oidc_unavailable() -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        ApiErrorCode::IdentityUnavailable,
        "身份服务暂时不可用。",
    )
}

fn invalid_login() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        ApiErrorCode::InvalidLogin,
        "登录会话已过期或无效，请重新登录。",
    )
}

pub(super) async fn login(State(state): State<ConsoleState>) -> Result<Response, ApiError> {
    let oidc = state.oidc.as_ref().ok_or_else(login_required)?;
    let metadata = oidc.metadata().await?;
    let client = openidconnect::core::CoreClient::from_provider_metadata(
        metadata,
        oidc.client_id.clone(),
        Some(oidc.client_secret.clone()),
    )
    .set_redirect_uri(oidc.redirect.clone());
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, csrf, nonce) = client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("profile".into()))
        .set_pkce_challenge(challenge)
        .url();
    let id = Uuid::new_v4();
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(crate::store::StoreError::from)?;
    sqlx::query("DELETE FROM oidc_login_attempts WHERE expires_at <= now()")
        .execute(&mut *tx)
        .await
        .map_err(crate::store::StoreError::from)?;
    sqlx::query(
        "INSERT INTO oidc_login_attempts VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5))",
    )
    .bind(id)
    .bind(csrf.secret())
    .bind(nonce.secret())
    .bind(verifier.secret())
    .bind(f64::from(oidc.login_ttl))
    .execute(&mut *tx)
    .await
    .map_err(crate::store::StoreError::from)?;
    tx.commit().await.map_err(crate::store::StoreError::from)?;
    let mut response = Redirect::to(url.as_str()).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        oidc.cookie("console_login", &id.to_string(), i64::from(oidc.login_ttl)),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Deserialize)]
pub(super) struct Callback {
    state: String,
    code: String,
}

pub(super) async fn callback(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
    Query(input): Query<Callback>,
) -> Result<Response, ApiError> {
    let oidc = state.oidc.as_ref().ok_or_else(login_required)?;
    let browser = cookie_id(&headers, "console_login").ok_or_else(invalid_login)?;
    let (nonce, verifier): (String, String) = sqlx::query_as(
        "DELETE FROM oidc_login_attempts WHERE browser_id = $1 AND state = $2 AND expires_at > now()
         RETURNING nonce, verifier",
    ).bind(browser).bind(input.state).fetch_optional(&state.pool).await
        .map_err(crate::store::StoreError::from)?.ok_or_else(invalid_login)?;
    let metadata = oidc.metadata().await?;
    let userinfo = metadata
        .userinfo_endpoint()
        .cloned()
        .ok_or_else(oidc_unavailable)?;
    let client = openidconnect::core::CoreClient::from_provider_metadata(
        metadata,
        oidc.client_id.clone(),
        Some(oidc.client_secret.clone()),
    )
    .set_redirect_uri(oidc.redirect.clone());
    let token = client
        .exchange_code(AuthorizationCode::new(input.code))
        .map_err(|_| oidc_unavailable())?
        .set_pkce_verifier(PkceCodeVerifier::new(verifier))
        .request_async(&oidc.http)
        .await
        .map_err(|_| invalid_login())?;
    let id_token = token.id_token().ok_or_else(invalid_login)?;
    let id_verifier = client.id_token_verifier();
    let claims = id_token
        .claims(&id_verifier, &Nonce::new(nonce))
        .map_err(|_| invalid_login())?;
    if let Some(expected) = claims.access_token_hash() {
        let observed = AccessTokenHash::from_token(
            token.access_token(),
            id_token.signing_alg().map_err(|_| invalid_login())?,
            id_token
                .signing_key(&id_verifier)
                .map_err(|_| invalid_login())?,
        )
        .map_err(|_| invalid_login())?;
        if &observed != expected {
            return Err(invalid_login());
        }
    }
    let user: UserInfo = oidc
        .http
        .get(userinfo.url().clone())
        .bearer_auth(token.access_token().secret())
        .send()
        .await
        .map_err(|_| oidc_unavailable())?
        .error_for_status()
        .map_err(|_| oidc_unavailable())?
        .json()
        .await
        .map_err(|_| oidc_unavailable())?;
    if user.sub != claims.subject().as_str() {
        return Err(invalid_login());
    }
    let admin = user
        .additional
        .get(&oidc.groups_claim)
        .and_then(serde_json::Value::as_array)
        .is_some_and(|groups| {
            groups
                .iter()
                .any(|group| group.as_str() == Some(&oidc.admin_group))
        });
    let expiry = claims.expiration().timestamp();
    let id = Uuid::new_v4();

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(crate::store::StoreError::from)?;
    sqlx::query("DELETE FROM console_sessions WHERE expires_at <= now() OR id = $1")
        .bind(cookie_id(&headers, "console_session"))
        .execute(&mut *tx)
        .await
        .map_err(crate::store::StoreError::from)?;
    sqlx::query("INSERT INTO console_sessions VALUES ($1, $2, $3, $4, $5, least(to_timestamp($6), now() + make_interval(secs => $7)))")
        .bind(id).bind(oidc.issuer.as_str()).bind(format!("{}|{}", oidc.issuer.as_str(), user.sub))
        .bind(user.preferred_username.unwrap_or(user.sub))
        .bind(admin).bind(expiry as f64).bind(f64::from(oidc.session_ttl))
        .execute(&mut *tx).await.map_err(crate::store::StoreError::from)?;
    tx.commit().await.map_err(crate::store::StoreError::from)?;
    let mut response = Redirect::to("/").into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        oidc.cookie(
            "console_session",
            &id.to_string(),
            i64::from(oidc.session_ttl),
        ),
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, oidc.cookie("console_login", "", 0));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

pub(super) async fn logout(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let oidc = state.oidc.as_ref().ok_or_else(login_required)?;
    require_origin(oidc, &headers)?;
    if let Some(id) = cookie_id(&headers, "console_session") {
        sqlx::query("DELETE FROM console_sessions WHERE id = $1")
            .bind(id)
            .execute(&state.pool)
            .await
            .map_err(crate::store::StoreError::from)?;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, oidc.cookie("console_session", "", 0));
    Ok(response)
}
