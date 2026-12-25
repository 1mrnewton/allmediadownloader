use std::time::Duration;

use reqwest::{Method, StatusCode, header::HeaderMap};

/// When and how long to wait before retrying a request.
///
/// What is retried depends on the method, because repeating a request that the
/// server already acted on can do the action twice:
///
/// - `GET`, `HEAD` and `OPTIONS` change nothing on the server. They are
///   retried after every temporary failure: the statuses of
///   [`RetryPolicy::is_retryable_status`] and the errors of
///   [`RetryPolicy::is_retryable_error`].
/// - Any other method (`POST`, `PUT`, `DELETE`...) is retried only when the
///   server cannot have acted on it: the connection could not be made, or the
///   reply was 429 or 503, which turn a request away. Once the server has
///   answered with a redirect it has acted, and nothing is repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total tries including the first one. `1` disables retries.
    pub max_attempts: u32,
    /// Wait before the first retry; doubles each time.
    pub base_delay: Duration,
    /// Upper bound for any single wait, including `Retry-After`.
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    pub const NONE: Self = Self {
        max_attempts: 1,
        base_delay: Duration::ZERO,
        max_delay: Duration::ZERO,
    };

    /// Statuses that are usually temporary.
    pub fn is_retryable_status(status: StatusCode) -> bool {
        matches!(
            status,
            StatusCode::REQUEST_TIMEOUT
                | StatusCode::TOO_MANY_REQUESTS
                | StatusCode::INTERNAL_SERVER_ERROR
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT
        )
    }

    /// Transport failures worth retrying. Builder or decode errors are bugs
    /// and won't fix themselves, so they are not retried.
    pub fn is_retryable_error(err: &reqwest::Error) -> bool {
        err.is_timeout() || err.is_connect() || err.is_request() || err.is_body()
    }

    /// Whether a `method` request may be sent again after a `status` reply.
    pub(crate) fn repeats_after_status(method: &Method, status: StatusCode) -> bool {
        if changes_nothing(method) {
            return Self::is_retryable_status(status);
        }
        matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        )
    }

    /// Whether a `method` request may be sent again after `err`.
    pub(crate) fn repeats_after_error(method: &Method, err: &reqwest::Error) -> bool {
        if changes_nothing(method) {
            return Self::is_retryable_error(err);
        }
        err.is_connect()
    }

    /// Whether a `method` request may be sent again once a redirect was followed.
    pub(crate) fn repeats_after_redirect(method: &Method) -> bool {
        changes_nothing(method)
    }

    /// Wait before retry number `retry` (1 = first retry). Uses the server's
    /// `Retry-After` (in seconds) when present, capped at `max_delay`.
    pub fn delay(&self, retry: u32, headers: Option<&HeaderMap>) -> Duration {
        if let Some(secs) = headers.and_then(retry_after_secs) {
            return Duration::from_secs(secs).min(self.max_delay);
        }
        let factor = 2u32.saturating_pow(retry.saturating_sub(1));
        self.base_delay.saturating_mul(factor).min(self.max_delay)
    }
}

/// Methods that only read, so sending one twice does no harm.
fn changes_nothing(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Parses `Retry-After: <seconds>`. The HTTP-date form is rare for the sites
/// we talk to and isn't worth a date parser; it falls back to backoff.
fn retry_after_secs(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use reqwest::header::{HeaderValue, RETRY_AFTER};

    use super::*;

    fn policy() -> RetryPolicy {
        RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(1),
        }
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let p = policy();
        assert_eq!(p.delay(1, None), Duration::from_millis(100));
        assert_eq!(p.delay(2, None), Duration::from_millis(200));
        assert_eq!(p.delay(3, None), Duration::from_millis(400));
        assert_eq!(p.delay(4, None), Duration::from_millis(800));
        assert_eq!(p.delay(5, None), Duration::from_secs(1));
        assert_eq!(p.delay(60, None), Duration::from_secs(1), "no overflow");
    }

    #[test]
    fn retry_after_wins_but_is_capped() {
        let p = policy();
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, HeaderValue::from_static("0"));
        assert_eq!(p.delay(3, Some(&h)), Duration::ZERO);
        h.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(p.delay(1, Some(&h)), Duration::from_secs(1));
    }

    #[test]
    fn http_date_retry_after_falls_back_to_backoff() {
        let p = policy();
        let mut h = HeaderMap::new();
        h.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(p.delay(2, Some(&h)), Duration::from_millis(200));
    }

    #[test]
    fn retryable_statuses() {
        assert!(RetryPolicy::is_retryable_status(
            StatusCode::TOO_MANY_REQUESTS
        ));
        assert!(RetryPolicy::is_retryable_status(
            StatusCode::SERVICE_UNAVAILABLE
        ));
        assert!(!RetryPolicy::is_retryable_status(StatusCode::NOT_FOUND));
        assert!(!RetryPolicy::is_retryable_status(StatusCode::FORBIDDEN));
    }
    #[test]
    fn only_reading_methods_are_repeated_after_any_temporary_status() {
        let repeats = RetryPolicy::repeats_after_status;
        for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
            assert!(repeats(&method, StatusCode::INTERNAL_SERVER_ERROR));
            assert!(repeats(&method, StatusCode::TOO_MANY_REQUESTS));
            assert!(!repeats(&method, StatusCode::NOT_FOUND));
        }
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(repeats(&method, StatusCode::TOO_MANY_REQUESTS));
            assert!(repeats(&method, StatusCode::SERVICE_UNAVAILABLE));
            assert!(!repeats(&method, StatusCode::REQUEST_TIMEOUT));
            assert!(!repeats(&method, StatusCode::INTERNAL_SERVER_ERROR));
            assert!(!repeats(&method, StatusCode::BAD_GATEWAY));
            assert!(!repeats(&method, StatusCode::GATEWAY_TIMEOUT));
        }
    }
}
