use std::time::Duration;

use async_trait::async_trait;
use openidconnect::{
    AccessTokenHash, AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
    core::{CoreAuthenticationFlow, CoreProviderMetadata},
};
use platform_application::identity::{
    Identity, IdentityError, IdentityProvider, LoginAttempt, LoginRedirect, VerifiedIdentity,
};
use serde::Deserialize;
use url::Url;

pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: Url,
    pub admin_group: String,
    pub groups_claim: String,
    pub timeout: Duration,
}

pub struct OidcProvider {
    issuer: IssuerUrl,
    client_id: ClientId,
    client_secret: ClientSecret,
    redirect: RedirectUrl,
    admin_group: String,
    groups_claim: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct UserInfo {
    sub: String,
    preferred_username: Option<String>,
    #[serde(flatten)]
    additional: serde_json::Map<String, serde_json::Value>,
}

impl OidcProvider {
    pub fn new(config: OidcConfig) -> Result<Self, &'static str> {
        let issuer_url = endpoint(&config.issuer).ok_or("invalid OIDC_ISSUER_URL")?;
        if config.redirect_url.scheme() == "https" && issuer_url.scheme() != "https" {
            return Err("OIDC_ISSUER_URL must use HTTPS with an HTTPS APP_PUBLIC_URL");
        }
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "cannot initialize OIDC HTTP client")?;
        Ok(Self {
            issuer: IssuerUrl::new(config.issuer).map_err(|_| "invalid OIDC_ISSUER_URL")?,
            client_id: ClientId::new(config.client_id),
            client_secret: ClientSecret::new(config.client_secret),
            redirect: RedirectUrl::new(config.redirect_url.into())
                .map_err(|_| "invalid APP_PUBLIC_URL")?,
            admin_group: config.admin_group,
            groups_claim: config.groups_claim,
            http,
        })
    }

    async fn metadata(&self) -> Result<CoreProviderMetadata, IdentityError> {
        CoreProviderMetadata::discover_async(self.issuer.clone(), &self.http)
            .await
            .map_err(|_| IdentityError::Unavailable)
    }
}

pub fn endpoint(input: &str) -> Option<Url> {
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

#[async_trait]
impl IdentityProvider for OidcProvider {
    fn issuer(&self) -> &str {
        self.issuer.as_str()
    }

    async fn authenticate_access_token(&self, token: &str) -> Result<Identity, IdentityError> {
        if token.trim().is_empty() {
            return Err(IdentityError::InvalidLogin);
        }
        let metadata = self.metadata().await?;
        let userinfo = metadata
            .userinfo_endpoint()
            .cloned()
            .ok_or(IdentityError::Unavailable)?;
        let response = self
            .http
            .get(userinfo.url().clone())
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| IdentityError::Unavailable)?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED
            || response.status() == reqwest::StatusCode::FORBIDDEN
        {
            return Err(IdentityError::InvalidLogin);
        }
        let user: UserInfo = response
            .error_for_status()
            .map_err(|_| IdentityError::Unavailable)?
            .json()
            .await
            .map_err(|_| IdentityError::Unavailable)?;
        Ok(self.identity_from_userinfo(user))
    }

    async fn start_login(&self) -> Result<LoginRedirect, IdentityError> {
        let metadata = self.metadata().await?;
        let client = openidconnect::core::CoreClient::from_provider_metadata(
            metadata,
            self.client_id.clone(),
            Some(self.client_secret.clone()),
        )
        .set_redirect_uri(self.redirect.clone());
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
        Ok(LoginRedirect {
            authorization_url: url.into(),
            state: csrf.secret().to_owned(),
            attempt: LoginAttempt {
                nonce: nonce.secret().to_owned(),
                verifier: verifier.secret().to_owned(),
            },
        })
    }

    async fn verify_login(
        &self,
        code: String,
        attempt: LoginAttempt,
    ) -> Result<VerifiedIdentity, IdentityError> {
        let metadata = self.metadata().await?;
        let userinfo = metadata
            .userinfo_endpoint()
            .cloned()
            .ok_or(IdentityError::Unavailable)?;
        let client = openidconnect::core::CoreClient::from_provider_metadata(
            metadata,
            self.client_id.clone(),
            Some(self.client_secret.clone()),
        )
        .set_redirect_uri(self.redirect.clone());
        let token = client
            .exchange_code(AuthorizationCode::new(code))
            .map_err(|_| IdentityError::Unavailable)?
            .set_pkce_verifier(PkceCodeVerifier::new(attempt.verifier))
            .request_async(&self.http)
            .await
            .map_err(|_| IdentityError::InvalidLogin)?;
        let id_token = token.id_token().ok_or(IdentityError::InvalidLogin)?;
        let id_verifier = client.id_token_verifier();
        let claims = id_token
            .claims(&id_verifier, &Nonce::new(attempt.nonce))
            .map_err(|_| IdentityError::InvalidLogin)?;
        if let Some(expected) = claims.access_token_hash() {
            let observed = AccessTokenHash::from_token(
                token.access_token(),
                id_token
                    .signing_alg()
                    .map_err(|_| IdentityError::InvalidLogin)?,
                id_token
                    .signing_key(&id_verifier)
                    .map_err(|_| IdentityError::InvalidLogin)?,
            )
            .map_err(|_| IdentityError::InvalidLogin)?;
            if &observed != expected {
                return Err(IdentityError::InvalidLogin);
            }
        }
        let user: UserInfo = self
            .http
            .get(userinfo.url().clone())
            .bearer_auth(token.access_token().secret())
            .send()
            .await
            .map_err(|_| IdentityError::Unavailable)?
            .error_for_status()
            .map_err(|_| IdentityError::Unavailable)?
            .json()
            .await
            .map_err(|_| IdentityError::Unavailable)?;
        if user.sub != claims.subject().as_str() {
            return Err(IdentityError::InvalidLogin);
        }
        Ok(VerifiedIdentity {
            identity: self.identity_from_userinfo(user),
            expires_at: claims.expiration().timestamp(),
        })
    }
}

impl OidcProvider {
    fn identity_from_userinfo(&self, user: UserInfo) -> Identity {
        let admin = user
            .additional
            .get(&self.groups_claim)
            .and_then(serde_json::Value::as_array)
            .is_some_and(|groups| {
                groups
                    .iter()
                    .any(|group| group.as_str() == Some(&self.admin_group))
            });
        Identity {
            subject: format!("{}|{}", self.issuer.as_str(), user.sub),
            username: user.preferred_username.unwrap_or(user.sub),
            admin,
        }
    }
}
