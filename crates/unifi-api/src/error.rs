//! One error type over the generated client's, with the console's error body decoded.

use std::{
    fmt,
    time::{Duration, SystemTime},
};

use bytes::Bytes;
use progenitor_client::ResponseValue;
use reqwest::{StatusCode, header::HeaderMap};

use crate::types::ErrorMessage;

/// Errors from building a client or calling the API.
#[derive(thiserror::Error)]
pub enum Error {
    /// The console answered with an error it described (the documented `Error Message` body).
    #[error("{status}: {}", describe(.body))]
    Api {
        status: StatusCode,
        body: Box<ErrorMessage>,
        /// The `Retry-After` header, when the console sent one.
        retry_after: Option<Duration>,
    },
    /// The console answered with a status the document does not list and a body that is not an
    /// error message.
    #[error("unexpected response {status}: {body}")]
    Unexpected {
        status: StatusCode,
        body: String,
        /// The `Retry-After` header, when the console sent one.
        retry_after: Option<Duration>,
    },
    /// A request could not be built (bad parameter value).
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// A list page did not echo the offset it was asked for; walking on would repeat objects.
    #[error("console ignored the pagination offset: asked for {requested}, answered {echoed}")]
    Pagination { requested: i64, echoed: i64 },
    /// The request did not complete.
    #[error("transport: {0}")]
    Transport(#[source] reqwest::Error),
    /// A success response did not match the documented schema.
    #[error("response does not match the API document: {1}")]
    Decode(Bytes, #[source] serde_json::Error),
    /// Client configuration is unusable.
    #[error("{0}")]
    Config(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Hand-written so the undecodable body in [`Error::Decode`] is never printed: it is a console
/// object and may hold passphrases. `unifictl` saves it redacted instead.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api {
                status,
                body,
                retry_after,
            } => f
                .debug_struct("Api")
                .field("status", status)
                .field("body", body)
                .field("retry_after", retry_after)
                .finish(),
            Error::Unexpected {
                status,
                body,
                retry_after,
            } => f
                .debug_struct("Unexpected")
                .field("status", status)
                .field("body", body)
                .field("retry_after", retry_after)
                .finish(),
            Error::InvalidRequest(s) => f.debug_tuple("InvalidRequest").field(s).finish(),
            Error::Pagination { requested, echoed } => f
                .debug_struct("Pagination")
                .field("requested", requested)
                .field("echoed", echoed)
                .finish(),
            Error::Transport(e) => f.debug_tuple("Transport").field(e).finish(),
            Error::Decode(body, source) => f
                .debug_struct("Decode")
                .field("body_len", &body.len())
                .field("source", source)
                .finish(),
            Error::Config(s) => f.debug_tuple("Config").field(s).finish(),
        }
    }
}

fn describe(body: &ErrorMessage) -> String {
    let mut s = body.status_name.clone().unwrap_or_default();
    if let Some(code) = &body.code {
        s = if s.is_empty() {
            code.clone()
        } else {
            format!("{s} ({code})")
        };
    }
    if let Some(msg) = &body.message {
        s = if s.is_empty() {
            msg.clone()
        } else {
            format!("{s}: {msg}")
        };
    }
    if s.is_empty() { "error".into() } else { s }
}

