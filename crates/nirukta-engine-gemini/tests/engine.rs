//! Engine against the in-process mock Gemini endpoint.

use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::time::Duration;

use nirukta_core::config::EngineConfig;
use nirukta_core::platform::{CancelToken, TranslationEngine};
use nirukta_core::{AnswerEvent, ErrorKind, Input, Mode, Request, Turn};
use nirukta_engine_gemini::{GeminiEngine, key_id};
use nirukta_mock::{Action, MockServer, RequestRecord, Rule, Script};
use sha2::{Digest, Sha256};

struct Fixture {
    mock: MockServer,
    dir: tempfile::TempDir,
    cfg: EngineConfig,
    engine: GeminiEngine,
}

impl Fixture {
    fn usage_path(&self) -> PathBuf {
        self.dir.path().join("usage.json")
    }

    /// A second engine on the same usage file (a restart).
    fn restart(&self) -> GeminiEngine {
        GeminiEngine::new(&self.cfg, Some(self.usage_path())).unwrap().with_backoff_cap(Duration::from_millis(50))
    }
}

async fn setup(keys: &[&str], models: &[&str], rules: Vec<Rule>) -> Fixture {
    let mock = MockServer::start(0).await.unwrap();
    mock.set_script(Script { rules, ..Script::default() });
    let dir = tempfile::tempdir().unwrap();
    let keys_file = dir.path().join("keys.json");
    std::fs::write(&keys_file, serde_json::json!({ "keys": keys }).to_string()).unwrap();
    let cfg = EngineConfig {
        endpoint: mock.url(),
        keys_file: keys_file.to_string_lossy().into_owned(),
        models: models.iter().map(|m| m.to_string()).collect(),
        timeout_s: 5,
        ..EngineConfig::default()
    };
    let engine = GeminiEngine::new(&cfg, Some(dir.path().join("usage.json")))
        .unwrap()
        .with_backoff_cap(Duration::from_millis(50));
    Fixture { mock, dir, cfg, engine }
}

fn rule(model: Option<&str>, key: Option<&str>, times: Option<u32>, action: Action) -> Rule {
    Rule { model: model.map(String::from), key: key.map(String::from), mode: None, times, action }
}

fn text_req(mode: Mode, text: &str) -> Request {
    Request { mode, input: Input::Text(text.into()), target_lang: "ru".into(), thread: vec![] }
}

async fn ask(engine: &GeminiEngine, req: Request) -> Vec<AnswerEvent> {
    let (tx, rx) = channel();
    engine.stream(req, tx, CancelToken::default()).await;
    rx.try_iter().collect()
}

/// (section name, text) pairs of an answer.
fn sections(events: &[AnswerEvent]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for e in events {
        match e {
            AnswerEvent::SectionStart { name } => out.push((name.clone(), String::new())),
            AnswerEvent::Delta(d) => out.last_mut().unwrap().1.push_str(d),
            _ => {}
        }
    }
    out
}

fn names(events: &[AnswerEvent]) -> Vec<String> {
    sections(events).into_iter().map(|s| s.0).collect()
}

fn route(r: &[RequestRecord]) -> Vec<(String, String)> {
    r.iter().map(|r| (r.model.clone(), r.key_hash.clone())).collect()
}

#[tokio::test]
async fn happy_path_per_mode() {
    let f = setup(&["k1"], &["gemini-3-flash-preview"], vec![]).await;
    let cases: [(Request, &str, &[&str]); 4] = [
        (text_req(Mode::Translate, "serendipity"), "lookup", &["headword", "senses", "examples", "notes"]),
        (text_req(Mode::Translate, "A longer sentence, with a comma."), "translate", &["translation", "notes"]),
        (text_req(Mode::Proofread, "Teh text"), "proofread", &["corrected", "changes"]),
        (
            Request { mode: Mode::Region, input: Input::Png(vec![1, 2, 3]), target_lang: "ru".into(), thread: vec![] },
            "region",
            &["source", "translation"],
        ),
    ];
    for (req, mode, expected) in cases {
        let ev = ask(&f.engine, req).await;
        assert_eq!(ev.last(), Some(&AnswerEvent::Done), "{mode}: {ev:?}");
        assert_eq!(names(&ev), expected, "{mode}");
        assert_eq!(f.mock.requests().last().unwrap().mode, mode);
    }
    let ev = ask(&f.engine, text_req(Mode::Proofread, "Teh text")).await;
    assert_eq!(sections(&ev)[0], ("corrected".to_string(), "Teh text".to_string()));
    assert!(!f.engine.last_stream_was_cut());
}

