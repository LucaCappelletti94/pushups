# pushups-sender

[![CI](https://github.com/LucaCappelletti94/pushups/actions/workflows/ci.yml/badge.svg)](https://github.com/LucaCappelletti94/pushups/actions/workflows/ci.yml)
[![docs.rs](https://docs.rs/pushups-sender/badge.svg)](https://docs.rs/pushups-sender)
[![crates.io](https://img.shields.io/crates/v/pushups-sender.svg)](https://crates.io/crates/pushups-sender)
[![MSRV](https://img.shields.io/badge/MSRV-1.88-blue)](https://blog.rust-lang.org/2025/06/26/Rust-1.88.0/)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](https://github.com/LucaCappelletti94/pushups/blob/main/LICENSE)

The app's server half of pushups' encrypted pushes. [`encrypt_padded`] seals a plaintext for a [`Token`]'s keys as the RFC 8291 `aes128gcm` body, padded so every push has one length. [`fcm`], [`apns`], [`web_push`] and [`wns`] build each transport's [`http::Request`] around it, which the server signs with its own credential and sends with its own client, and read the provider's answer into an [`Answer`].

```rust
use std::time::Duration;

use pushups_sender::http::{HeaderMap, StatusCode};
use pushups_sender::{encrypt_padded, fcm, Answer, EncryptionKeys, Token, Visibility};
use pushups_token::base64url;

// The keys of the RFC 8291 section 5 test vector.
let keys = EncryptionKeys {
    p256dh: base64url::decode(
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
    )
    .unwrap()
    .try_into()
    .unwrap(),
    auth: base64url::decode("BTBZMqHH6r4Tts7J_aSIgg").unwrap().try_into().unwrap(),
};
let token = Token::Fcm {
    token: "fcm-registration-token".to_owned(),
    keys: Some(keys),
};
let sealed = encrypt_padded(&token, b"When I grow up, I want to be a watermelon", 2048).unwrap();
let request = fcm::request(
    "my-project",
    &token,
    Some(sealed),
    Visibility::Visible,
    Duration::from_secs(3600),
)
.unwrap();
assert_eq!(request.uri(), "https://fcm.googleapis.com/v1/projects/my-project/messages:send");

let unregistered = br#"{"error":{"code":404,"status":"NOT_FOUND","details":[
    {"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"UNREGISTERED"}]}}"#;
let answer = fcm::classify(StatusCode::NOT_FOUND, &HeaderMap::new(), unregistered);
assert_eq!(answer, Answer::TokenGone);
```
