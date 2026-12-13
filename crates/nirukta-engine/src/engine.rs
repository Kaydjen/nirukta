//! The engine: key rotation, model chain, retry policy, streaming.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::HeaderMap;
use nirukta_core::config::EngineConfig;
use nirukta_core::platform::{CancelToken, TranslationEngine};
use nirukta_core::{AnswerEvent, ErrorKind, Input, Request};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::prompts::{PromptKind, Prompts};
use crate::sections::SectionParser;
use crate::usage::{Usage, UsageStore, now_secs};
use crate::wire::{Api, Failure};

const DEFAULT_BACKOFF_CAP: Duration = Duration::from_secs(2);
/// OpenAI-compatible APIs wait only when every model is minute-limited; Groq asks for ~10 s.
const OPENAI_BACKOFF_CAP: Duration = Duration::from_secs(15);
/// Per-minute 429s tolerated on one model within a request before moving on.
const MAX_MINUTE_HITS: u32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("no keys file configured")]
    NoKeysFile,
    #[error("cannot read keys file: {0}")]
    Io(#[from] std::io::Error),
    #[error("keys file must be JSON like {{\"keys\": [\"...\"]}}: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("keys file holds no keys")]
    NoKeys,
    #[error("cannot build the HTTP client: {0}")]
    Client(#[from] reqwest::Error),
}

/// Short stable id of a key (hash prefix) used in the usage file and mock logs.
pub fn key_id(secret: &str) -> String {
    Sha256::digest(secret.as_bytes()).iter().take(4).map(|b| format!("{b:02x}")).collect()
}

fn load_keys(path: &str) -> Result<Vec<String>, EngineError> {
    if path.trim().is_empty() {
        return Err(EngineError::NoKeysFile);
    }
    #[derive(serde::Deserialize)]
    struct File {
        keys: Vec<String>,
    }
    let file: File = serde_json::from_str(&std::fs::read_to_string(Path::new(path))?)?;
    let keys: Vec<String> = file.keys.into_iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
    if keys.is_empty() { Err(EngineError::NoKeys) } else { Ok(keys) }
}

struct ApiKey {
    id: String,
    secret: String,
}

struct State {
    dropped: HashSet<usize>,
    next: HashMap<String, usize>,
    usage: UsageStore,
}

pub struct Engine {
    client: reqwest::Client,
    endpoint: String,
    api: Api,
    models: Vec<String>,
    /// Models for region (image) requests; empty = `models`.
    vision_models: Vec<String>,
    /// Thinking level (Gemini) or reasoning effort (OpenAI-compatible).
    level: String,
    timeout: Duration,
    backoff_cap: Duration,
    prompts: Prompts,
    keys: Vec<ApiKey>,
    state: Mutex<State>,
    cut: AtomicBool,
}

/// How one attempt (one HTTP request) ended.
enum End {
    Complete,
    /// The stream ended without a finish reason.
    Cut,
    Cancelled,
    Failed(Failure),
}

/// How the whole chain ended.
enum Chain {
    Done { cut: bool },
    Cancelled,
    Failed(ErrorKind),
}

/// Turns text deltas into events on the sink.
struct Output<'a> {
    sink: &'a Sender<AnswerEvent>,
    parser: SectionParser,
    sent: bool,
}

impl Output<'_> {
    /// `false` when the receiver is gone.
    fn send(&mut self, events: Vec<AnswerEvent>) -> bool {
        for e in events {
            self.sent = true;
            if self.sink.send(e).is_err() {
                return false;
            }
        }
        true
    }

    fn feed(&mut self, text: &str) -> bool {
        let events = self.parser.push(text);
        self.send(events)
    }
}

impl Engine {
    /// Builds the engine: reads the keys file and the persisted usage.
    /// `usage_path` is where counters are kept (`None` = in memory only).
    pub fn new(cfg: &EngineConfig, usage_path: Option<PathBuf>) -> Result<Self, EngineError> {
        let keys = load_keys(&cfg.keys_file)?
            .into_iter()
            .map(|secret| ApiKey { id: key_id(&secret), secret })
            .collect();
        let timeout = Duration::from_secs(u64::from(cfg.timeout_s.max(1)));
        let api = Api::from_name(&cfg.api);
        let level = match api {
            Api::Gemini => cfg.thinking_level.clone(),
            Api::OpenAi => cfg.reasoning_effort.clone(),
        };
        Ok(Self {
            client: reqwest::Client::builder().connect_timeout(timeout).build()?,
            endpoint: cfg.endpoint.trim_end_matches('/').to_string(),
            api,
            models: cfg.models.clone(),
            vision_models: cfg.vision_models.clone(),
            level,
            timeout,
            backoff_cap: if api == Api::OpenAi { OPENAI_BACKOFF_CAP } else { DEFAULT_BACKOFF_CAP },
            prompts: Prompts::new(cfg.prompts_dir.clone()),
            keys,
            state: Mutex::new(State {
                dropped: HashSet::new(),
                next: HashMap::new(),
                usage: UsageStore::load(usage_path),
            }),
            cut: AtomicBool::new(false),
        })
    }

