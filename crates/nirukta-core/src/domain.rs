//! Domain types shared by the engine, the platform layer and the UI.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Translate,
    Region,
    Proofread,
}

/// What the user handed to the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Text(String),
    /// PNG bytes of a captured screen region.
    Png(Vec<u8>),
}

/// One earlier exchange of a follow-up thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub question: String,
    pub answer: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub mode: Mode,
    pub input: Input,
    /// Target language code, e.g. `ru`.
    pub target_lang: String,
    /// Earlier turns when this request is a follow-up; empty for a fresh one.
    pub thread: Vec<Turn>,
}

/// A named block of the answer (e.g. "Meaning", "Examples") rendered as markdown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Section {
    pub name: String,
    pub markdown: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Every key and model of the chain is out of quota.
    QuotaAllKeys,
    Network,
    NoSelection,
    UnreadableRegion,
    Other,
}

/// Streamed answer: sections open, grow by deltas, close; then `Done` or `Error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerEvent {
    SectionStart { name: String },
    Delta(String),
    SectionEnd,
    Done,
    Error(ErrorKind),
}
