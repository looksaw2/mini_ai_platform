use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use platform_application::identity::{Identity, IdentityError, IdentityProvider, SessionStore};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    ConsoleState,
    error::{ApiError, ApiErrorCode},
};

pub struct Authentication {
    pub provider: Arc<dyn IdentityProvider>,
    pub sessions: Arc<dyn SessionStore>,
    pub origin: String,
    pub secure: bool,
    pub login_ttl: u32,
    pub session_ttl: u32,
}

impl Authentication {
    fn cookie(&self, name: &str, value: &str, age: u32) -> HeaderValue {
        let secure = if self.secure { "; Secure" } else { "" };
        format!("{name}={value}; Path=/api/v1; Max-Age={age}; HttpOnly; SameSite=Lax{secure}")
            .parse()
            .unwrap()
    }

    async fn identity(&self, headers: &HeaderMap) -> Result<Option<Identity>, ApiError> {
        if let Some(id) = cookie_id(headers, "console_session")
            && let Some(user) = self.sessions.identity(id, self.provider.issuer()).await?
        {
            return Ok(Some(user));
        }
        match bearer_token(headers) {
            Some(token) => match self.provider.authenticate_access_token(token).await {
                Ok(user) => Ok(Some(user)),
                Err(IdentityError::InvalidLogin) => Ok(None),
                Err(error) => Err(error.into()),
            },
            None => Ok(None),
        }
    }

    fn require_origin(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        if headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            != Some(&self.origin)
        {
            return Err(forbidden());
        }
        Ok(())
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("Bearer") && !token.trim().is_empty()).then_some(token.trim())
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

#[derive(Serialize)]
struct UserView {
    username: String,
    admin: bool,
}

#[derive(Serialize)]
pub(super) struct Session {
    enabled: bool,
    user: Option<UserView>,
}

pub(super) async fn session(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let user = if let Some(auth) = &state.auth {
        auth.identity(&headers).await?.map(|user| UserView {
            username: user.username,
            admin: user.admin,
        })
    } else {
        None
    };
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Session {
            enabled: state.auth.is_some(),
            user,
        }),
    ))
}

pub(super) async fn require_session(
    State(state): State<ConsoleState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(auth) = &state.auth {
        if !request.method().is_safe() && bearer_token(request.headers()).is_none() {
            auth.require_origin(request.headers())?;
        }
        let identity = auth
            .identity(request.headers())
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

fn invalid_login() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        ApiErrorCode::InvalidLogin,
        "登录会话已过期或无效，请重新登录。",
    )
}

impl From<IdentityError> for ApiError {
    fn from(error: IdentityError) -> Self {
        match error {
            IdentityError::Unavailable => Self::new(
                StatusCode::BAD_GATEWAY,
                ApiErrorCode::IdentityUnavailable,
                "身份服务暂时不可用。",
            ),
            IdentityError::InvalidLogin => invalid_login(),
        }
    }
}

pub(super) async fn login(State(state): State<ConsoleState>) -> Result<Response, ApiError> {
    let auth = state.auth.as_ref().ok_or_else(login_required)?;
    let login = auth.provider.start_login().await?;
    let id = Uuid::new_v4();
    auth.sessions.save_login(id, &login, auth.login_ttl).await?;
    let mut response = Redirect::to(&login.authorization_url).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        auth.cookie("console_login", &id.to_string(), auth.login_ttl),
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
    let auth = state.auth.as_ref().ok_or_else(login_required)?;
    let browser = cookie_id(&headers, "console_login").ok_or_else(invalid_login)?;
    let attempt = auth
        .sessions
        .take_login(browser, &input.state)
        .await?
        .ok_or_else(invalid_login)?;
    let user = auth.provider.verify_login(input.code, attempt).await?;
    let id = Uuid::new_v4();
    auth.sessions
        .save_session(
            id,
            cookie_id(&headers, "console_session"),
            auth.provider.issuer(),
            &user,
            auth.session_ttl,
        )
        .await?;
    let mut response = Redirect::to("/").into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        auth.cookie("console_session", &id.to_string(), auth.session_ttl),
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, auth.cookie("console_login", "", 0));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

pub(super) async fn logout(
    State(state): State<ConsoleState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let auth = state.auth.as_ref().ok_or_else(login_required)?;
    auth.require_origin(&headers)?;
    if let Some(id) = cookie_id(&headers, "console_session") {
        auth.sessions.remove_session(id).await?;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, auth.cookie("console_session", "", 0));
    Ok(response)
}
