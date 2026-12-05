//! APNs over HTTP/2, the `/3/device/<token>` request and its answers.
//!
//! The caller attaches `authorization: bearer <provider token>`, the ES256 JWT signed with the
//! team's APNs key, and sends over HTTP/2, the only protocol APNs speaks.

use core::time::Duration;
use std::time::SystemTime;

use http::header::CONTENT_TYPE;
use http::{HeaderMap, Request, StatusCode};
use serde_json::{Map, Value, json};

use crate::answer::common;
use crate::{Answer, ENCRYPTED_FIELD, RequestError, RetryAfter, Sealed, Token};

const HEX: &[u8; 16] = b"0123456789abcdef";

/// The APNs server a token was issued by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Environment {
    /// `api.push.apple.com`, for apps signed for distribution.
    Production,
    /// `api.sandbox.push.apple.com`, for apps signed for development.
    Sandbox,
}

/// The alert a visible push shows when the device cannot decrypt it, safe to show as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Alert<'a> {
    /// The alert's title, when it has one.
    pub title: Option<&'a str>,
    /// The alert's body.
    pub body: &'a str,
}

/// The kind of push to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Push<'a> {
    /// An `alert` push at priority 10 with `mutable-content: 1`, so the app's notification
    /// service extension renders it, and its `Alert` shows when the extension cannot.
    Alert(Alert<'a>),
    /// A `background` push at priority 5 with `content-available: 1`, which shows nothing and
    /// which iOS delivers at its own discretion.
    Background,
}

