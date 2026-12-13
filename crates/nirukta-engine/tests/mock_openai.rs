//! The OpenAI-compatible route of the mock server, driven over plain HTTP.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nirukta_mock::{Action, MockServer, RequestRecord, Rule, Script};
use serde_json::{Value, json};

const SYSTEM: &str = "Translate. nirukta:mode=translate";

async fn post(mock: &MockServer, key: &str, body: Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{}/openai/v1/chat/completions", mock.url()))
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap()
}

fn chat(model: &str, user: Value) -> Value {
    json!({"model": model, "stream": true, "messages": [
        {"role": "system", "content": SYSTEM},
        {"role": "user", "content": "earlier"},
        {"role": "assistant", "content": "answer"},
        {"role": "user", "content": user},
    ]})
}

fn rule(action: Action) -> Rule {
    Rule { model: None, key: None, mode: None, times: None, action }
}

/// Text of the `delta.content` fields of an SSE body, plus whether it ended with `[DONE]`.
fn content_of(sse: &str) -> (String, bool) {
    let mut text = String::new();
    for line in sse.lines() {
        let Some(payload) = line.strip_prefix("data: ") else { continue };
        if let Ok(v) = serde_json::from_str::<Value>(payload) {
            text.push_str(v["choices"][0]["delta"]["content"].as_str().unwrap_or_default());
        }
    }
    (text, sse.trim_end().ends_with("data: [DONE]"))
}

#[tokio::test]
async fn streams_reasoning_then_content_then_done() {
    let mock = MockServer::start(0).await.unwrap();
    let resp = post(&mock, "k1", chat("m1", json!("Some sentence here."))).await;
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    assert!(sse.contains(r#""reasoning":"thinking...""#), "{sse}");
    assert!(sse.contains(r#""finish_reason":"stop""#));
    let (text, done) = content_of(&sse);
    assert!(done);
    assert_eq!(text, "[[translation]]\nПеревод: Some sentence here.\n[[notes]]\nMock note.\n");

    mock.set_script(Script { thought: false, ..Script::default() });
    let sse = post(&mock, "k1", chat("m1", json!("x"))).await.text().await.unwrap();
    assert!(!sse.contains("reasoning"));
}

#[tokio::test]
async fn records_model_key_roles_and_image() {
    let mock = MockServer::start(0).await.unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&64u32.to_be_bytes());
    png.extend_from_slice(&32u32.to_be_bytes());
    let url = format!("data:image/png;base64,{}", STANDARD.encode(&png));
    let user = json!([{"type": "text", "text": "Screenshot:"}, {"type": "image_url", "image_url": {"url": url}}]);
    let mut body = chat("vision-m", user);
    body["reasoning_effort"] = json!("low");
    post(&mock, "k1", body).await.text().await.unwrap();
    post(&mock, "k2", chat("text-m", json!("hello"))).await.text().await.unwrap();

    let r: Vec<RequestRecord> = mock.requests();
    assert_eq!(r.len(), 2);
    assert_eq!((r[0].api.as_str(), r[0].model.as_str(), r[0].mode.as_str()), ("openai", "vision-m", "translate"));
    assert!(r[0].has_image && r[0].user_text.is_none());
    let img = r[0].image.as_ref().unwrap();
    assert_eq!((img.bytes, img.width, img.height), (png.len(), 64, 32));
    assert_eq!(r[0].reasoning_effort.as_deref(), Some("low"));
    assert_eq!(r[0].roles, ["user", "assistant", "user"]);
    assert_eq!(r[0].contents, 3);
    assert!(r[0].system.contains("nirukta:mode=translate"));
    assert_ne!(r[0].key_hash, r[1].key_hash);
    assert!(!r[1].has_image);
    assert_eq!(r[1].user_text.as_deref(), Some("hello"));
}

#[tokio::test]
async fn scripted_errors_have_the_openai_shape() {
    let mock = MockServer::start(0).await.unwrap();
    let set = |a: Action| mock.set_script(Script { rules: vec![rule(a)], ..Script::default() });

    set(Action::Status { code: 401 });
    let resp = post(&mock, "bad", chat("m1", json!("x"))).await;
    assert_eq!(resp.status(), 401);
    let v: Value = resp.json_str().await;
    assert_eq!(v["error"]["code"], "invalid_api_key");

    set(Action::Status { code: 404 });
    let resp = post(&mock, "k", chat("no/such", json!("x"))).await;
    assert_eq!(resp.status(), 404);
    let v: Value = resp.json_str().await;
    assert_eq!(v["error"]["code"], "model_not_found");
    assert!(v["error"]["message"].as_str().unwrap().contains("no/such"));

    set(Action::RateMinute { retry_ms: 2500 });
    let resp = post(&mock, "k", chat("m1", json!("x"))).await;
    assert_eq!(resp.status(), 429);
    assert_eq!(resp.headers()["retry-after"], "3");
    assert_eq!(resp.headers()["x-ratelimit-remaining-requests"], "998");
    let v: Value = resp.json_str().await;
    assert_eq!(v["error"]["code"], "rate_limit_exceeded");
    assert!(v["error"]["message"].as_str().unwrap().contains("try again in 2.5s"));

    set(Action::RateDay);
    let resp = post(&mock, "k", chat("m1", json!("x"))).await;
    assert_eq!(resp.status(), 429);
    assert_eq!(resp.headers()["x-ratelimit-remaining-requests"], "0");
    let v: Value = resp.json_str().await;
    assert!(v["error"]["message"].as_str().unwrap().contains("per day"));

    set(Action::Status { code: 503 });
    assert_eq!(post(&mock, "k", chat("m1", json!("x"))).await.status(), 503);
}

#[tokio::test]
async fn cut_drop_and_answers_follow_the_script() {
    let mock = MockServer::start(0).await.unwrap();
    mock.set_script(Script { rules: vec![rule(Action::Cut { after_chars: 10 })], ..Script::default() });
    let sse = post(&mock, "k", chat("m1", json!("x"))).await.text().await.unwrap();
    let (text, done) = content_of(&sse);
    assert_eq!(text, "[[translat");
    assert!(!done && !sse.contains("finish_reason\":\"stop"));

    let mut script = Script::default();
    script.answers.insert("translate".into(), "[[translation]]\nCustom {text}\n".into());
    mock.set_script(script);
    let sse = post(&mock, "k", chat("m1", json!("abc"))).await.text().await.unwrap();
    assert_eq!(content_of(&sse).0, "[[translation]]\nCustom abc\n");

    mock.set_script(Script { rules: vec![rule(Action::Drop)], ..Script::default() });
    let resp = post(&mock, "k", chat("m1", json!("x"))).await;
    assert!(resp.text().await.is_err(), "the connection is aborted");
}

trait JsonStr {
    async fn json_str(self) -> Value;
}

impl JsonStr for reqwest::Response {
    async fn json_str(self) -> Value {
        serde_json::from_str(&self.text().await.unwrap()).unwrap()
    }
}