    /// Caps the wait after a per-minute 429 (default 2 s for Gemini, 15 s for OpenAI-compatible).
    pub fn with_backoff_cap(mut self, cap: Duration) -> Self {
        self.backoff_cap = cap;
        self
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    /// Today's per-model request counters and exhausted keys.
    pub fn usage(&self) -> Usage {
        self.state().usage.snapshot()
    }

    /// Whether the last `stream` call ended with a cut stream after some text
    /// had already been delivered (the answer may be incomplete).
    pub fn last_stream_was_cut(&self) -> bool {
        self.cut.load(Ordering::Acquire)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Round robin over the usable keys of `model`, each at most once per request.
    fn pick(&self, model: &str, tried: &HashSet<usize>) -> Option<usize> {
        let mut st = self.state();
        st.usage.roll(now_secs());
        let n = self.keys.len();
        let start = st.next.get(model).copied().unwrap_or(0);
        let idx = (0..n).map(|off| (start + off) % n).find(|i| {
            !tried.contains(i) && !st.dropped.contains(i) && !st.usage.is_exhausted(model, &self.keys[*i].id)
        })?;
        st.next.insert(model.to_string(), idx + 1);
        Some(idx)
    }

    async fn run_chain(
        &self,
        system: &str,
        contents: &Value,
        image: bool,
        out: &mut Output<'_>,
        cancel: &CancelToken,
    ) -> Chain {
        let models = if image && !self.vision_models.is_empty() { &self.vision_models } else { &self.models };
        let mut saw_other = false;
        let mut waited = false;
        loop {
            // Retry delays of the models that hit a per-minute limit in this round (OpenAI-compatible APIs
            // limit per model, so the chain moves on at once and waits only when every model is limited).
            let mut limited: Vec<Duration> = Vec::new();
            for model in models {
                let mut tried = HashSet::new();
                let (mut minute_hits, mut cut_retried) = (0, false);
                'keys: loop {
                    if cancel.is_cancelled() {
                        return Chain::Cancelled;
                    }
                    let Some(idx) = self.pick(model, &tried) else { break };
                    tried.insert(idx);
                    let mut net_retried = false;
                    loop {
                        match self.attempt(model, idx, system, contents, out, cancel).await {
                            End::Cancelled => return Chain::Cancelled,
                            End::Complete => return Chain::Done { cut: false },
                            End::Cut if out.sent => return Chain::Done { cut: true },
                            End::Cut => {
                                tracing::warn!(model, key = idx, "stream cut before any output");
                                out.parser = SectionParser::new();
                                if cut_retried {
                                    saw_other = true;
                                    break 'keys;
                                }
                                cut_retried = true;
                                continue 'keys;
                            }
                            End::Failed(f) => {
                                tracing::info!(model, key = idx, failure = ?f, "attempt failed");
                                match f {
                                    Failure::QuotaDay => {
                                        self.state().usage.mark_exhausted(model, &self.keys[idx].id);
                                    }
                                    Failure::QuotaMinute(wait) if self.api == Api::OpenAi => {
                                        limited.push(wait);
                                        break 'keys;
                                    }
                                    Failure::QuotaMinute(wait) => {
                                        minute_hits += 1;
                                        if !sleep_unless_cancelled(wait.min(self.backoff_cap), cancel).await {
                                            return Chain::Cancelled;
                                        }
                                        if minute_hits >= MAX_MINUTE_HITS {
                                            break 'keys;
                                        }
                                    }
                                    Failure::Unavailable | Failure::NotFound => {
                                        saw_other = true;
                                        break 'keys;
                                    }
                                    Failure::InvalidKey => {
                                        saw_other = true;
                                        self.state().dropped.insert(idx);
                                    }
                                    Failure::Network if !net_retried => {
                                        net_retried = true;
                                        if !sleep_unless_cancelled(Duration::from_millis(200), cancel).await {
                                            return Chain::Cancelled;
                                        }
                                        continue;
                                    }
                                    Failure::Network => return Chain::Failed(ErrorKind::Network),
                                    Failure::TooLarge => {
                                        return Chain::Failed(if image { ErrorKind::UnreadableRegion } else { ErrorKind::Other });
                                    }
                                    Failure::Fatal => return Chain::Failed(ErrorKind::Other),
                                }
                                continue 'keys;
                            }
                        }
                    }
                }
            }
            if !waited && !models.is_empty() && limited.len() == models.len() {
                waited = true;
                let wait = limited.iter().min().copied().unwrap_or_default().min(self.backoff_cap);
                if !sleep_unless_cancelled(wait, cancel).await {
                    return Chain::Cancelled;
                }
                continue;
            }
            return Chain::Failed(if saw_other { ErrorKind::Other } else { ErrorKind::QuotaAllKeys });
        }
    }

    async fn attempt(
        &self,
        model: &str,
        idx: usize,
        system: &str,
        contents: &Value,
        out: &mut Output<'_>,
        cancel: &CancelToken,
    ) -> End {
        let key = &self.keys[idx];
        let url = self.api.url(&self.endpoint, model);
        let (auth_name, auth_value) = self.api.auth_header(&key.secret);
        let body = self.api.build_body(system, contents, model, &self.level);
        tracing::debug!(model, key = idx, "request");
        let send = self
            .client
            .post(url)
            .header(auth_name, auth_value)
            .header("content-type", "application/json")
            .body(body)
            .send();
        let resp = tokio::select! {
            biased;
            () = cancelled(cancel) => return End::Cancelled,
            r = tokio::time::timeout(self.timeout, send) => r,
        };
        let resp = match resp {
            Err(_) => return End::Failed(Failure::Unavailable),
            Ok(Err(e)) if e.is_timeout() => return End::Failed(Failure::Unavailable),
            Ok(Err(_)) => return End::Failed(Failure::Network),
            Ok(Ok(r)) => r,
        };
        let status = resp.status();
        if !status.is_success() {
            let headers = resp.headers().clone();
            let text = tokio::time::timeout(self.timeout, resp.text()).await.ok().and_then(Result::ok).unwrap_or_default();
            return End::Failed(self.api.classify_error(status.as_u16(), &headers, &text));
        }
        self.state().usage.record_request(model);

        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let (mut got_text, mut finished) = (false, false);
        'read: loop {
            let next = tokio::select! {
                biased;
                () = cancelled(cancel) => return End::Cancelled,
                n = tokio::time::timeout(self.timeout, stream.next()) => n,
            };
            match next {
                Ok(None) => break,
                Err(_) if got_text => return End::Cut,
                Err(_) => return End::Failed(Failure::Unavailable),
                Ok(Some(Err(_))) if got_text => return End::Cut,
                Ok(Some(Err(_))) => return End::Failed(Failure::Network),
                Ok(Some(Ok(bytes))) => buf.extend_from_slice(&bytes),
            }
            while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line);
                let Some(payload) = line.trim().strip_prefix("data:") else { continue };
                let Some(chunk) = self.api.parse_chunk(payload.trim()) else { continue };
                if let Some((code, raw)) = chunk.error {
                    return if got_text { End::Cut } else { End::Failed(self.api.classify_error(code, &HeaderMap::new(), &raw)) };
                }
                if !chunk.text.is_empty() {
                    got_text = true;
                    if !out.feed(&chunk.text) {
                        return End::Cancelled;
                    }
                }
                if chunk.finished {
                    finished = true;
                    break 'read;
                }
            }
        }
        match (finished, got_text) {
            (true, true) => End::Complete,
            (true, false) => End::Failed(Failure::Unavailable),
            (false, _) => End::Cut,
        }
    }
}

