//! The two middleware stacks every client sends through, and which failures are worth a retry.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest_metered::{Metrics, MetricsMiddleware};
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware};
use reqwest_retry::{
    Jitter, RetryTransientMiddleware, Retryable, RetryableStrategy, default_on_request_failure,
    policies::ExponentialBackoff,
};

/// HTTP-level retries for requests that are safe to repeat (everything but `POST`).
///
/// Only failures that may clear up on their own are retried: `408`, `5xx`, and connections that
/// could not be made, timed out or were reset. A `429` is not: the caller reads
/// [`Error::retry_after`](crate::Error::retry_after) and decides when to come back.
///
/// The client's timeout ([`ClientBuilder::timeout`](crate::ClientBuilder::timeout)) applies to
/// each attempt, so a call can take up to `(max_retries + 1)` timeouts plus at most
/// `max_retries * max_backoff` of waiting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryConfig {
    /// Retries after the first attempt; `0` sends every request once.
    pub max_retries: u32,
    /// Base of the exponential backoff. The wait before retry `k` (counting from 0) is drawn
    /// uniformly between half of `min_backoff` and `min_backoff * 2^k` (bounded jitter), so no
    /// retry is sent sooner than `min_backoff / 2` after the failure.
    pub min_backoff: Duration,
    /// Longest wait between two attempts: `min_backoff * 2^k` is capped at it before jitter.
    /// Values below `min_backoff` are raised to it.
    pub max_backoff: Duration,
}

impl Default for RetryConfig {
    /// Two retries, waiting between 250 ms and 2 s.
    fn default() -> Self {
        Self {
            max_retries: 2,
            min_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(2),
        }
    }
}

impl RetryConfig {
    /// No retries: every request is sent once.
    pub fn off() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }
}

/// Retry classification: `408`, `5xx` and transport connect, timeout or reset failures are
/// transient; `429`, every other `4xx` and failures inside the middleware are fatal.
pub(crate) struct Transient;

impl RetryableStrategy for Transient {
    fn handle(
        &self,
        res: &Result<reqwest::Response, reqwest_middleware::Error>,
    ) -> Option<Retryable> {
        match res {
            Ok(response) => classify_status(response.status()),
            // The default failure rules match ours (connect, timeout, reset and incomplete
            // responses are transient; middleware, builder, redirect, body and decode failures
            // are fatal). A failure they leave unclassified is not retried.
            Err(err) => default_on_request_failure(err).or(Some(Retryable::Fatal)),
        }
    }
}

fn classify_status(status: StatusCode) -> Option<Retryable> {
    if status.is_success() {
        None
    } else if status == StatusCode::REQUEST_TIMEOUT || status.is_server_error() {
        Some(Retryable::Transient)
    } else {
        Some(Retryable::Fatal)
    }
}

/// `(retrying, direct)` over the same `http` client. `retrying` retries per [`Transient`] and
/// `retry`; `direct` sends once and is what `POST` uses, so a create is never repeated by the
/// transport. With `metrics`, both record every attempt: the metrics layer sits inside the retry
/// layer, so each retry is observed and counted.
///
/// A `max_backoff` below `min_backoff` is raised to it (the backoff builder would panic on it).
pub(crate) fn stacks(
    http: reqwest::Client,
    retry: &RetryConfig,
    metrics: Option<&Metrics>,
) -> (ClientWithMiddleware, ClientWithMiddleware) {
    let retrying = ClientBuilder::new(http.clone()).with(
        RetryTransientMiddleware::new_with_policy_and_strategy(policy(retry), Transient),
    );
    let direct = ClientBuilder::new(http);
    match metrics {
        Some(metrics) => (
            retrying
                .with(MetricsMiddleware::new(metrics.clone()))
                .build(),
            direct.with(MetricsMiddleware::new(metrics.clone())).build(),
        ),
        None => (retrying.build(), direct.build()),
    }
}

fn policy(retry: &RetryConfig) -> ExponentialBackoff {
    ExponentialBackoff::builder()
        .retry_bounds(retry.min_backoff, retry.max_backoff.max(retry.min_backoff))
        // The default, full jitter, can wait 0 ms; bounded jitter keeps a floor of half the minimum.
        .jitter(Jitter::Bounded)
        .build_with_max_retries(retry.max_retries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16) -> reqwest::Response {
        http::Response::builder()
            .status(status)
            .body("")
            .unwrap()
            .into()
    }

    #[tokio::test]
    async fn classification() {
        let cases = [
            (200, None),
            (408, Some(Retryable::Transient)),
            (429, Some(Retryable::Fatal)),
            (500, Some(Retryable::Transient)),
            (404, Some(Retryable::Fatal)),
        ];
        for (status, expected) in cases {
            // `Retryable` is `PartialEq` but not `Debug`.
            assert!(
                Transient.handle(&Ok(response(status))) == expected,
                "{status}"
            );
        }
        let err = reqwest_middleware::Error::middleware(std::io::Error::other("boom"));
        assert!(Transient.handle(&Err(err)) == Some(Retryable::Fatal));
        let err = reqwest_middleware::Error::Reqwest(crate::error::connect_error().await);
        assert!(Transient.handle(&Err(err)) == Some(Retryable::Transient));
    }

    #[test]
    fn inverted_backoff_bounds_are_raised_not_a_panic() {
        let retry = RetryConfig {
            max_retries: 1,
            min_backoff: Duration::from_secs(2),
            max_backoff: Duration::from_millis(1),
        };
        let policy = policy(&retry);
        assert_eq!(policy.min_retry_interval, Duration::from_secs(2));
        assert_eq!(policy.max_retry_interval, Duration::from_secs(2));
        assert_eq!(policy.jitter, Jitter::Bounded);
        let metrics = reqwest_metered::Families::default().module("t");
        let _ = stacks(reqwest::Client::new(), &retry, Some(&metrics));
    }
}
