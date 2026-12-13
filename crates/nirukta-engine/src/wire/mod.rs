//! Wire formats of the supported APIs: request bodies, SSE chunks, error
//! classification. Everything above this module (key rotation, model chain,
//! retries) is shared.

mod gemini;
mod openai;

use std::time::Duration;

use nirukta_core::Request;
use reqwest::header::HeaderMap;
use serde_json::Value;

/// Which REST dialect an endpoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Api {
    Gemini,
    /// OpenAI-compatible chat completions (Groq).
    OpenAi,
}

/// What one SSE `data:` payload carried.
#[derive(Debug, Default, PartialEq)]
pub struct Chunk {
    /// Answer text (reasoning and thought parts are skipped).
    pub text: String,
    pub finished: bool,
    /// An error object inside the stream: HTTP-like code and the raw payload.
    pub error: Option<(u16, String)>,
}

/// Why a request failed, as far as the retry policy cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Daily quota of this (model, key) is spent.
    QuotaDay,
    /// Per-minute limit; wait this long (uncapped) before trying elsewhere.
    QuotaMinute(Duration),
    /// 5xx, timeout, empty answer: try the next model.
    Unavailable,
    NotFound,
    InvalidKey,
    Network,
    /// The request body is too large for the service (413); retrying cannot help.
    TooLarge,
    /// A request the service rejects for good (400).
    Fatal,
}

impl Api {
    /// `"openai"` selects the OpenAI-compatible dialect; anything else is Gemini.
    pub fn from_name(name: &str) -> Api {
        if name.trim().eq_ignore_ascii_case("openai") { Api::OpenAi } else { Api::Gemini }
    }

    pub fn url(self, endpoint: &str, model: &str) -> String {
        match self {
            Api::Gemini => format!("{endpoint}/v1beta/models/{model}:streamGenerateContent?alt=sse"),
            Api::OpenAi => format!("{endpoint}/chat/completions"),
        }
    }

    /// Name and value of the header that carries the key.
    pub fn auth_header(self, secret: &str) -> (&'static str, String) {
        match self {
            Api::Gemini => ("x-goog-api-key", secret.to_string()),
            Api::OpenAi => ("authorization", format!("Bearer {secret}")),
        }
    }

    /// The conversation part of the body: earlier thread turns, then the current turn.
    pub fn build_messages(self, request: &Request) -> Value {
        match self {
            Api::Gemini => gemini::build_contents(request),
            Api::OpenAi => openai::build_messages(request),
        }
    }

    /// `level` is the configured thinking level (Gemini) or reasoning effort (OpenAI).
    pub fn build_body(self, system: &str, messages: &Value, model: &str, level: &str) -> Vec<u8> {
        match self {
            Api::Gemini => gemini::build_body(system, messages, gemini::thinking_level(model, level)),
            Api::OpenAi => openai::build_body(system, messages, model, level),
        }
    }

    pub fn parse_chunk(self, payload: &str) -> Option<Chunk> {
        match self {
            Api::Gemini => gemini::parse_chunk(payload),
            Api::OpenAi => openai::parse_chunk(payload),
        }
    }

    pub fn classify_error(self, status: u16, headers: &HeaderMap, body: &str) -> Failure {
        match self {
            Api::Gemini => gemini::classify_error(status, body),
            Api::OpenAi => openai::classify_error(status, headers, body),
        }
    }
}
