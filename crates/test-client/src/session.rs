//! A signed-in session: the HTTP client, the server it talks to and the token
//! the sign-in route gave. Every link and driver on one account shares it, so
//! an account signs in once.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use api::{ApiError, LoginPlayerRequest, PlayerSessionDto, Reason};
use game_wire::{ErrorDto, SubmitError};
use reqwest::header::{COOKIE, HeaderMap, HeaderValue};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// How long one request may take before the server counts as unreachable.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the server is, and what every request to it carries.
#[derive(Clone)]
pub struct Endpoint {
    /// `http://host:port` or `https://host`, with no trailing slash.
    pub base_url: String,
    /// The client address to claim in `X-Forwarded-For`. The server keys its
    /// per-address rate limits on it, so a harness that signs in many test
    /// accounts from one machine gives each its own address and does not meet
    /// the registration and sign-in limits (4.4.1) meant for one source. A
    /// server behind a proxy that sets the header itself ignores it.
    pub forwarded_for: Option<IpAddr>,
    /// The `Cookie` header, as `name=value`: Rehearsal's proxy refuses a
    /// request without its access cookie (#240). A credential, so it is never
    /// printed.
    pub cookie: Option<String>,
}

/// The cookie is a credential: it is never printed.
impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("base_url", &self.base_url)
            .field("forwarded_for", &self.forwarded_for)
            .field("cookie", &self.cookie.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl Endpoint {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            forwarded_for: None,
            cookie: None,
        }
    }

    /// Sends this `Cookie` header with every request, the WebSocket handshake
    /// included; `None` or an empty one sends none.
    pub fn with_cookie(mut self, cookie: Option<String>) -> Self {
        self.cookie = cookie.filter(|cookie| !cookie.is_empty());
        self
    }

    /// The headers every request to this server carries.
    pub(crate) fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(address) = self.forwarded_for
            && let Ok(value) = address.to_string().parse()
        {
            headers.insert("x-forwarded-for", value);
        }
        if let Some(cookie) = &self.cookie {
            let mut value: HeaderValue = cookie
                .parse()
                .expect("the cookie holds only what a header may");
            value.set_sensitive(true);
            headers.insert(COOKIE, value);
        }
        headers
    }

    pub fn from_address(mut self, address: IpAddr) -> Self {
        self.forwarded_for = Some(address);
        self
    }

    /// This endpoint as one source of its own: an address nobody else in this
    /// process has claimed, unless one was already chosen. The addresses are
    /// in `10.0.0.0/8`, never a real client's.
    pub fn with_own_address(&self) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let mut endpoint = self.clone();
        if endpoint.forwarded_for.is_none() {
            // Offset by the process, so two runs against one server do not
            // start from the same address.
            let n = NEXT
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(std::process::id().wrapping_mul(97));
            let [_, b, c, d] = n.to_be_bytes();
            endpoint.forwarded_for = Some(IpAddr::from([10, b, c, d]));
        }
        endpoint
    }

    /// The WebSocket URL of a path on this server.
    pub(crate) fn websocket_url(&self, path: &str) -> String {
        let rest = self
            .base_url
            .strip_prefix("https://")
            .map(|rest| format!("wss://{rest}"))
            .or_else(|| {
                self.base_url
                    .strip_prefix("http://")
                    .map(|rest| format!("ws://{rest}"))
            })
            .unwrap_or_else(|| self.base_url.clone());
        format!("{rest}{path}")
    }
}

/// Why a sign-in did not give a session.
#[derive(Debug, Clone, PartialEq)]
pub enum SignInError {
    Unreachable,
    Refused(Box<ErrorDto>),
}

/// One account's session on one server.
pub struct Session {
    http: reqwest::Client,
    endpoint: Endpoint,
    player_id: String,
    token: String,
}