/// The request for an APNs `token`, to the app whose bundle identifier is `topic`.
///
/// `sealed` goes under the payload key [`ENCRYPTED_FIELD`] beside `aps`, and a token without
/// keys gets the `aps` alone. APNs keeps the push for an unreachable device until `ttl` after
/// `now`, and a zero `ttl` asks it to try once and keep nothing.
///
/// # Errors
///
/// [`RequestError::WrongTransport`] for a token other than APNs, and [`RequestError::Invalid`]
/// when `topic` cannot sit in a header.
pub fn request(
    environment: Environment,
    topic: &str,
    token: &Token,
    sealed: Option<Sealed>,
    push: Push<'_>,
    ttl: Duration,
    now: SystemTime,
) -> Result<Request<Vec<u8>>, RequestError> {
    let Token::Apns { device_token, .. } = token else {
        return Err(RequestError::WrongTransport);
    };
    let host = match environment {
        Environment::Production => "api.push.apple.com",
        Environment::Sandbox => "api.sandbox.push.apple.com",
    };
    let mut uri = format!("https://{host}/3/device/");
    for byte in device_token {
        uri.push(char::from(HEX[usize::from(byte >> 4)]));
        uri.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    let (push_type, priority, aps) = match push {
        Push::Alert(alert) => {
            let mut content = Map::new();
            if let Some(title) = alert.title {
                content.insert("title".to_owned(), Value::from(title));
            }
            content.insert("body".to_owned(), Value::from(alert.body));
            (
                "alert",
                "10",
                json!({ "alert": content, "mutable-content": 1 }),
            )
        }
        Push::Background => ("background", "5", json!({ "content-available": 1 })),
    };
    let mut payload = Map::new();
    payload.insert("aps".to_owned(), aps);
    if let Some(sealed) = sealed {
        payload.insert(
            ENCRYPTED_FIELD.to_owned(),
            Value::from(sealed.to_base64url()),
        );
    }
    let body = Value::Object(payload).to_string().into_bytes();
    Request::post(uri)
        .header(CONTENT_TYPE, "application/json")
        .header("apns-topic", topic)
        .header("apns-push-type", push_type)
        .header("apns-priority", priority)
        .header("apns-expiration", expiration(ttl, now))
        .body(body)
        .map_err(RequestError::Invalid)
}

/// The `apns-expiration` value, Unix seconds, or 0 for no storage.
fn expiration(ttl: Duration, now: SystemTime) -> String {
    if ttl.is_zero() {
        return "0".to_owned();
    }
    let since_epoch = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    since_epoch.saturating_add(ttl.as_secs()).to_string()
}

/// What APNs's answer means, read from its status, its `Retry-After` and the `reason` of its
/// JSON body.
///
/// `BadDeviceToken`, which APNs also answers for a token of the other [`Environment`], is
/// [`Answer::TokenGone`]. `TopicDisallowed` is [`Answer::CredentialsRefused`], since the key
/// cannot reach the topic.
#[must_use]
pub fn classify(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Answer {
    if status.is_success() {
        return Answer::Accepted;
    }
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let reason = parsed
        .as_ref()
        .and_then(|value| value.get("reason"))
        .and_then(Value::as_str);
    let owned = reason.map(str::to_owned);
    match (reason, status) {
        (Some("BadDeviceToken" | "Unregistered" | "ExpiredToken"), _) | (_, StatusCode::GONE) => {
            Answer::TokenGone
        }
        (Some("DeviceTokenNotForTopic"), _) => Answer::OtherSender,
        (Some("ExpiredProviderToken"), _) => Answer::CredentialExpired,
        (Some("IdleTimeout"), _) => Answer::ProviderFailure {
            retry_after: RetryAfter::of(headers),
        },
        (Some("TopicDisallowed"), _) | (_, StatusCode::FORBIDDEN) => {
            Answer::CredentialsRefused { reason: owned }
        }
        _ => common(status, headers, owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Duration = Duration::from_secs(1_700_000_000);

    fn token() -> Token {
        Token::Apns {
            device_token: vec![0x0a, 0xff, 0x00, 0x42],
            keys: None,
        }
    }

    fn build(sealed: Option<Sealed>, push: Push<'_>, ttl: Duration) -> Request<Vec<u8>> {
        request(
            Environment::Production,
            "rs.pushups.demo",
            &token(),
            sealed,
            push,
            ttl,
            SystemTime::UNIX_EPOCH + NOW,
        )
        .expect("an APNs token")
    }

    fn body_of(request: &Request<Vec<u8>>) -> Value {
        serde_json::from_slice(request.body()).expect("a JSON body")
    }

    fn reason(status: u16, reason: &str) -> Answer {
        classify(
            StatusCode::from_u16(status).expect("a valid status"),
            &HeaderMap::new(),
            format!(r#"{{"reason":"{reason}"}}"#).as_bytes(),
        )
    }

    #[test]
    fn an_alert_push_carries_the_fallback_and_the_sealed_field() {
        let sealed = Sealed(vec![1, 2, 3]);
        let field = sealed.to_base64url();
        let alert = Alert {
            title: Some("New activity"),
            body: "Open the app to read it",
        };
        let request = build(Some(sealed), Push::Alert(alert), Duration::from_secs(60));
        assert_eq!(
            request.uri(),
            "https://api.push.apple.com/3/device/0aff0042"
        );
        let headers = request.headers();
        assert_eq!(headers["apns-topic"], "rs.pushups.demo");
        assert_eq!(headers["apns-push-type"], "alert");
        assert_eq!(headers["apns-priority"], "10");
        assert_eq!(headers["apns-expiration"], "1700000060");
        assert_eq!(headers[CONTENT_TYPE], "application/json");
        assert_eq!(
            body_of(&request),
            json!({
                "aps": {
                    "alert": { "title": "New activity", "body": "Open the app to read it" },
                    "mutable-content": 1,
                },
                "pushups": field,
            })
        );
    }

    #[test]
    fn a_background_push_without_keys_carries_aps_alone() {
        let request = build(None, Push::Background, Duration::ZERO);
        let headers = request.headers();
        assert_eq!(headers["apns-push-type"], "background");
        assert_eq!(headers["apns-priority"], "5");
        assert_eq!(headers["apns-expiration"], "0");
        assert_eq!(
            body_of(&request),
            json!({ "aps": { "content-available": 1 } })
        );
    }

    #[test]
    fn a_sandbox_token_goes_to_the_sandbox_and_an_alert_may_have_no_title() {
        let request = request(
            Environment::Sandbox,
            "rs.pushups.demo",
            &token(),
            None,
            Push::Alert(Alert {
                title: None,
                body: "\"quoted\"",
            }),
            Duration::from_secs(1),
            SystemTime::UNIX_EPOCH + NOW,
        )
        .expect("an APNs token");
        assert_eq!(
            request.uri(),
            "https://api.sandbox.push.apple.com/3/device/0aff0042"
        );
        assert_eq!(
            body_of(&request),
            json!({ "aps": { "alert": { "body": "\"quoted\"" }, "mutable-content": 1 } })
        );
    }

    #[test]
    fn another_transport_or_an_unusable_topic_is_refused() {
        let fcm = Token::Fcm {
            token: "t".to_owned(),
            keys: None,
        };
        let now = SystemTime::UNIX_EPOCH + NOW;
        assert!(matches!(
            request(
                Environment::Production,
                "t",
                &fcm,
                None,
                Push::Background,
                Duration::ZERO,
                now
            ),
            Err(RequestError::WrongTransport)
        ));
        assert!(matches!(
            request(
                Environment::Production,
                "a\nb",
                &token(),
                None,
                Push::Background,
                Duration::ZERO,
                now
            ),
            Err(RequestError::Invalid(_))
        ));
    }

    #[test]
    fn each_documented_reason_has_its_answer() {
        assert_eq!(
            classify(StatusCode::OK, &HeaderMap::new(), b""),
            Answer::Accepted
        );
        for gone in [
            (400, "BadDeviceToken"),
            (410, "Unregistered"),
            (410, "ExpiredToken"),
        ] {
            assert_eq!(reason(gone.0, gone.1), Answer::TokenGone, "{gone:?}");
        }
        assert_eq!(reason(400, "DeviceTokenNotForTopic"), Answer::OtherSender);
        assert_eq!(
            reason(403, "ExpiredProviderToken"),
            Answer::CredentialExpired
        );
        for refused in [
            (400, "TopicDisallowed"),
            (403, "InvalidProviderToken"),
            (403, "MissingProviderToken"),
            (403, "BadCertificate"),
            (403, "BadCertificateEnvironment"),
            (403, "Forbidden"),
            (403, "UnrelatedKeyIdInToken"),
            (403, "BadEnvironmentKeyIdInToken"),
        ] {
            assert_eq!(
                reason(refused.0, refused.1),
                Answer::CredentialsRefused {
                    reason: Some(refused.1.to_owned())
                },
                "{refused:?}"
            );
        }
        for throttled in ["TooManyRequests", "TooManyProviderTokenUpdates"] {
            assert_eq!(
                reason(429, throttled),
                Answer::Throttled { retry_after: None },
                "{throttled}"
            );
        }
        for failure in [
            (400, "IdleTimeout"),
            (500, "InternalServerError"),
            (503, "ServiceUnavailable"),
            (503, "Shutdown"),
        ] {
            assert_eq!(
                reason(failure.0, failure.1),
                Answer::ProviderFailure { retry_after: None },
                "{failure:?}"
            );
        }
        for malformed in [
            (400, "BadCollapseId"),
            (400, "BadExpirationDate"),
            (400, "BadMessageId"),
            (400, "BadPriority"),
            (400, "BadTopic"),
            (400, "DuplicateHeaders"),
            (400, "InvalidPushType"),
            (400, "MissingDeviceToken"),
            (400, "MissingTopic"),
            (400, "PayloadEmpty"),
            (404, "BadPath"),
            (405, "MethodNotAllowed"),
            (413, "PayloadTooLarge"),
        ] {
            assert_eq!(
                reason(malformed.0, malformed.1),
                Answer::Malformed {
                    reason: Some(malformed.1.to_owned())
                },
                "{malformed:?}"
            );
        }
    }
}
