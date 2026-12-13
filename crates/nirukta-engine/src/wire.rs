//! Gemini REST wire format: request bodies, SSE chunks, error classification.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nirukta_core::{Input, Request};
use serde_json::{Value, json};

/// Models that accept only the `low` thinking level.
const LOW_ONLY: [&str; 2] = ["gemini-4-hydrogen", "gemini-3.8"];

pub fn thinking_level<'a>(model: &str, configured: &'a str) -> &'a str {
    if LOW_ONLY.iter().any(|p| model.starts_with(p)) { "low" } else { configured }
}

/// The `contents` array: earlier thread turns, then the current user turn.
pub fn build_contents(request: &Request) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    for turn in &request.thread {
        contents.push(json!({"role": "user", "parts": [{"text": turn.question}]}));
        contents.push(json!({"role": "model", "parts": [{"text": turn.answer}]}));
    }
    let part = match &request.input {
        Input::Text(t) => json!({"text": t}),
        Input::Png(bytes) => json!({"inline_data": {"mime_type": "image/png", "data": STANDARD.encode(bytes)}}),
    };
    contents.push(json!({"role": "user", "parts": [part]}));
    Value::Array(contents)
}

pub fn build_body(system: &str, contents: &Value, level: &str) -> Vec<u8> {
    let safety: Vec<Value> = [
        "HARM_CATEGORY_HARASSMENT",
        "HARM_CATEGORY_HATE_SPEECH",
        "HARM_CATEGORY_SEXUALLY_EXPLICIT",
        "HARM_CATEGORY_DANGEROUS_CONTENT",
    ]
    .iter()
    .map(|c| json!({"category": c, "threshold": "BLOCK_NONE"}))
    .collect();
    let body = json!({
        "systemInstruction": {"parts": [{"text": system}]},
        "contents": contents,
        "generationConfig": {"temperature": 0.4, "thinkingConfig": {"thinkingLevel": level}},
        "safetySettings": safety,
    });
    serde_json::to_vec(&body).unwrap_or_default()
}

/// What one SSE `data:` payload carried.
#[derive(Debug, Default, PartialEq)]
pub struct Chunk {
    /// Answer text parts (thought parts are skipped).
    pub text: String,
    pub finished: bool,
    /// An error object inside the stream: HTTP-like code and the raw payload.
    pub error: Option<(u16, String)>,
}

pub fn parse_chunk(payload: &str) -> Option<Chunk> {
    let v: Value = serde_json::from_str(payload).ok()?;
    let mut chunk = Chunk::default();
    if let Some(err) = v.get("error") {
        chunk.error = Some((err["code"].as_u64().unwrap_or(500) as u16, payload.to_string()));
        return Some(chunk);
    }
    if v["promptFeedback"]["blockReason"].is_string() {
        chunk.finished = true;
    }
    if let Some(cand) = v["candidates"].get(0) {
        for part in cand["content"]["parts"].as_array().into_iter().flatten() {
            if part["thought"].as_bool() == Some(true) {
                continue;
            }
            if let Some(t) = part["text"].as_str() {
                chunk.text.push_str(t);
            }
        }
        chunk.finished |= cand["finishReason"].is_string();
    }
    Some(chunk)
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
    /// A request the service rejects for good (400).
    Fatal,
}

pub fn classify_error(status: u16, body: &str) -> Failure {
    let lower = body.to_ascii_lowercase();
    match status {
        429 if lower.contains("perday") || lower.contains("per day") => Failure::QuotaDay,
        429 => Failure::QuotaMinute(retry_delay(body)),
        404 => Failure::NotFound,
        401 | 403 => Failure::InvalidKey,
        400 if lower.contains("api_key_invalid") || lower.contains("api key not valid") => Failure::InvalidKey,
        400 => Failure::Fatal,
        _ => Failure::Unavailable,
    }
}

fn retry_delay(body: &str) -> Duration {
    let from_info = || {
        let v: Value = serde_json::from_str(body).ok()?;
        let details = v["error"]["details"].as_array()?;
        let delay = details.iter().find_map(|d| d["retryDelay"].as_str())?;
        delay.trim_end_matches('s').parse::<f64>().ok()
    };
    Duration::from_secs_f64(from_info().unwrap_or(1.0).clamp(0.0, 3600.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_skips_thoughts_and_detects_finish() {
        let c = parse_chunk(r#"{"candidates":[{"content":{"parts":[{"text":"hm","thought":true},{"text":"hi"}]},"finishReason":"STOP"}]}"#).unwrap();
        assert_eq!(c, Chunk { text: "hi".into(), finished: true, error: None });
        assert!(parse_chunk("not json").is_none());
        assert_eq!(parse_chunk(r#"{"error":{"code":503}}"#).unwrap().error.unwrap().0, 503);
    }

    #[test]
    fn errors_are_classified() {
        let day = r#"{"error":{"code":429,"details":[{"violations":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]}]}}"#;
        let minute = r#"{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"12.5s"}]}}"#;
        assert_eq!(classify_error(429, day), Failure::QuotaDay);
        assert_eq!(classify_error(429, minute), Failure::QuotaMinute(Duration::from_millis(12500)));
        assert_eq!(classify_error(503, ""), Failure::Unavailable);
        assert_eq!(classify_error(404, ""), Failure::NotFound);
        assert_eq!(classify_error(403, ""), Failure::InvalidKey);
        assert_eq!(classify_error(400, "API key not valid"), Failure::InvalidKey);
        assert_eq!(classify_error(400, "bad"), Failure::Fatal);
    }

    #[test]
    fn thinking_override() {
        assert_eq!(thinking_level("gemini-3.8-flash", "minimal"), "low");
        assert_eq!(thinking_level("gemini-4-hydrogen", "minimal"), "low");
        assert_eq!(thinking_level("gemini-3-flash-preview", "minimal"), "minimal");
    }
}
