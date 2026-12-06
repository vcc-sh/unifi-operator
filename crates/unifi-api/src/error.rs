//! One error type over the generated client's, with the console's error body decoded.

use std::fmt;

use bytes::Bytes;
use progenitor_client::ResponseValue;
use reqwest::StatusCode;

use crate::types::ErrorMessage;

/// Errors from building a client or calling the API.
#[derive(thiserror::Error)]
pub enum Error {
    /// The console answered with an error it described (the documented `Error Message` body).
    #[error("{status}: {}", describe(.body))]
    Api {
        status: StatusCode,
        body: Box<ErrorMessage>,
    },
    /// The console answered with a status the document does not list and a body that is not an
    /// error message.
    #[error("unexpected response {status}: {body}")]
    Unexpected { status: StatusCode, body: String },
    /// A request could not be built (bad parameter value).
    #[error("invalid request: {0}")]
    InvalidRequest(String),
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
            Error::Api { status, body } => f
                .debug_struct("Api")
                .field("status", status)
                .field("body", body)
                .finish(),
            Error::Unexpected { status, body } => f
                .debug_struct("Unexpected")
                .field("status", status)
                .field("body", body)
                .finish(),
            Error::InvalidRequest(s) => f.debug_tuple("InvalidRequest").field(s).finish(),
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

    /// Classify a non-success response by its body.
    pub(crate) fn from_response(status: StatusCode, body: Bytes) -> Self {
        match serde_json::from_slice::<ErrorMessage>(&body) {
            Ok(message) if message.message.is_some() || message.status_code.is_some() => {
                Error::Api {
                    status,
                    body: Box::new(message),
                }
            }
            _ => Error::Unexpected {
                status,
                body: String::from_utf8_lossy(&body).into_owned(),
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
            },
            G::UnexpectedResponse(response) => {
                let status = response.status();
                match response.bytes().await {
                    Ok(body) => Error::from_response(status, body),
                    Err(e) => Error::Transport(e),
                }
            }
        }
    }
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
        let err = Error::from_response(StatusCode::NOT_FOUND, Bytes::from_static(body));
        assert!(err.is_not_found());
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
        let err = Error::from_response(StatusCode::BAD_GATEWAY, Bytes::from_static(b"<html>"));
        assert!(matches!(err, Error::Unexpected { body, .. } if body == "<html>"));
    }
}
