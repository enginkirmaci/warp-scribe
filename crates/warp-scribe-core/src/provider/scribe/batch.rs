//! The Scribe batch HTTP endpoint, below the provider seam.
//!
//! Used by `retry-last` and `transcribe --file --mode batch`. The multipart
//! body carries the original WAV bytes, Scribe v3 first and Scribe v2 on a
//! model refusal, with the old accepted flags. No error includes the response
//! body or a transcript. Ported from omarchy-scribe's `transcribe.rs` (MIT;
//! see NOTICE).

use std::time::Duration;

use reqwest::multipart::{Form, Part};
use serde::Deserialize;

use crate::key::ApiKey;
use crate::provider::scribe::install_crypto_provider;
use crate::provider::{BatchError, BatchOptions, BatchTranscript};

pub const BATCH_URL: &str = "https://api.elevenlabs.io/v1/speech-to-text";
pub const BATCH_MODEL: &str = "scribe_v3";
pub const BATCH_FALLBACK_MODEL: &str = "scribe_v2";
pub const BATCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Batch-transcribe a WAV with the given base URL and timeout.
pub(crate) async fn transcribe_batch(
    base: &str,
    timeout: Duration,
    file_name: &str,
    wav: &[u8],
    key: &ApiKey,
    options: &BatchOptions,
) -> Result<BatchTranscript, BatchError> {
    install_crypto_provider();
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .user_agent(format!("warp-scribe/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| BatchError::Connect(error.to_string()))?;

    match post_batch(&client, base, file_name, wav, key, BATCH_MODEL, options).await {
        Ok(text) => Ok(BatchTranscript {
            text: normalized(&text, options.no_verbatim),
            model: BATCH_MODEL.to_string(),
        }),
        Err(BatchError::ModelRefused { .. }) => {
            match post_batch(
                &client,
                base,
                file_name,
                wav,
                key,
                BATCH_FALLBACK_MODEL,
                options,
            )
            .await
            {
                Ok(text) => Ok(BatchTranscript {
                    text: normalized(&text, options.no_verbatim),
                    model: BATCH_FALLBACK_MODEL.to_string(),
                }),
                Err(BatchError::ModelRefused {
                    status: fallback_status,
                    ..
                }) => Err(BatchError::ModelRefused {
                    status: fallback_status,
                    model: BATCH_MODEL.to_string(),
                    fallback: BATCH_FALLBACK_MODEL.to_string(),
                }),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

async fn post_batch(
    client: &reqwest::Client,
    base: &str,
    file_name: &str,
    wav: &[u8],
    key: &ApiKey,
    model: &str,
    options: &BatchOptions,
) -> Result<String, BatchError> {
    let file = Part::bytes(wav.to_vec())
        .file_name(file_name.to_string())
        .mime_str("audio/wav")
        .map_err(|error| BatchError::Connect(error.to_string()))?;
    let mut form = Form::new()
        .part("file", file)
        .text("model_id", model.to_string())
        .text(
            "tag_audio_events",
            if options.tag_audio_events {
                "true"
            } else {
                "false"
            },
        );
    if let Some(language) = &options.language {
        form = form.text("language_code", language.to_string());
    }
    if options.no_verbatim {
        form = form.text("no_verbatim", "true");
    }
    if let Some(format) = options.numbers_format {
        form = form.text("numbers_format", format);
    }
    for term in &options.keyterms {
        form = form.text("keyterms", term.clone());
    }

    let response = client
        .post(base)
        .header("xi-api-key", key.expose())
        .multipart(form)
        .send()
        .await
        .map_err(map_request_error)?;
    let status = response.status().as_u16();
    let body = response.text().await.map_err(map_request_error)?;

    if (200..300).contains(&status) {
        return parse_batch_body(&body);
    }
    Err(classify_status(status, &body))
}

fn parse_batch_body(body: &str) -> Result<String, BatchError> {
    #[derive(Deserialize)]
    struct Response {
        text: Option<String>,
    }
    let response: Response = serde_json::from_str(body).map_err(|_| BatchError::BadResponse)?;
    response.text.ok_or(BatchError::BadResponse)
}

fn classify_status(status: u16, body: &str) -> BatchError {
    match status {
        401 => BatchError::Unauthorized,
        402 => BatchError::QuotaExceeded,
        429 => BatchError::RateLimited,
        400 | 404 | 422 if looks_like_model_refusal(status, body) => BatchError::ModelRefused {
            status,
            model: String::new(),
            fallback: String::new(),
        },
        500..=599 => BatchError::ServerError { status },
        _ => BatchError::Rejected { status },
    }
}

fn looks_like_model_refusal(status: u16, body: &str) -> bool {
    // Scribe reports a missing model as 400 with a message, or as 404/422.
    status == 404 || status == 422 || (status == 400 && body.to_ascii_lowercase().contains("model"))
}

fn map_request_error(error: reqwest::Error) -> BatchError {
    if error.is_timeout() {
        BatchError::Timeout
    } else {
        BatchError::Connect(error.to_string())
    }
}

fn normalized(text: &str, no_verbatim: bool) -> String {
    let trimmed = text.trim();
    if no_verbatim {
        // Scribe's own filler removal is not complete for every language;
        // drop leftover standalone hesitation sounds such as Turkish "eee".
        crate::fillers::strip_fillers(trimmed)
    } else {
        trimmed.to_string()
    }
}
