use std::time::{Duration, SystemTime};

use reqwest::{
    Method, StatusCode,
    header::{DATE, HeaderMap, RETRY_AFTER},
};

use crate::{NetError, ProxyFailure, date::parse_http_date};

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
///
/// A proxy that wants another user name and password
/// ([`ProxyFailure::LoginRequired`]) is not asked again, whatever the method.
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
    pub(crate) fn repeats_after_error(method: &Method, err: &NetError) -> bool {
        let err = match err {
            // The next try would bring the same user name and password.
            NetError::Proxy {
                failure: ProxyFailure::LoginRequired,
                ..
            } => return false,
            NetError::Transport(e)
            | NetError::Proxy {
                source: Some(e), ..
            } => e,
            _ => return false,
        };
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
    /// `Retry-After` (seconds or a date) when present, capped at `max_delay`.
    pub fn delay(&self, retry: u32, headers: Option<&HeaderMap>) -> Duration {
        if let Some(wait) = headers.and_then(retry_after) {
            return wait.min(self.max_delay);
        }
        let factor = 2u32.saturating_pow(retry.saturating_sub(1));
        self.base_delay.saturating_mul(factor).min(self.max_delay)
    }
}

/// Methods that only read, so sending one twice does no harm.
fn changes_nothing(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The wait a server asks for in `Retry-After`, given in seconds or as a date.
/// A date that has passed means no wait.
///
/// A date is compared with the reply's own `Date` when it has one, so a wrong
/// clock on this machine doesn't matter.
pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let text = |name| headers.get(name)?.to_str().ok().map(str::trim);
    let value = text(RETRY_AFTER)?;
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let until = parse_http_date(value)?;
    let now = text(DATE)
        .and_then(parse_http_date)
        .unwrap_or_else(SystemTime::now);
    Some(until.duration_since(now).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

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

    fn headers(retry_after: &'static str, date: Option<&'static str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, HeaderValue::from_static(retry_after));
        if let Some(date) = date {
            h.insert(DATE, HeaderValue::from_static(date));
        }
        h
    }

    #[test]
    fn retry_after_date_counts_from_the_date_of_the_reply() {
        let h = headers(
            "Wed, 21 Oct 2015 07:28:30 GMT",
            Some("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(retry_after(&h), Some(Duration::from_secs(30)));
        assert_eq!(policy().delay(1, Some(&h)), Duration::from_secs(1));
    }

    #[test]
    fn retry_after_date_counts_from_now_without_a_date_header() {
        let h = headers("Fri, 31 Dec 9999 23:59:59 GMT", None);
        assert!(retry_after(&h).unwrap() > Duration::from_secs(1_000_000));
        assert_eq!(policy().delay(1, Some(&h)), Duration::from_secs(1));

        let past = headers("Wed, 21 Oct 2015 07:28:00 GMT", None);
        assert_eq!(retry_after(&past), Some(Duration::ZERO));
    }

    #[test]
    fn unreadable_retry_after_falls_back_to_backoff() {
        for value in ["soon", "-5", "1.5", ""] {
            let h = headers(value, None);
            assert_eq!(retry_after(&h), None, "{value:?}");
            assert_eq!(policy().delay(2, Some(&h)), Duration::from_millis(200));
        }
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
