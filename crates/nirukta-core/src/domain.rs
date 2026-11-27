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

/// Markdown of a model answer as plain text: emphasis, code and heading marks removed,
/// escapes undone, list numbers and bullets kept.
pub fn strip_markdown(md: &str) -> String {
    let mut lines = vec![];
    for line in md.lines() {
        let mut l = line.trim_end().to_string();
        let t = l.trim_start();
        if t.starts_with('#') {
            l = t.trim_start_matches('#').trim_start().to_string();
        }
        let mut out = String::with_capacity(l.len());
        let chars: Vec<char> = l.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let next = chars.get(i + 1).copied();
            match c {
                '\\' if next.is_some_and(|n| n.is_ascii_punctuation()) => {
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                '*' | '_' | '~' if next == Some(c) => {
                    i += 2;
                    continue;
                }
                '`' => {}
                // a lone `*` or `_` around a word is emphasis, inside a word or a bullet it is text
                '*' | '_' => {
                    let prev_word = i > 0 && chars[i - 1].is_alphanumeric();
                    let next_word = next.is_some_and(char::is_alphanumeric);
                    let bullet = c == '*' && out.trim().is_empty() && next == Some(' ');
                    if bullet {
                        out.push('-');
                    } else if prev_word && next_word {
                        out.push(c);
                    }
                }
                _ => out.push(c),
            }
            i += 1;
        }
        lines.push(out);
    }
    lines.join("
")
}

/// The answer a Copy button hands over: the corrected text of a proofread, the translation
/// of a translate or region run, else every section as plain text.
pub fn answer_plain_text(sections: &[Section]) -> String {
    let find = |name: &str| sections.iter().find(|s| s.name.eq_ignore_ascii_case(name)).filter(|s| !s.markdown.trim().is_empty());
    if let Some(s) = find("corrected").or_else(|| find("translation")) {
        return strip_markdown(s.markdown.trim());
    }
    sections.iter().map(|s| strip_markdown(s.markdown.trim())).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("

")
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
    fn markdown_becomes_plain_text() {
        assert_eq!(strip_markdown("**word** (noun) - *слово*"), "word (noun) - слово");
        assert_eq!(strip_markdown("1. a
2. `b`
* c"), "1. a
2. b
- c");
        assert_eq!(strip_markdown("## Title
snake_case and 2*3"), "Title
snake_case and 2*3");
        assert_eq!(strip_markdown("\\*literal\\*"), "*literal*");
        assert_eq!(strip_markdown("~~old~~ new"), "old new");
    }

    #[test]
    fn copy_text_prefers_corrected_then_translation() {
        let sec = |n: &str, m: &str| Section { name: n.into(), markdown: m.into() };
        let pf = [sec("corrected", " Fixed **text**
"), sec("changes", "- x")];
        assert_eq!(answer_plain_text(&pf), "Fixed text");
        let tr = [sec("translation", "Привет"), sec("notes", "n")];
        assert_eq!(answer_plain_text(&tr), "Привет");
        let lk = [sec("headword", "**w**"), sec("senses", "1. a")];
        assert_eq!(answer_plain_text(&lk), "w

1. a");
    }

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
