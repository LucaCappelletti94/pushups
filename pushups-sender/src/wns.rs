//! WNS, the raw notification posted to a channel URI and its answers.
//!
//! The caller attaches `Authorization: Bearer <access token>`, the token WNS's OAuth endpoint
//! grants the app's client credentials.

use core::time::Duration;

use http::header::CONTENT_TYPE;
use http::{HeaderMap, Request, StatusCode};

use crate::answer::common;
use crate::{Answer, RequestError, RetryAfter, Sealed, Token};

/// The raw notification for a WNS `token`, to its channel URI.
///
/// The body is `sealed`'s [`Sealed::wns_body`], or `{}` for a token without keys, the payload
/// an FCM push without data gives the app. WNS has no visible raw notification, and the
/// device shows what the app's rendering callback returns for it. A non-zero `ttl` asks WNS to
/// cache the push for an offline device that long, in whole seconds, and a zero `ttl` asks it
/// to cache nothing.
///
/// # Errors
///
/// [`RequestError::WrongTransport`] for a token other than WNS, and
/// [`RequestError::Invalid`] when the channel URI is not a valid URI.
pub fn request(
    token: &Token,
    sealed: Option<Sealed>,
    ttl: Duration,
) -> Result<Request<Vec<u8>>, RequestError> {
    let Token::Wns { channel_uri, .. } = token else {
        return Err(RequestError::WrongTransport);
    };
    let body = sealed.map_or_else(|| b"{}".to_vec(), |sealed| sealed.wns_body().into_bytes());
    let builder = Request::post(channel_uri.as_str())
        .header("x-wns-type", "wns/raw")
        .header(CONTENT_TYPE, "application/octet-stream");
    // WNS refuses a TTL beside the no-cache policy.
    let builder = match ttl.as_secs() {
        0 => builder.header("x-wns-cache-policy", "no-cache"),
        seconds => builder
            .header("x-wns-cache-policy", "cache")
            .header("x-wns-ttl", seconds),
    };
    builder.body(body).map_err(RequestError::Invalid)
}

/// What WNS's answer means, read from its status, its `Retry-After`, its `X-WNS-Status` and
/// its `X-WNS-Error-Description`.
///
/// A 401 is [`Answer::CredentialExpired`], WNS's answer to an expired access token. A 403,
/// which WNS answers only to an authenticated server, is [`Answer::OtherSender`].
#[must_use]
pub fn classify(status: StatusCode, headers: &HeaderMap, _body: &[u8]) -> Answer {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    if header("x-wns-status") == Some("channelthrottled") || status == StatusCode::NOT_ACCEPTABLE {
        return Answer::Throttled {
            retry_after: RetryAfter::of(headers),
        };
    }
    match status {
        StatusCode::NOT_FOUND | StatusCode::GONE => Answer::TokenGone,
        StatusCode::UNAUTHORIZED => Answer::CredentialExpired,
        StatusCode::FORBIDDEN => Answer::OtherSender,
        _ => common(
            status,
            headers,
            header("x-wns-error-description").map(str::to_owned),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use http::header::RETRY_AFTER;
    use std::time::SystemTime;

    fn token() -> Token {
        Token::Wns {
            channel_uri: "https://wns2-par02p.notify.windows.com/w/?token=abc".to_owned(),
            expires: SystemTime::UNIX_EPOCH,
            keys: None,
        }
    }

    #[test]
    fn a_sealed_push_is_the_raw_envelope_cached_for_its_ttl() {
        let sealed = Sealed(vec![1, 2, 3]);
        let body = sealed.wns_body();
        let request =
            request(&token(), Some(sealed), Duration::from_secs(600)).expect("a WNS token");
        assert_eq!(
            request.uri(),
            "https://wns2-par02p.notify.windows.com/w/?token=abc"
        );
        let headers = request.headers();
        assert_eq!(headers["x-wns-type"], "wns/raw");
        assert_eq!(headers[CONTENT_TYPE], "application/octet-stream");
        assert_eq!(headers["x-wns-cache-policy"], "cache");
        assert_eq!(headers["x-wns-ttl"], "600");
        assert_eq!(request.body(), body.as_bytes());
    }

    #[test]
    fn a_keyless_push_without_ttl_is_uncached_and_carries_no_ttl() {
        let request = request(&token(), None, Duration::from_millis(999)).expect("a WNS token");
        let headers = request.headers();
        assert_eq!(headers["x-wns-cache-policy"], "no-cache");
        assert!(!headers.contains_key("x-wns-ttl"));
        assert_eq!(request.body(), b"{}");
    }

    #[test]
    fn another_transport_is_refused() {
        let fcm = Token::Fcm {
            token: "t".to_owned(),
            keys: None,
        };
        assert!(matches!(
            request(&fcm, None, Duration::ZERO),
            Err(RequestError::WrongTransport)
        ));
    }

    #[test]
    fn each_documented_status_has_its_answer() {
        let none = HeaderMap::new();
        assert_eq!(classify(StatusCode::OK, &none, b""), Answer::Accepted);
        assert_eq!(
            classify(StatusCode::NOT_FOUND, &none, b""),
            Answer::TokenGone
        );
        assert_eq!(classify(StatusCode::GONE, &none, b""), Answer::TokenGone);
        assert_eq!(
            classify(StatusCode::UNAUTHORIZED, &none, b""),
            Answer::CredentialExpired
        );
        assert_eq!(
            classify(StatusCode::FORBIDDEN, &none, b""),
            Answer::OtherSender
        );
        assert_eq!(
            classify(StatusCode::INTERNAL_SERVER_ERROR, &none, b""),
            Answer::ProviderFailure { retry_after: None }
        );
        let mut described = HeaderMap::new();
        described.insert(
            "x-wns-error-description",
            HeaderValue::from_static("Ttl value conflicts with X-WNS-Cache-Policy."),
        );
        assert_eq!(
            classify(StatusCode::BAD_REQUEST, &described, b""),
            Answer::Malformed {
                reason: Some("Ttl value conflicts with X-WNS-Cache-Policy.".to_owned())
            }
        );
        assert_eq!(
            classify(StatusCode::PAYLOAD_TOO_LARGE, &none, b""),
            Answer::Malformed { reason: None }
        );
    }

    #[test]
    fn a_throttled_channel_carries_its_retry_after() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("30"));
        assert_eq!(
            classify(StatusCode::NOT_ACCEPTABLE, &headers, b""),
            Answer::Throttled {
                retry_after: Some(RetryAfter::Delay(Duration::from_secs(30)))
            }
        );
        let mut status = HeaderMap::new();
        status.insert("x-wns-status", HeaderValue::from_static("channelthrottled"));
        assert_eq!(
            classify(StatusCode::OK, &status, b""),
            Answer::Throttled { retry_after: None }
        );
    }
}
