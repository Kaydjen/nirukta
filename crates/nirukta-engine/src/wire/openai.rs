//! OpenAI-compatible chat completions wire format (as served by Groq).

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nirukta_core::{Input, Request};
use reqwest::header::HeaderMap;
use serde_json::{Value, json};

use super::{Chunk, Failure};

/// Models that take the `reasoning_effort` field.
const EFFORT_PREFIX: &str = "openai/gpt-oss";

/// The `messages` array without the system message: earlier thread turns,
/// then the current user turn.
pub fn build_messages(request: &Request) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for turn in &request.thread {
        messages.push(json!({"role": "user", "content": turn.question}));
        messages.push(json!({"role": "assistant", "content": turn.answer}));
    }
    let content = match &request.input {
        Input::Text(t) => json!(t),
        Input::Png(bytes) => json!([
            {"type": "text", "text": "Screenshot:"},
            {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{}", STANDARD.encode(bytes))}},
        ]),
    };
    messages.push(json!({"role": "user", "content": content}));
    Value::Array(messages)
}

pub fn build_body(system: &str, messages: &Value, model: &str, effort: &str) -> Vec<u8> {
    let mut all = vec![json!({"role": "system", "content": system})];
    all.extend(messages.as_array().cloned().unwrap_or_default());
    let mut body = json!({"model": model, "stream": true, "temperature": 0.4, "messages": all});
    if !effort.trim().is_empty() && model.starts_with(EFFORT_PREFIX) {
        body["reasoning_effort"] = json!(effort.trim());
    }
    serde_json::to_vec(&body).unwrap_or_default()
}

pub fn parse_chunk(payload: &str) -> Option<Chunk> {
    let payload = payload.trim();
    if payload == "[DONE]" {
        return Some(Chunk { finished: true, ..Chunk::default() });
    }
    let v: Value = serde_json::from_str(payload).ok()?;
    let mut chunk = Chunk::default();
    if let Some(err) = v.get("error") {
        let status = match err["code"].as_str() {
            Some("rate_limit_exceeded") => 429,
            Some("invalid_api_key") => 401,
            Some("model_not_found") => 404,
            _ => err["code"].as_u64().map_or(500, |c| c as u16),
        };
        chunk.error = Some((status, payload.to_string()));
        return Some(chunk);
    }
    if let Some(choice) = v["choices"].get(0) {
        if let Some(t) = choice["delta"]["content"].as_str() {
            chunk.text.push_str(t);
        }
        chunk.finished = choice["finish_reason"].is_string();
    }
    Some(chunk)
}

