use std::time::{Duration, SystemTime};

use http::header::RETRY_AFTER;
use http::{HeaderMap, StatusCode};

/// What a provider's answer to one push means for the server, read by each transport's
/// `classify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The provider took the push.
    Accepted,
    /// The token no longer reaches a device, and no later push to it will.
    TokenGone,
    /// The token belongs to another sender, so none of this server's credentials reach it.
    OtherSender,
    /// The push service refused this server for this one subscription, either because the
    /// server's VAPID signature or claims are invalid or because the subscription was made under
    /// another VAPID key. Only Web Push answers it, since no push service's 401 or 403 tells the
    /// two apart.
    SubscriptionRefused {
        /// The push service's own words, when it gave any.
        reason: Option<String>,
    },
    /// The provider limits the rate of pushes, to this token or from this server.
    Throttled {
        /// When the provider allows the next try, when it said.
        retry_after: Option<RetryAfter>,
    },
    /// The provider failed on its side, and the same push may succeed later.
    ProviderFailure {
        /// When the provider allows the next try, when it said.
        retry_after: Option<RetryAfter>,
    },
    /// The access credential expired or was not accepted. A freshly minted one may succeed, and
    /// one answered this way too means the credentials are refused.
    CredentialExpired,
    /// The provider refused the server's credentials.
    CredentialsRefused {
        /// The provider's own words, when it gave any.
        reason: Option<String>,
    },
    /// The provider refused the request itself, a defect of the server's request.
    Malformed {
        /// The provider's own words, when it gave any.
        reason: Option<String>,
    },
}

/// A provider's `Retry-After`, RFC 9110 section 10.2.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RetryAfter {
    /// A delay counted from the answer.
    Delay(Duration),
    /// A time.
    At(SystemTime),
}

impl RetryAfter {
    /// The `Retry-After` header of an answer, either form, when it parses.
    pub(crate) fn of(headers: &HeaderMap) -> Option<Self> {
        let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
        if let Ok(seconds) = value.parse::<u64>() {
            return Some(Self::Delay(Duration::from_secs(seconds)));
        }
        httpdate::parse_http_date(value).ok().map(Self::At)
    }
}

/// The answer every transport gives the same meaning, a success, throttling, a provider
/// failure, or a request the provider refused.
pub(crate) fn common(status: StatusCode, headers: &HeaderMap, reason: Option<String>) -> Answer {
    if status.is_success() {
        Answer::Accepted
    } else if status == StatusCode::TOO_MANY_REQUESTS {
        Answer::Throttled {
            retry_after: RetryAfter::of(headers),
        }
    } else if status.is_server_error() {
        Answer::ProviderFailure {
            retry_after: RetryAfter::of(headers),
        }
    } else {
        Answer::Malformed { reason }
    }
}

/// A non-empty UTF-8 body, trimmed, as the provider's own words.
pub(crate) fn text(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn retry_after(value: &'static str) -> Option<RetryAfter> {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static(value));
        RetryAfter::of(&headers)
    }

    #[test]
    fn a_retry_after_reads_either_rfc9110_form() {
        assert_eq!(
            retry_after("120"),
            Some(RetryAfter::Delay(Duration::from_secs(120)))
        );
        assert_eq!(
            retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(RetryAfter::At(
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_445_412_480)
            ))
        );
        assert_eq!(retry_after("soon"), None);
        assert_eq!(RetryAfter::of(&HeaderMap::new()), None);
    }
}
