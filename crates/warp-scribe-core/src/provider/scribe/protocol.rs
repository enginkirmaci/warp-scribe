//! The wire format of Scribe Realtime, kept below the provider seam.
//!
//! Only the fields Scribe needs are typed; unknown message types are ignored so
//! a server-side addition cannot break a running dictation. The parser never
//! includes the message text in an error: a transcript must not leak into a
//! diagnostic. Ported from omarchy-scribe's `realtime/protocol.rs` (MIT).

use serde_json::Value;
use thiserror::Error;

/// One parsed wire message. `Error` carries only the server's error code;
/// the calling session turns it into a user sentence (after redacting the key
/// from an endpoint that echoes it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServerEvent {
    SessionStarted {
        session_id: String,
    },
    Partial(String),
    /// Older sessions call the committed segment `final_transcript`.
    Final(String),
    Committed(String),
    CommittedWithTimestamps(String),
    Error(String),
    /// A message this client does not know; the session skips it.
    Ignored,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub(crate) enum ProtocolError {
    #[error("realtime message is not valid JSON")]
    InvalidJson,
    #[error("realtime message has no text")]
    MissingText,
}

pub(crate) fn parse_server_message(text: &str) -> Result<ServerEvent, ProtocolError> {
    let value: Value = serde_json::from_str(text).map_err(|_| ProtocolError::InvalidJson)?;
    let message_type = value
        .get("message_type")
        .and_then(Value::as_str)
        .unwrap_or_default();

    match message_type {
        "session_started" => Ok(ServerEvent::SessionStarted {
            session_id: value
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        }),
        "partial_transcript" => Ok(ServerEvent::Partial(text_field(&value)?)),
        "final_transcript" => Ok(ServerEvent::Final(text_field(&value)?)),
        "committed_transcript" => Ok(ServerEvent::Committed(text_field(&value)?)),
        "committed_transcript_with_timestamps" => {
            Ok(ServerEvent::CommittedWithTimestamps(text_field(&value)?))
        }
        "error" => Ok(ServerEvent::Error(error_code(&value))),
        _ => Ok(ServerEvent::Ignored),
    }
}

fn text_field(value: &Value) -> Result<String, ProtocolError> {
    value
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or(ProtocolError::MissingText)
}

fn error_code(value: &Value) -> String {
    match value.get("error") {
        Some(Value::String(code)) => code.clone(),
        Some(Value::Object(object)) => object
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        _ => "unknown".to_string(),
    }
}

/// A sentence a user can act on; never the transcript and never a key.
pub(crate) fn user_sentence(code: &str) -> &'static str {
    match code {
        "auth_error" => "ElevenLabs rejected the API key. Check it with `warp-scribe-cli doctor`.",
        "quota_exceeded" => "The ElevenLabs quota is exhausted. Check the plan or billing.",
        "rate_limited" => "ElevenLabs is rate limiting. Wait a few seconds and try again.",
        "input_error" => {
            "ElevenLabs rejected the audio input. This is a Warp Scribe bug; run `warp-scribe-cli doctor`."
        }
        "commit_throttled" => "Commits are arriving too quickly. Wait a moment and try again.",
        "session_time_limit_exceeded" => {
            "The realtime session reached its time limit. Start a new take."
        }
        "unaccepted_terms" => "Accept the ElevenLabs terms in the dashboard first.",
        "resource_exhausted" => "ElevenLabs has no capacity right now. Try again shortly.",
        "queue_overflow" => "The realtime queue overflowed. Try again with a shorter take.",
        "chunk_size_exceeded" => "An audio chunk was too large. This is a Warp Scribe bug.",
        "insufficient_audio_activity" => {
            "No speech was detected. Check the microphone and speak a little louder."
        }
        "transcriber_error" => "ElevenLabs failed to transcribe the audio. Try again.",
        _ => "ElevenLabs reported an unknown error. Run `warp-scribe-cli doctor`.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_known_events() {
        assert_eq!(
            parse_server_message(r#"{"message_type":"partial_transcript","text":"mer"}"#).unwrap(),
            ServerEvent::Partial("mer".to_string())
        );
        assert_eq!(
            parse_server_message(r#"{"message_type":"session_started","session_id":"s-1"}"#)
                .unwrap(),
            ServerEvent::SessionStarted {
                session_id: "s-1".to_string()
            }
        );
        assert_eq!(
            parse_server_message(r#"{"message_type":"new_thing","x":1}"#).unwrap(),
            ServerEvent::Ignored
        );
        assert_eq!(
            parse_server_message(r#"{"message_type":"final_transcript","text":"son"}"#).unwrap(),
            ServerEvent::Final("son".to_string())
        );
        assert_eq!(
            parse_server_message(
                r#"{"message_type":"committed_transcript_with_timestamps","text":"son"}"#
            )
            .unwrap(),
            ServerEvent::CommittedWithTimestamps("son".to_string())
        );
    }

    #[test]
    fn error_codes_become_sentences() {
        match parse_server_message(r#"{"message_type":"error","error":"quota_exceeded"}"#).unwrap()
        {
            ServerEvent::Error(code) => {
                assert_eq!(code, "quota_exceeded");
                assert!(user_sentence(&code).contains("quota"));
            }
            other => panic!("expected an error code, got {other:?}"),
        }
        match parse_server_message(r#"{"message_type":"error","error":{"code":"auth_error"}}"#)
            .unwrap()
        {
            ServerEvent::Error(code) => assert_eq!(code, "auth_error"),
            other => panic!("expected an error code, got {other:?}"),
        }
    }

    #[test]
    fn missing_text_and_bad_json_are_protocol_errors_without_message_contents() {
        assert_eq!(
            parse_server_message(r#"{"message_type":"partial_transcript"}"#),
            Err(ProtocolError::MissingText)
        );
        assert_eq!(
            parse_server_message("not json secret transcript"),
            Err(ProtocolError::InvalidJson)
        );
        assert!(!ProtocolError::InvalidJson.to_string().contains("secret"));
    }

    #[test]
    fn every_documented_error_code_maps_to_a_user_sentence() {
        for code in [
            "auth_error",
            "quota_exceeded",
            "rate_limited",
            "input_error",
            "commit_throttled",
            "session_time_limit_exceeded",
            "unaccepted_terms",
            "resource_exhausted",
            "queue_overflow",
            "chunk_size_exceeded",
            "insufficient_audio_activity",
            "transcriber_error",
        ] {
            assert_ne!(user_sentence(code), user_sentence("something_else"));
        }
        assert!(user_sentence("auth_error").contains("API key"));
        assert!(user_sentence("quota_exceeded").contains("quota"));
        assert!(user_sentence("rate_limited").contains("rate"));
        assert!(user_sentence("unaccepted_terms").contains("terms"));
        assert!(user_sentence("nope").contains("unknown error"));
    }
}