pub fn classify_error(status: u16, headers: &HeaderMap, body: &str) -> Failure {
    match status {
        429 => classify_429(headers, body),
        401 => Failure::InvalidKey,
        404 => Failure::NotFound,
        413 => Failure::TooLarge,
        400 => Failure::Fatal,
        _ => Failure::Unavailable,
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

fn classify_429(headers: &HeaderMap, body: &str) -> Failure {
    if header_str(headers, "x-ratelimit-remaining-requests") == Some("0") || body.to_ascii_lowercase().contains("per day") {
        return Failure::QuotaDay;
    }
    let from_header = header_str(headers, "retry-after").and_then(|s| s.parse::<f64>().ok());
    let secs = from_header.or_else(|| retry_from_message(body)).unwrap_or(1.0);
    Failure::QuotaMinute(Duration::from_secs_f64(secs.clamp(0.0, 3600.0)))
}

/// Seconds from "... Please try again in 9.54s." (also `1m2.5s` and `250ms`).
fn retry_from_message(body: &str) -> Option<f64> {
    let rest = body.split("try again in ").nth(1)?;
    let token = rest.split_whitespace().next()?.trim_end_matches(['.', ',', '"']);
    if let Some(ms) = token.strip_suffix("ms") {
        return ms.parse::<f64>().ok().map(|v| v / 1000.0);
    }
    let token = token.strip_suffix('s')?;
    match token.split_once('m') {
        Some((m, s)) => Some(m.parse::<f64>().ok()? * 60.0 + if s.is_empty() { 0.0 } else { s.parse::<f64>().ok()? }),
        None => token.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use nirukta_core::Turn;
    use reqwest::header::{HeaderName, HeaderValue};

    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(HeaderName::from_bytes(k.as_bytes()).unwrap(), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    // Recorded from a live stream of openai/gpt-oss-120b (trimmed).
    const FIRST: &str = r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","model":"openai/gpt-oss-120b","choices":[{"index":0,"delta":{"role":"assistant","content":""},"logprobs":null,"finish_reason":null}],"x_groq":{"id":"req_1"}}"#;
    const REASONING: &str = r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","model":"openai/gpt-oss-120b","choices":[{"index":0,"delta":{"reasoning":" user","channel":"analysis"},"logprobs":null,"finish_reason":null}]}"#;
    const CONTENT: &str = r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","model":"openai/gpt-oss-120b","choices":[{"index":0,"delta":{"content":" из"},"logprobs":null,"finish_reason":null}]}"#;
    const LAST: &str = r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","model":"openai/gpt-oss-120b","choices":[{"index":0,"delta":{},"logprobs":null,"finish_reason":"stop"}],"x_groq":{"id":"req_1","usage":{"prompt_tokens":111,"completion_tokens":172}},"usage":{"prompt_tokens":111,"completion_tokens":172}}"#;

    #[test]
    fn stream_chunks_of_a_recorded_answer() {
        let text = |p| parse_chunk(p).unwrap();
        assert_eq!(text(FIRST), Chunk::default());
        assert_eq!(text(REASONING), Chunk::default());
        assert_eq!(text(CONTENT), Chunk { text: " из".into(), finished: false, error: None });
        assert_eq!(text(LAST), Chunk { text: String::new(), finished: true, error: None });
        assert_eq!(text("[DONE]"), Chunk { finished: true, ..Chunk::default() });
        assert!(parse_chunk("not json").is_none());
    }

    #[test]
    fn error_inside_the_stream() {
        let c = parse_chunk(r#"{"error":{"message":"Invalid API Key","type":"invalid_request_error","code":"invalid_api_key"}}"#).unwrap();
        assert_eq!(c.error.unwrap().0, 401);
        let c = parse_chunk(r#"{"error":{"message":"overloaded","code":503}}"#).unwrap();
        assert_eq!(c.error.unwrap().0, 503);
        let c = parse_chunk(r#"{"error":{"message":"x"}}"#).unwrap();
        assert_eq!(c.error.unwrap().0, 500);
    }

    #[test]
    fn recorded_errors_are_classified() {
        let none = HeaderMap::new();
        let bad_key = r#"{"error":{"message":"Invalid API Key","type":"invalid_request_error","code":"invalid_api_key"}}"#;
        let no_model = r#"{"error":{"message":"The model `no/such-model` does not exist or you do not have access to it.","type":"invalid_request_error","code":"model_not_found"}}"#;
        assert_eq!(classify_error(401, &none, bad_key), Failure::InvalidKey);
        assert_eq!(classify_error(404, &none, no_model), Failure::NotFound);

        let minute = r#"{"error":{"message":"Rate limit reached for model `qwen/qwen3.8-27b` in organization `org_test` service tier `on_demand` on input tokens per minute (ITPM): Limit 7000, Used 6049, Requested 2064. Please try again in 9.54s. Need more tokens? Upgrade to Dev Tier today at https://console.groq.com/settings/billing","type":"tokens","code":"rate_limit_exceeded"}}"#;
        let h = headers(&[("retry-after", "10"), ("x-ratelimit-remaining-requests", "998"), ("x-ratelimit-remaining-tokens", "1951")]);
        assert_eq!(classify_error(429, &h, minute), Failure::QuotaMinute(Duration::from_secs(10)));
        // Without the header the message carries the delay.
        assert_eq!(classify_error(429, &none, minute), Failure::QuotaMinute(Duration::from_millis(9540)));
    }

    #[test]
    fn day_limit_and_other_statuses() {
        let none = HeaderMap::new();
        let h = headers(&[("x-ratelimit-remaining-requests", "0"), ("retry-after", "3000")]);
        assert_eq!(classify_error(429, &h, "{}"), Failure::QuotaDay);
        let rpd = r#"{"error":{"message":"Rate limit reached ... on requests per day (RPD): Limit 1000, Used 1000. Please try again in 14m23s.","code":"rate_limit_exceeded"}}"#;
        assert_eq!(classify_error(429, &none, rpd), Failure::QuotaDay);
        assert_eq!(classify_error(429, &none, "{}"), Failure::QuotaMinute(Duration::from_secs(1)));
        assert_eq!(classify_error(413, &none, ""), Failure::TooLarge);
        assert_eq!(classify_error(400, &none, ""), Failure::Fatal);
        assert_eq!(classify_error(503, &none, ""), Failure::Unavailable);
        assert_eq!(classify_error(500, &none, ""), Failure::Unavailable);
    }

    #[test]
    fn retry_delay_formats() {
        assert_eq!(retry_from_message("Please try again in 9.54s. Need"), Some(9.54));
        assert_eq!(retry_from_message("try again in 1m2.5s."), Some(62.5));
        assert_eq!(retry_from_message("try again in 2m."), None);
        assert_eq!(retry_from_message("try again in 250ms"), Some(0.25));
        assert_eq!(retry_from_message("nothing"), None);
    }

    #[test]
    fn body_has_system_thread_and_current_turn() {
        let req = Request {
            mode: nirukta_core::Mode::Translate,
            input: Input::Text("and why?".into()),
            target_lang: "ru".into(),
            thread: vec![Turn { question: "word".into(), answer: "слово".into() }],
        };
        let body: Value = serde_json::from_slice(&build_body("SYS", &build_messages(&req), "qwen/qwen3.8-27b", "low")).unwrap();
        assert_eq!(body["model"], "qwen/qwen3.8-27b");
        assert_eq!(body["stream"], true);
        let roles: Vec<_> = body["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        assert_eq!(body["messages"][0]["content"], "SYS");
        assert_eq!(body["messages"][3]["content"], "and why?");
        assert!(body.get("reasoning_effort").is_none(), "only gpt-oss takes an effort");
    }

    #[test]
    fn effort_only_for_gpt_oss_and_only_when_set() {
        let msgs = json!([{"role": "user", "content": "x"}]);
        let body = |model, effort| serde_json::from_slice::<Value>(&build_body("S", &msgs, model, effort)).unwrap();
        assert_eq!(body("openai/gpt-oss-120b", "low")["reasoning_effort"], "low");
        assert!(body("openai/gpt-oss-120b", "")["reasoning_effort"].is_null());
        assert!(body("qwen/qwen3.8-27b", "low")["reasoning_effort"].is_null());
        assert!(body("openai/gpt-oss-120b", "low").get("include_reasoning").is_none());
    }

    #[test]
    fn image_is_a_data_url_part() {
        let req = Request { mode: nirukta_core::Mode::Region, input: Input::Png(vec![1, 2, 3]), target_lang: "ru".into(), thread: vec![] };
        let m = build_messages(&req);
        let parts = &m[0]["content"];
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,AQID");
    }
}