#[tokio::test]
async fn image_reaches_mock_intact() {
    let f = setup(&["k1"], &["gemini-3-flash-preview"], vec![]).await;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&640u32.to_be_bytes());
    png.extend_from_slice(&480u32.to_be_bytes());
    png.extend((0..200u32).map(|i| (i * 7) as u8));
    let req = Request { mode: Mode::Region, input: Input::Png(png.clone()), target_lang: "ru".into(), thread: vec![] };
    let ev = ask(&f.engine, req).await;
    assert_eq!(ev.last(), Some(&AnswerEvent::Done));
    let rec = &f.mock.requests()[0];
    let img = rec.image.as_ref().unwrap();
    assert!(rec.has_image && rec.mode == "region");
    assert_eq!((img.bytes, img.width, img.height), (png.len(), 640, 480));
    let hash: String = Sha256::digest(&png).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(img.sha256, hash);
}

#[tokio::test]
async fn keys_rotate_round_robin_and_follow_up_sends_thread() {
    let f = setup(&["k1", "k2"], &["gemini-3-flash-preview"], vec![]).await;
    for _ in 0..3 {
        ask(&f.engine, text_req(Mode::Translate, "word")).await;
    }
    let mut req = text_req(Mode::Translate, "and why?");
    req.thread = vec![Turn { question: "word".into(), answer: "слово".into() }];
    ask(&f.engine, req).await;
    let r = f.mock.requests();
    let hashes: Vec<_> = r.iter().map(|r| r.key_hash.as_str()).collect();
    let (h1, h2) = (key_id("k1"), key_id("k2"));
    assert_eq!(hashes, [h1.as_str(), h2.as_str(), h1.as_str(), h2.as_str()]);
    assert_eq!(r[3].contents, 3);
    assert_eq!(r[0].contents, 1);
}

#[tokio::test]
async fn per_day_429_moves_to_next_key_then_model_and_is_persisted() {
    let rules = vec![rule(Some("m1"), None, None, Action::RateDay)];
    let f = setup(&["k1", "k2"], &["m1", "m2"], rules).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev.last(), Some(&AnswerEvent::Done));
    let (h1, h2) = (key_id("k1"), key_id("k2"));
    let want = vec![("m1".into(), h1.clone()), ("m1".into(), h2.clone()), ("m2".into(), h1.clone())];
    assert_eq!(route(&f.mock.requests()), want);

    // Both keys are marked for m1 today: the next request goes straight to m2.
    ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(f.mock.requests().len(), 4);
    assert_eq!(f.mock.requests()[3].model, "m2");

    // The marks and counters survive a restart.
    let usage = f.restart().usage();
    assert_eq!(usage.models["m1"].exhausted.len(), 2);
    assert_eq!(usage.models["m2"].requests, 2);
    assert!(usage.models["m1"].exhausted.contains(&h1));
    let again = f.restart();
    ask(&again, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(f.mock.requests().len(), 5);
    assert_eq!(f.mock.requests()[4].model, "m2");
    let on_disk = std::fs::read_to_string(f.usage_path()).unwrap();
    assert!(!on_disk.contains("k1") && on_disk.contains(&h1));
}

#[tokio::test]
async fn all_keys_exhausted_reports_quota() {
    let rules = vec![rule(None, None, None, Action::RateDay)];
    let f = setup(&["k1", "k2"], &["m1", "m2"], rules).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev, [AnswerEvent::Error(ErrorKind::QuotaAllKeys)]);
    assert_eq!(f.mock.requests().len(), 4);
    // Nothing left to try: no more requests, same verdict.
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev, [AnswerEvent::Error(ErrorKind::QuotaAllKeys)]);
    assert_eq!(f.mock.requests().len(), 4);
}

#[tokio::test]
async fn per_minute_429_backs_off_then_uses_next_key() {
    let rules = vec![rule(None, Some("k1"), Some(1), Action::RateMinute { retry_ms: 30 })];
    let f = setup(&["k1", "k2"], &["m1"], rules).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev.last(), Some(&AnswerEvent::Done));
    assert_eq!(f.mock.requests().len(), 2);
    // A per-minute limit is not a daily mark.
    assert!(f.engine.usage().models["m1"].exhausted.is_empty());
}

#[tokio::test]
async fn server_error_moves_to_next_model_with_thinking_override() {
    let rules = vec![rule(Some("gemini-3.8-flash"), None, None, Action::Status { code: 503 })];
    let f = setup(&["k1", "k2"], &["gemini-3.8-flash", "gemini-3-flash-preview"], rules).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev.last(), Some(&AnswerEvent::Done));
    let r = f.mock.requests();
    assert_eq!(r.iter().map(|r| r.model.as_str()).collect::<Vec<_>>(), ["gemini-3.8-flash", "gemini-3-flash-preview"]);
    assert_eq!(r[0].thinking_level.as_deref(), Some("low"));
    assert_eq!(r[1].thinking_level.as_deref(), Some("minimal"));
}