impl Error {
    /// HTTP status, when the console answered.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Error::Api { status, .. } | Error::Unexpected { status, .. } => Some(*status),
            Error::Transport(e) => e.status(),
            _ => None,
        }
    }

    /// The console reported that the addressed object does not exist.
    pub fn is_not_found(&self) -> bool {
        self.status() == Some(StatusCode::NOT_FOUND)
    }

    /// The API key was rejected.
    pub fn is_unauthorized(&self) -> bool {
        matches!(
            self.status(),
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        )
    }

    /// The console asked the caller to slow down.
    pub fn is_rate_limited(&self) -> bool {
        self.status() == Some(StatusCode::TOO_MANY_REQUESTS)
    }

    /// How long the console asked the caller to wait (`Retry-After`), when it said.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Error::Api { retry_after, .. } | Error::Unexpected { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// Classify a non-success response by its body.
    pub(crate) fn from_response(
        status: StatusCode,
        retry_after: Option<Duration>,
        body: Bytes,
    ) -> Self {
        match serde_json::from_slice::<ErrorMessage>(&body) {
            Ok(message) if message.message.is_some() || message.status_code.is_some() => {
                Error::Api {
                    status,
                    body: Box::new(message),
                    retry_after,
                }
            }
            _ => Error::Unexpected {
                status,
                body: String::from_utf8_lossy(&body).into_owned(),
                retry_after,
            },
        }
    }

    pub(crate) async fn from_generated<E>(err: progenitor_client::Error<E>) -> Self {
        use progenitor_client::Error as G;
        match err {
            G::InvalidRequest(s) | G::Custom(s) => Error::InvalidRequest(s),
            G::CommunicationError(e) | G::InvalidUpgrade(e) | G::ResponseBodyError(e) => {
                Error::Transport(e)
            }
            G::InvalidResponsePayload(bytes, e) => Error::Decode(bytes, e),
            G::ErrorResponse(rv) => Error::Unexpected {
                status: rv.status(),
                body: String::new(),
                retry_after: retry_after(rv.headers()),
            },
            G::UnexpectedResponse(response) => {
                let status = response.status();
                let retry_after = retry_after(response.headers());
                match response.bytes().await {
                    Ok(body) => Error::from_response(status, retry_after, body),
                    Err(e) => Error::Transport(e),
                }
            }
        }
    }
}

/// `Retry-After` as a wait: either a number of seconds or an HTTP date (RFC 9110 §10.2.3); a
/// date already past is a zero wait.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = httpdate::parse_http_date(value).ok()?;
    Some(at.duration_since(SystemTime::now()).unwrap_or_default())
}

/// Turns a generated `send()` future into a [`Result`] over the response body.
///
/// ```ignore
/// let page = client.raw().get_firewall_zones().site_id(site).send().api().await?;
/// ```
pub trait ApiResponse<T> {
    fn api(self) -> impl Future<Output = Result<T>> + Send;
}

impl<T, E, F> ApiResponse<T> for F
where
    F: Future<Output = std::result::Result<ResponseValue<T>, progenitor_client::Error<E>>> + Send,
    T: Send,
    E: Send,
{
    async fn api(self) -> Result<T> {
        match self.await {
            Ok(value) => Ok(value.into_inner()),
            Err(err) => Err(Error::from_generated(err).await),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documented_error_body_is_decoded() {
        let body = br#"{"statusCode":404,"statusName":"NOT_FOUND","message":"Network not found","requestPath":"/v1/x","timestamp":"2026-01-01T00:00:00Z"}"#;
        let err = Error::from_response(StatusCode::NOT_FOUND, None, Bytes::from_static(body));
        assert!(err.is_not_found());
        assert_eq!(err.retry_after(), None);
        assert_eq!(
            err.to_string(),
            "404 Not Found: NOT_FOUND: Network not found"
        );
    }

    #[test]
    fn decode_debug_omits_the_body() {
        let body = Bytes::from_static(br#"{"passphrase":"hunter2"}"#);
        let source = serde_json::from_slice::<u8>(&body).unwrap_err();
        let shown = format!("{:?}", Error::Decode(body, source));
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("body_len: 24"), "{shown}");
    }

    #[test]
    fn other_bodies_are_kept_verbatim() {
        let err =
            Error::from_response(StatusCode::BAD_GATEWAY, None, Bytes::from_static(b"<html>"));
        assert!(matches!(err, Error::Unexpected { body, .. } if body == "<html>"));
    }

    #[test]
    fn retry_after_is_seconds_or_a_date() {
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
        headers.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(7)));
        let soon = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(120));
        headers.insert(reqwest::header::RETRY_AFTER, soon.parse().unwrap());
        let wait = retry_after(&headers).unwrap();
        assert!(
            wait > Duration::from_secs(100) && wait <= Duration::from_secs(120),
            "{wait:?}"
        );
        headers.insert(
            reqwest::header::RETRY_AFTER,
            "Sun, 06 Nov 1994 08:49:37 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
        headers.insert(reqwest::header::RETRY_AFTER, "soon".parse().unwrap());
        assert_eq!(retry_after(&headers), None);
        let err = Error::from_response(
            StatusCode::TOO_MANY_REQUESTS,
            Some(Duration::from_secs(7)),
            Bytes::from_static(b"slow down"),
        );
        assert!(err.is_rate_limited());
        assert_eq!(err.retry_after(), Some(Duration::from_secs(7)));
    }
}