async fn cancelled(cancel: &CancelToken) {
    while !cancel.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Sleeps; `false` when cancelled meanwhile.
async fn sleep_unless_cancelled(d: Duration, cancel: &CancelToken) -> bool {
    tokio::select! {
        biased;
        () = cancelled(cancel) => false,
        () = tokio::time::sleep(d) => true,
    }
}

impl TranslationEngine for Engine {
    async fn stream(&self, request: Request, sink: Sender<AnswerEvent>, cancel: CancelToken) {
        self.cut.store(false, Ordering::Release);
        let kind = PromptKind::of(&request);
        let system = self.prompts.system(kind, &request.target_lang, !request.thread.is_empty());
        let contents = self.api.build_messages(&request);
        let mut out = Output { sink: &sink, parser: SectionParser::new(), sent: false };
        if self.keys.is_empty() {
            let _ = sink.send(AnswerEvent::Error(ErrorKind::Other));
            return;
        }
        match self.run_chain(&system, &contents, matches!(request.input, Input::Png(_)), &mut out, &cancel).await {
            Chain::Cancelled => {}
            Chain::Done { cut } => {
                self.cut.store(cut, Ordering::Release);
                let events = out.parser.finish();
                out.send(events);
            }
            Chain::Failed(kind) => {
                let mut events = out.parser.close();
                events.push(AnswerEvent::Error(kind));
                out.send(events);
            }
        }
    }
}