/// The token is a credential: it is never printed.
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("endpoint", &self.endpoint)
            .field("player_id", &self.player_id)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Signs in through the server's own sign-in route (`POST /auth/login`).
    pub async fn sign_in(
        endpoint: &Endpoint,
        display_name: &str,
        password: &str,
    ) -> Result<Arc<Self>, SignInError> {
        let http = http_client(endpoint);
        let signed_in: PlayerSessionDto = send(
            http.post(format!("{}/auth/login", endpoint.base_url))
                .json(&LoginPlayerRequest {
                    display_name: display_name.to_string(),
                    password: password.to_string(),
                    stay_logged_in: false,
                }),
        )
        .await
        .map_err(|error| match error {
            SubmitError::Unreachable => SignInError::Unreachable,
            SubmitError::Refused(body) => SignInError::Refused(body),
            // A sign-in has no save to fail; the server's 503 is a busy one.
            SubmitError::NotSaved { .. } => {
                SignInError::Refused(Box::new(synthetic(503, "the server is busy")))
            }
        })?;
        Ok(Arc::new(Self {
            http,
            endpoint: endpoint.clone(),
            player_id: signed_in.player_id,
            token: signed_in.session_token,
        }))
    }

    pub fn player_id(&self) -> &str {
        &self.player_id
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The token, for the WebSocket's query: a browser cannot set headers on
    /// a handshake, so the route reads it from there. Never logged.
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, SubmitError> {
        send(
            self.http
                .get(format!("{}{path}", self.endpoint.base_url))
                .bearer_auth(&self.token),
        )
        .await
    }

    pub async fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, SubmitError> {
        send(
            self.http
                .post(format!("{}{path}", self.endpoint.base_url))
                .bearer_auth(&self.token)
                .json(body),
        )
        .await
    }

    /// A `GET` answered as it came, status and headers included, for a test
    /// that reads them; `None` if the server did not answer.
    pub async fn get_response(&self, path: &str) -> Option<reqwest::Response> {
        self.http
            .get(format!("{}{path}", self.endpoint.base_url))
            .bearer_auth(&self.token)
            .send()
            .await
            .ok()
    }

    /// A `POST` with no body whose success has none either (204).
    pub async fn post_for_no_content(&self, path: &str) -> Result<(), SubmitError> {
        succeed(
            self.http
                .post(format!("{}{path}", self.endpoint.base_url))
                .bearer_auth(&self.token),
        )
        .await
        .map(drop)
    }

    /// A call that needs no session at all, as the registration route and the
    /// loopback-only admin routes are.
    pub async fn bare<T: DeserializeOwned>(
        endpoint: &Endpoint,
        method: reqwest::Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<T, SubmitError> {
        let mut request =
            http_client(endpoint).request(method, format!("{}{path}", endpoint.base_url));
        if let Some(body) = body {
            request = request.json(body);
        }
        send(request).await
    }
}

fn http_client(endpoint: &Endpoint) -> reqwest::Client {
    reqwest::Client::builder()
        .default_headers(endpoint.headers())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .expect("an HTTP client builds")
}

/// An error body for a failure the server did not describe.
pub(crate) fn synthetic(status: u16, detail: &str) -> ErrorDto {
    ErrorDto {
        message: detail.to_string(),
        detail: detail.to_string(),
        status,
        outcome: "fatal".to_string(),
        ..ErrorDto::default()
    }
}

/// One request, answered as 71-05 says a link answers: the value, a refusal
/// with its `ErrorDto`, a failed save with its `Retry-After`, or an
/// unreachable server (no connection, no answer in time, or Caddy's 502 and
/// 504 for a server that is not answering).
pub(crate) async fn send<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T, SubmitError> {
    let response = succeed(request).await?;
    let status = response.status();
    response.json().await.map_err(|error| {
        SubmitError::Refused(Box::new(synthetic(
            status.as_u16(),
            &format!("the server's answer could not be read: {error}"),
        )))
    })
}

/// [`send`] up to the body: the response of a success, or what went wrong.
async fn succeed(request: reqwest::RequestBuilder) -> Result<reqwest::Response, SubmitError> {
    let response = request.send().await.map_err(|error| {
        if error.is_connect() || error.is_timeout() || error.is_request() {
            SubmitError::Unreachable
        } else {
            SubmitError::Refused(Box::new(synthetic(0, &error.to_string())))
        }
    })?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if matches!(status.as_u16(), 502 | 504) {
        return Err(SubmitError::Unreachable);
    }
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let body: Option<ApiError> = response.json().await.ok();
    if status.as_u16() == 503
        && (body.as_ref().and_then(|body| body.reason) == Some(Reason::ServiceBusy)
            || retry_after.is_some())
    {
        return Err(SubmitError::NotSaved {
            retry_after: retry_after.unwrap_or(Duration::from_secs(1)),
        });
    }
    Err(SubmitError::Refused(Box::new(body.unwrap_or_else(|| {
        synthetic(status.as_u16(), "the server refused without saying why")
    }))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session's `Debug` is what a log line prints, and the token and the
    /// cookie in it are credentials.
    #[test]
    fn a_sessions_debug_never_shows_its_token_or_cookie() {
        let session = Session {
            http: reqwest::Client::new(),
            endpoint: Endpoint::new("http://localhost:3000")
                .with_cookie(Some("rehearsal=a-secret-cookie-value".to_string())),
            player_id: "p1".to_string(),
            token: "a-secret-token-value".to_string(),
        };
        let shown = format!("{session:?}");
        assert!(!shown.contains("a-secret-token-value"), "{shown}");
        assert!(!shown.contains("a-secret-cookie-value"), "{shown}");
        assert_eq!(shown.matches("<redacted>").count(), 2, "{shown}");
    }
}