#[tokio::test]
async fn missing_model_is_skipped_and_all_failing_is_other() {
    let rules = vec![rule(Some("gone"), None, None, Action::Status { code: 404 })];
    let f = setup(&["k1"], &["gone", "m2"], rules).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev.last(), Some(&AnswerEvent::Done));
    assert_eq!(f.mock.requests().len(), 2);

    let f = setup(&["k1"], &["m1", "m2"], vec![rule(None, None, None, Action::Status { code: 503 })]).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev, [AnswerEvent::Error(ErrorKind::Other)]);
}

#[tokio::test]
async fn invalid_key_is_dropped_for_the_session() {
    let rules = vec![rule(None, Some("bad"), None, Action::Status { code: 403 })];
    let f = setup(&["bad", "good"], &["m1"], rules).await;
    for _ in 0..2 {
        let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
        assert_eq!(ev.last(), Some(&AnswerEvent::Done));
    }
    let bad = key_id("bad");
    let used: Vec<_> = f.mock.requests().into_iter().filter(|r| r.key_hash == bad).collect();
    assert_eq!(used.len(), 1);
}

#[tokio::test]
async fn cut_before_output_retries_on_next_key() {
    let rules = vec![rule(None, None, Some(1), Action::Cut { after_chars: 0 })];
    let f = setup(&["k1", "k2"], &["m1"], rules).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev.last(), Some(&AnswerEvent::Done));
    assert_eq!(names(&ev), ["translation", "notes"]);
    let r = f.mock.requests();
    assert_eq!(r.len(), 2);
    assert_ne!(r[0].key_hash, r[1].key_hash);
    assert!(!f.engine.last_stream_was_cut());
}

#[tokio::test]
async fn cut_after_output_finishes_with_flag() {
    let rules = vec![rule(None, None, None, Action::Cut { after_chars: 22 })];
    let f = setup(&["k1", "k2"], &["m1"], rules).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev.last(), Some(&AnswerEvent::Done));
    assert_eq!(sections(&ev), [("translation".to_string(), "Перево".to_string())]);
    assert!(f.engine.last_stream_was_cut());
    assert_eq!(f.mock.requests().len(), 1);
}

#[tokio::test]
async fn network_failures_report_network_after_one_retry() {
    let rules = vec![rule(None, None, None, Action::Drop)];
    let f = setup(&["k1", "k2"], &["m1"], rules).await;
    let ev = ask(&f.engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev, [AnswerEvent::Error(ErrorKind::Network)]);
    assert_eq!(f.mock.requests().len(), 2);

    // Nobody listens at the endpoint.
    let mut f = setup(&["k1"], &["m1"], vec![]).await;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    f.cfg.endpoint = format!("http://127.0.0.1:{port}");
    let engine = f.restart();
    let ev = ask(&engine, text_req(Mode::Translate, "Some sentence here.")).await;
    assert_eq!(ev, [AnswerEvent::Error(ErrorKind::Network)]);
}

#[tokio::test]
async fn cancel_stops_the_stream() {
    let f = setup(&["k1"], &["m1"], vec![]).await;
    f.mock.set_script(Script { chunk_size: 3, chunk_delay_ms: 100, ..Script::default() });
    let (tx, rx) = channel();
    let cancel = CancelToken::default();
    let canceller = cancel.clone();
    let started = std::time::Instant::now();
    tokio::join!(f.engine.stream(text_req(Mode::Translate, "Some sentence here."), tx, cancel), async move {
        tokio::time::sleep(Duration::from_millis(900)).await;
        canceller.cancel();
    });
    let ev: Vec<_> = rx.try_iter().collect();
    assert!(started.elapsed() < Duration::from_millis(1500));
    assert!(!ev.is_empty(), "some text arrived before the cancel");
    assert!(!ev.iter().any(|e| matches!(e, AnswerEvent::Done | AnswerEvent::Error(_))), "{ev:?}");
}

/// Live smoke test; needs `NIRUKTA_LIVE_KEYS_FILE` and spends real quota.
#[tokio::test]
#[ignore]
async fn live_translate_smoke() {
    let keys_file = std::env::var("NIRUKTA_LIVE_KEYS_FILE").expect("NIRUKTA_LIVE_KEYS_FILE");
    let cfg = EngineConfig {
        keys_file,
        models: vec!["gemini-3-flash-preview".into()],
        ..EngineConfig::default()
    };
    let engine = GeminiEngine::new(&cfg, None).unwrap();
    let ev = ask(&engine, text_req(Mode::Translate, "The early bird catches the worm.")).await;
    assert_eq!(ev.last(), Some(&AnswerEvent::Done), "{ev:?}");
    assert!(sections(&ev).iter().any(|(n, t)| n == "translation" && !t.trim().is_empty()));
}
