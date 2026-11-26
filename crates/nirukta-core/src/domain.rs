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

/// How a text selection is treated by the translate command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    /// A single word or short term: answered as a dictionary card.
    Lookup,
    /// A phrase or paragraph: answered as a natural translation.
    Translate,
}

/// One word, or up to three words without sentence punctuation, is a lookup;
/// anything else is a translation.
pub fn classify(text: &str) -> TextKind {
    let text = text.trim();
    let words = text.split_whitespace().count();
    let sentence_like = text.chars().any(|c| matches!(c, '.' | '!' | '?' | ',' | ';' | ':' | '…' | '\n' | '\r'));
    if (1..=3).contains(&words) && !sentence_like && text.chars().count() <= 60 {
        TextKind::Lookup
    } else {
        TextKind::Translate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_words_and_phrases() {
        assert_eq!(classify("  serendipity "), TextKind::Lookup);
        assert_eq!(classify("give up"), TextKind::Lookup);
        assert_eq!(classify("ice cream cone"), TextKind::Lookup);
        assert_eq!(classify("this is four words"), TextKind::Translate);
        assert_eq!(classify("Hello, world"), TextKind::Translate);
        assert_eq!(classify("Stop."), TextKind::Translate);
        assert_eq!(classify("two\nlines"), TextKind::Translate);
        assert_eq!(classify(""), TextKind::Translate);
    }
}
