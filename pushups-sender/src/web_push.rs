//! Web Push, RFC 8030, the request to a subscription's endpoint and its answers. UnifiedPush
//! tokens take this form too.
//!
//! The caller attaches `Authorization: vapid t=<JWT>, k=<public key>`, RFC 8292, signed for
//! the endpoint's origin.

use core::time::Duration;

use http::header::{CONTENT_ENCODING, CONTENT_TYPE};
use http::{HeaderMap, Request, StatusCode};

use crate::answer::{common, text};
use crate::{Answer, RequestError, Sealed, Token, Visibility};

/// The request for a Web Push `token`, to its endpoint.
///
/// `sealed` is the body, with `Content-Encoding: aes128gcm`, and a push without it has an
/// empty body. [`Visibility::Visible`] sends `Urgency: high` and [`Visibility::Silent`]
/// `Urgency: normal`. The device shows what the app's rendering callback or service worker
/// returns for the push, and the push service shows nothing of its own. `ttl` is how long the
/// push service keeps it for an unreachable device, in whole seconds.
///
/// # Errors
///
/// [`RequestError::WrongTransport`] for a token other than Web Push, and
/// [`RequestError::Invalid`] when the endpoint is not a valid URI.
pub fn request(
    token: &Token,
    sealed: Option<Sealed>,
    visibility: Visibility,
    ttl: Duration,
) -> Result<Request<Vec<u8>>, RequestError> {
    let Token::WebPush { endpoint, .. } = token else {
        return Err(RequestError::WrongTransport);
    };
    let urgency = match visibility {
        Visibility::Visible => "high",
        Visibility::Silent => "normal",
    };
    let builder = Request::post(endpoint.as_str())
        .header("ttl", ttl.as_secs())
        .header("urgency", urgency);
    match sealed {
        Some(sealed) => builder
            .header(CONTENT_ENCODING, "aes128gcm")
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(sealed.into_bytes()),
        None => builder.body(Vec::new()),
    }
    .map_err(RequestError::Invalid)
}

/// What a push service's answer means, read from its status, its `Retry-After` and its body.
///
/// A 404 or 410 is [`Answer::TokenGone`]. A 401 or 403 is [`Answer::SubscriptionRefused`],
/// since RFC 8292 answers them both for an invalid VAPID signature and for a subscription made
/// under another key.
#[must_use]
pub fn classify(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Answer {
    match status {
        StatusCode::NOT_FOUND | StatusCode::GONE => Answer::TokenGone,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            Answer::SubscriptionRefused { reason: text(body) }
        }
        _ => common(status, headers, text(body)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RetryAfter;
    use http::HeaderValue;
    use http::header::RETRY_AFTER;

    fn token() -> Token {
        Token::WebPush {
            endpoint: "https://updates.push.services.mozilla.com/wpush/v2/abc".to_owned(),
            p256dh: [0; 65],
            auth: [0; 16],
            expires: None,
        }
    }

    #[test]
    fn a_visible_sealed_push_is_the_aes128gcm_body_at_high_urgency() {
        let request = request(
            &token(),
            Some(Sealed(vec![1, 2, 3])),
            Visibility::Visible,
            Duration::from_millis(86_400_900),
        )
        .expect("a Web Push token");
        assert_eq!(
            request.uri(),
            "https://updates.push.services.mozilla.com/wpush/v2/abc"
        );
        let headers = request.headers();
        assert_eq!(headers["ttl"], "86400");
        assert_eq!(headers["urgency"], "high");
        assert_eq!(headers[CONTENT_ENCODING], "aes128gcm");
        assert_eq!(headers[CONTENT_TYPE], "application/octet-stream");
        assert_eq!(request.body(), &[1, 2, 3]);
    }

    #[test]
    fn a_silent_push_without_a_seal_is_empty_at_normal_urgency() {
        let request =
            request(&token(), None, Visibility::Silent, Duration::ZERO).expect("a Web Push token");
        let headers = request.headers();
        assert_eq!(headers["ttl"], "0");
        assert_eq!(headers["urgency"], "normal");
        assert!(!headers.contains_key(CONTENT_ENCODING));
        assert_eq!(request.body().as_slice(), b"");
    }

    #[test]
    fn another_transport_is_refused() {
        let fcm = Token::Fcm {
            token: "t".to_owned(),
            keys: None,
        };
        assert!(matches!(
            request(&fcm, None, Visibility::Silent, Duration::ZERO),
            Err(RequestError::WrongTransport)
        ));
    }

    #[test]
    fn each_rfc8030_and_rfc8292_status_has_its_answer() {
        let none = HeaderMap::new();
        assert_eq!(classify(StatusCode::CREATED, &none, b""), Answer::Accepted);
        assert_eq!(classify(StatusCode::ACCEPTED, &none, b""), Answer::Accepted);
        assert_eq!(
            classify(StatusCode::NOT_FOUND, &none, b""),
            Answer::TokenGone
        );
        assert_eq!(classify(StatusCode::GONE, &none, b""), Answer::TokenGone);
        assert_eq!(
            classify(StatusCode::FORBIDDEN, &none, b"invalid JWT provided\n"),
            Answer::SubscriptionRefused {
                reason: Some("invalid JWT provided".to_owned())
            }
        );
        assert_eq!(
            classify(StatusCode::UNAUTHORIZED, &none, b""),
            Answer::SubscriptionRefused { reason: None }
        );
        assert_eq!(
            classify(StatusCode::PAYLOAD_TOO_LARGE, &none, b"too large"),
            Answer::Malformed {
                reason: Some("too large".to_owned())
            }
        );
        assert_eq!(
            classify(StatusCode::BAD_REQUEST, &none, b""),
            Answer::Malformed { reason: None }
        );
        assert_eq!(
            classify(StatusCode::SERVICE_UNAVAILABLE, &none, b""),
            Answer::ProviderFailure { retry_after: None }
        );
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(
            classify(StatusCode::TOO_MANY_REQUESTS, &headers, b""),
            Answer::Throttled {
                retry_after: Some(RetryAfter::Delay(Duration::from_secs(120)))
            }
        );
    }
}
