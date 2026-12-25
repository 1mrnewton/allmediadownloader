//! The other messages: the greeting of both sides, and the reply.

use serde::{Deserialize, Serialize};

use crate::{frame, link::Secrets, note::Token, request::Problem};

/// The version of the protocol. Raised only for a change that a partner can't
/// skip: new fields are ignored and new requests refused by those who don't
/// know them.
pub const VERSION: u32 = 1;

const NAME: &str = "allmedia-ipc";

/// The longest text of a refusal, in characters.
const MAX_REASON: usize = 500;

/// The first message of both sides. Its form must never change, so that
/// builds of any two versions can tell each other what they speak.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Hello {
    protocol: String,
    pub(crate) version: u32,
    /// Only in the app's: the one in its note, as proof that it is the app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) token: Option<Token>,
}

impl Hello {
    pub(crate) fn ours() -> Self {
        Self {
            protocol: NAME.to_owned(),
            version: VERSION,
            token: None,
        }
    }

    pub(crate) fn of_the_app(token: &Token) -> Self {
        Self {
            token: Some(token.clone()),
            ..Self::ours()
        }
    }

    pub(crate) fn is_ours(&self) -> bool {
        self.protocol == NAME
    }
}

/// The app's answer to a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    Accepted,
    Refused(Refusal),
}

/// Why a request was not taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub reason: Reason,
    /// For people. Has no header values in it, and of links at most the host.
    pub message: String,
}

impl Refusal {
    pub(crate) fn new(reason: Reason, message: &str) -> Self {
        Self::about(&Secrets::default(), reason, message)
    }

    /// With a message that may repeat the texts of the request.
    pub(crate) fn about(request: &Secrets, reason: Reason, message: &str) -> Self {
        Self {
            reason,
            message: request.hide(message).chars().take(MAX_REASON).collect(),
        }
    }

    pub(crate) fn invalid(problem: Problem) -> Self {
        Self::new(Reason::Invalid, &problem.to_string())
    }
}

/// The kinds of refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Reason {
    /// The app said no.
    Declined,
    /// The request breaks a limit or lacks something.
    Invalid,
    /// The app is of an older build that does not know this request.
    Unknown,
    /// The app let the request go without an answer, as it does when it is
    /// about to quit. It was not taken.
    Unanswered,
    /// A reason of a newer build.
    #[serde(other)]
    Other,
}

/// The refusal of a message that is JSON and not a [`crate::Request`].
pub(crate) fn not_understood(body: &[u8]) -> Refusal {
    #[derive(Deserialize)]
    struct Named {
        request: String,
    }
    match frame::decode::<Named>(body) {
        Ok(named) if !matches!(named.request.as_str(), "show" | "add" | "ping") => Refusal::new(
            Reason::Unknown,
            "the app does not know this kind of request",
        ),
        _ => Refusal::new(Reason::Invalid, "the request lacks something"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_greeting_keeps_its_form() {
        let json = serde_json::to_string(&Hello::ours()).unwrap();
        assert_eq!(json, r#"{"protocol":"allmedia-ipc","version":1}"#);
    }

    #[test]
    fn replies_survive_the_trip() {
        for reply in [
            Reply::Accepted,
            Reply::Refused(Refusal::new(Reason::Declined, "the disk is full")),
        ] {
            let json = serde_json::to_string(&reply).unwrap();
            assert_eq!(serde_json::from_str::<Reply>(&json).unwrap(), reply);
        }
    }

    #[test]
    fn a_newer_reason_is_still_a_refusal() {
        let json = r#"{"reply":"refused","reason":"full_moon","message":"no","more":1}"#;
        assert_eq!(
            serde_json::from_str::<Reply>(json).unwrap(),
            Reply::Refused(Refusal::new(Reason::Other, "no"))
        );
    }

    #[test]
    fn a_newer_request_is_not_called_a_broken_one() {
        for (body, reason) in [
            (r#"{"request":"dance"}"#, Reason::Unknown),
            (r#"{"request":"add"}"#, Reason::Invalid),
            (r#"{"request":"add","links":[{}]}"#, Reason::Invalid),
            (r#"{"request":1}"#, Reason::Invalid),
            ("[]", Reason::Invalid),
        ] {
            assert_eq!(not_understood(body.as_bytes()).reason, reason, "{body}");
        }
    }

    #[test]
    fn a_refusal_repeats_no_secrets_and_ends_somewhere() {
        let refusal = Refusal::new(Reason::Declined, "no https://u:p@a.example/?token=1");
        assert_eq!(refusal.message, "no https://a.example/…");
        let long = Refusal::new(Reason::Declined, &"é".repeat(MAX_REASON + 1));
        assert_eq!(long.message.chars().count(), MAX_REASON);
    }
}
