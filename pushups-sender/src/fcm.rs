//! FCM HTTP v1, the `messages:send` request and its answers.
//!
//! The caller attaches `Authorization: Bearer <OAuth access token>`, minted from the service
//! account of the Firebase project.

use core::time::Duration;

use http::header::CONTENT_TYPE;
use http::{HeaderMap, Request, StatusCode};
use serde_json::{Map, Value, json};

use crate::answer::common;
use crate::{Answer, ENCRYPTED_FIELD, RequestError, RetryAfter, Sealed, Token, Visibility};

const FCM_ERROR: &str = "type.googleapis.com/google.firebase.fcm.v1.FcmError";
const BAD_REQUEST: &str = "type.googleapis.com/google.rpc.BadRequest";
const TOKEN_FIELD: &str = "message.token";

/// The `messages:send` request of Firebase project `project_id` for an FCM `token`.
///
/// The push is a data message, `sealed` under the data key [`ENCRYPTED_FIELD`], or no data
/// for a token without keys. [`Visibility::Visible`] sends it at high priority and
/// [`Visibility::Silent`] at normal priority. The device shows what the app's rendering
/// callback returns for it, and FCM shows nothing of its own. `ttl` is how long FCM keeps it
/// for an unreachable device.
///
/// # Errors
///
/// [`RequestError::WrongTransport`] for a token other than FCM, and [`RequestError::Invalid`]
/// when `project_id` cannot sit in a URI.
pub fn request(
    project_id: &str,
    token: &Token,
    sealed: Option<Sealed>,
    visibility: Visibility,
    ttl: Duration,
) -> Result<Request<Vec<u8>>, RequestError> {
    let Token::Fcm { token, .. } = token else {
        return Err(RequestError::WrongTransport);
    };
    let priority = match visibility {
        Visibility::Visible => "HIGH",
        Visibility::Silent => "NORMAL",
    };
    let mut message = Map::new();
    message.insert("token".to_owned(), Value::from(token.as_str()));
    message.insert(
        "android".to_owned(),
        json!({ "priority": priority, "ttl": duration(ttl) }),
    );
    if let Some(sealed) = sealed {
        let mut data = Map::new();
        data.insert(
            ENCRYPTED_FIELD.to_owned(),
            Value::from(sealed.to_base64url()),
        );
        message.insert("data".to_owned(), Value::Object(data));
    }
    let body = json!({ "message": message }).to_string().into_bytes();
    Request::post(format!(
        "https://fcm.googleapis.com/v1/projects/{project_id}/messages:send"
    ))
    .header(CONTENT_TYPE, "application/json")
    .body(body)
    .map_err(RequestError::Invalid)
}

/// A protobuf JSON `Duration`, seconds with up to nine fractional digits and an `s`.
fn duration(ttl: Duration) -> String {
    match ttl.subsec_nanos() {
        0 => format!("{}s", ttl.as_secs()),
        nanos => format!("{}.{nanos:09}s", ttl.as_secs()),
    }
}

/// What FCM's answer to a `messages:send` request means, read from its status, its
/// `Retry-After` and the `FcmError` code of its JSON body.
///
/// An `INVALID_ARGUMENT` naming the registration token is [`Answer::TokenGone`], and any other
/// is [`Answer::Malformed`]. A 401 without an `FcmError` code is [`Answer::CredentialExpired`],
/// the OAuth token's expiry.
#[must_use]
pub fn classify(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Answer {
    if status.is_success() {
        return Answer::Accepted;
    }
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let error = parsed.as_ref().and_then(|value| value.get("error"));
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str);
    let details = error
        .and_then(|error| error.get("details"))
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let code = details
        .iter()
        .find(|detail| detail.get("@type").and_then(Value::as_str) == Some(FCM_ERROR))
        .and_then(|detail| detail.get("errorCode"))
        .and_then(Value::as_str);
    let reason = message.map(str::to_owned);
    match (code, status) {
        (Some("UNREGISTERED"), _) => Answer::TokenGone,
        (Some("SENDER_ID_MISMATCH" | "THIRD_PARTY_PERMISSION_DENIED"), _) => Answer::OtherSender,
        (Some("THIRD_PARTY_AUTH_ERROR"), _) => Answer::CredentialsRefused { reason },
        (Some("QUOTA_EXCEEDED"), _) => Answer::Throttled {
            retry_after: RetryAfter::of(headers),
        },
        (Some("UNAVAILABLE" | "INTERNAL"), _) => Answer::ProviderFailure {
            retry_after: RetryAfter::of(headers),
        },
        (Some("INVALID_ARGUMENT"), _) | (_, StatusCode::BAD_REQUEST)
            if names_token(details, message) =>
        {
            Answer::TokenGone
        }
        (_, StatusCode::UNAUTHORIZED) => Answer::CredentialExpired,
        (_, StatusCode::FORBIDDEN) => Answer::CredentialsRefused { reason },
        _ => common(status, headers, reason),
    }
}

/// Whether an `INVALID_ARGUMENT` blames the registration token, by a field violation on
/// `message.token` or by the message Firebase documents for an invalid token.
fn names_token(details: &[Value], message: Option<&str>) -> bool {
    let violation = details
        .iter()
        .filter(|detail| detail.get("@type").and_then(Value::as_str) == Some(BAD_REQUEST))
        .filter_map(|detail| detail.get("fieldViolations").and_then(Value::as_array))
        .flatten()
        .any(|violation| violation.get("field").and_then(Value::as_str) == Some(TOKEN_FIELD));
    violation || message.is_some_and(|message| message.contains("registration token"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use http::header::RETRY_AFTER;
    use pushups_token::EncryptionKeys;

    fn token() -> Token {
        Token::Fcm {
            token: "fcm-registration-token".to_owned(),
            keys: None,
        }
    }

    fn body_of(request: &Request<Vec<u8>>) -> Value {
        serde_json::from_slice(request.body()).expect("a JSON body")
    }

    /// The error body of the HTTP v1 API, with an `FcmError` code when one is given.
    fn error(status: u16, grpc: &str, message: &str, code: Option<&str>) -> Vec<u8> {
        let details: Vec<Value> = code
            .map(|code| json!({ "@type": FCM_ERROR, "errorCode": code }))
            .into_iter()
            .collect();
        serde_json::to_vec(&json!({
            "error": { "code": status, "message": message, "status": grpc, "details": details }
        }))
        .expect("a JSON value always serialises")
    }

    fn classify_error(status: u16, grpc: &str, message: &str, code: Option<&str>) -> Answer {
        classify(
            StatusCode::from_u16(status).expect("a valid status"),
            &HeaderMap::new(),
            &error(status, grpc, message, code),
        )
    }

    #[test]
    fn a_visible_sealed_push_is_a_high_priority_data_message() {
        let keys = EncryptionKeys {
            p256dh: [0; 65],
            auth: [0; 16],
        };
        let sealed = Sealed(vec![1, 2, 3]);
        let field = sealed.to_base64url();
        let request = request(
            "demo-project",
            &Token::Fcm {
                token: "fcm-registration-token".to_owned(),
                keys: Some(keys),
            },
            Some(sealed),
            Visibility::Visible,
            Duration::from_secs(3600),
        )
        .expect("an FCM token");
        assert_eq!(request.method(), http::Method::POST);
        assert_eq!(
            request.uri(),
            "https://fcm.googleapis.com/v1/projects/demo-project/messages:send"
        );
        assert_eq!(request.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(
            body_of(&request),
            json!({ "message": {
                "token": "fcm-registration-token",
                "data": { "pushups": field },
                "android": { "priority": "HIGH", "ttl": "3600s" },
            }})
        );
    }

    #[test]
    fn a_silent_keyless_push_carries_no_data_at_normal_priority() {
        let request = request(
            "demo-project",
            &token(),
            None,
            Visibility::Silent,
            Duration::from_millis(1500),
        )
        .expect("an FCM token");
        assert_eq!(
            body_of(&request),
            json!({ "message": {
                "token": "fcm-registration-token",
                "android": { "priority": "NORMAL", "ttl": "1.500000000s" },
            }})
        );
    }

    #[test]
    fn another_transport_or_an_unusable_project_is_refused() {
        let web_push = Token::WebPush {
            endpoint: "https://push.example/".to_owned(),
            p256dh: [0; 65],
            auth: [0; 16],
            expires: None,
        };
        assert!(matches!(
            request("p", &web_push, None, Visibility::Silent, Duration::ZERO),
            Err(RequestError::WrongTransport)
        ));
        assert!(matches!(
            request("a b", &token(), None, Visibility::Silent, Duration::ZERO),
            Err(RequestError::Invalid(_))
        ));
    }

    #[test]
    fn each_documented_error_code_has_its_answer() {
        assert_eq!(
            classify(StatusCode::OK, &HeaderMap::new(), br#"{"name":"m"}"#),
            Answer::Accepted
        );
        assert_eq!(
            classify_error(
                404,
                "NOT_FOUND",
                "Requested entity was not found.",
                Some("UNREGISTERED")
            ),
            Answer::TokenGone
        );
        assert_eq!(
            classify_error(
                403,
                "PERMISSION_DENIED",
                "SenderId mismatch",
                Some("SENDER_ID_MISMATCH")
            ),
            Answer::OtherSender
        );
        assert_eq!(
            classify_error(
                403,
                "PERMISSION_DENIED",
                "denied",
                Some("THIRD_PARTY_PERMISSION_DENIED")
            ),
            Answer::OtherSender
        );
        assert_eq!(
            classify_error(
                401,
                "UNAUTHENTICATED",
                "Auth error from APNS or Web Push Service",
                Some("THIRD_PARTY_AUTH_ERROR")
            ),
            Answer::CredentialsRefused {
                reason: Some("Auth error from APNS or Web Push Service".to_owned())
            }
        );
        assert_eq!(
            classify_error(503, "UNAVAILABLE", "overloaded", Some("UNAVAILABLE")),
            Answer::ProviderFailure { retry_after: None }
        );
        assert_eq!(
            classify_error(500, "INTERNAL", "internal", Some("INTERNAL")),
            Answer::ProviderFailure { retry_after: None }
        );
        assert_eq!(
            classify_error(
                401,
                "UNAUTHENTICATED",
                "Request had invalid authentication credentials.",
                None
            ),
            Answer::CredentialExpired
        );
        assert_eq!(
            classify_error(
                403,
                "PERMISSION_DENIED",
                "Permission 'cloudmessaging.messages.create' denied",
                None
            ),
            Answer::CredentialsRefused {
                reason: Some("Permission 'cloudmessaging.messages.create' denied".to_owned())
            }
        );
    }

    #[test]
    fn a_quota_answer_carries_its_retry_after() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("60"));
        assert_eq!(
            classify(
                StatusCode::TOO_MANY_REQUESTS,
                &headers,
                &error(429, "RESOURCE_EXHAUSTED", "quota", Some("QUOTA_EXCEEDED")),
            ),
            Answer::Throttled {
                retry_after: Some(RetryAfter::Delay(Duration::from_secs(60)))
            }
        );
    }

    #[test]
    fn an_invalid_argument_is_token_gone_only_when_it_names_the_token() {
        // Firebase's documented answer to an invalid registration token.
        assert_eq!(
            classify_error(
                400,
                "INVALID_ARGUMENT",
                "The registration token is not a valid FCM registration token",
                Some("INVALID_ARGUMENT"),
            ),
            Answer::TokenGone
        );
        let violation = serde_json::to_vec(&json!({ "error": {
            "code": 400,
            "message": "Request contains an invalid argument.",
            "status": "INVALID_ARGUMENT",
            "details": [
                { "@type": FCM_ERROR, "errorCode": "INVALID_ARGUMENT" },
                { "@type": BAD_REQUEST, "fieldViolations": [
                    { "field": "message.token", "description": "Invalid registration token" }
                ]},
            ],
        }}))
        .expect("a JSON value always serialises");
        assert_eq!(
            classify(StatusCode::BAD_REQUEST, &HeaderMap::new(), &violation),
            Answer::TokenGone
        );
        // Firebase's documented answer to an invalid data value.
        let data = serde_json::to_vec(&json!({ "error": {
            "code": 400,
            "message": "Invalid value at 'message.data[0].value' (TYPE_STRING), 12",
            "status": "INVALID_ARGUMENT",
            "details": [
                { "@type": BAD_REQUEST, "fieldViolations": [
                    { "field": "message.data[0].value", "description": "Invalid value" }
                ]},
            ],
        }}))
        .expect("a JSON value always serialises");
        assert_eq!(
            classify(StatusCode::BAD_REQUEST, &HeaderMap::new(), &data),
            Answer::Malformed {
                reason: Some(
                    "Invalid value at 'message.data[0].value' (TYPE_STRING), 12".to_owned()
                )
            }
        );
    }

    #[test]
    fn an_unreadable_body_falls_back_on_the_status() {
        assert_eq!(
            classify(StatusCode::BAD_GATEWAY, &HeaderMap::new(), b"<html>"),
            Answer::ProviderFailure { retry_after: None }
        );
        assert_eq!(
            classify(StatusCode::UNAUTHORIZED, &HeaderMap::new(), b""),
            Answer::CredentialExpired
        );
        assert_eq!(
            classify(StatusCode::PAYLOAD_TOO_LARGE, &HeaderMap::new(), b""),
            Answer::Malformed { reason: None }
        );
    }
}
