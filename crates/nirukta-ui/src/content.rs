//! What the popup says: the streamed answer turned into display blocks.

use nirukta_core::{AnswerEvent, ErrorKind, Mode, Section};

pub const KIND_TITLE: i32 = 0;
pub const KIND_BODY: i32 = 1;
pub const KIND_LEAD: i32 = 2;
pub const KIND_DIM: i32 = 3;
pub const KIND_DIFF: i32 = 4;
/// A follow-up question the user asked.
pub const KIND_ASK: i32 = 5;

/// One display block: a kind (font and colour) and markdown text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockSpec {
    pub kind: i32,
    pub markdown: String,
}

/// What the error card says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorView {
    pub title: &'static str,
    pub body: &'static str,
    /// Label of the one helpful button; empty = no button.
    pub button: &'static str,
}

pub fn error_view(kind: ErrorKind) -> ErrorView {
    match kind {
        ErrorKind::QuotaAllKeys => ErrorView {
            title: "Daily limit reached on all models",
            body: "Every key and model in your list has used its free requests for today. Add another key or change the model order in the config.",
            button: "Open config",
        },
        ErrorKind::Network => ErrorView {
            title: "No connection",
            body: "Gemini could not be reached. Check the internet connection and try again.",
            button: "Try again",
        },
        ErrorKind::NoSelection => ErrorView {
            title: "Nothing selected",
            body: "Select some text in the app first, then press the hotkey again.",
            button: "",
        },
        ErrorKind::UnreadableRegion => ErrorView {
            title: "Cannot read the region",
            body: "No text could be read from the dragged area. Try a larger region.",
            button: "Try again",
        },
        ErrorKind::Other => ErrorView {
            title: "Something went wrong",
            body: "The request failed. The log has the details.",
            button: "Try again",
        },
    }
}

/// A follow-up question with its streamed answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowTurn {
    pub question: String,
    pub sections: Vec<Section>,
    pub done: bool,
}

/// The popup content as built from the answer events.
#[derive(Debug, Clone)]
pub struct Content {
    pub mode: Mode,
    pub sections: Vec<Section>,
    pub done: bool,
    pub error: Option<ErrorKind>,
    /// The text the answer is about (proofread: marks the changes).
    pub source: Option<String>,
    /// Follow-up questions asked after the first answer, oldest first.
    pub followups: Vec<FollowTurn>,
}

/// Everything the scene needs to draw the content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub blocks: Vec<BlockSpec>,
    pub loading: bool,
    pub has_replace: bool,
    pub error: Option<ErrorView>,
}

impl Content {
    pub fn new(mode: Mode, source: Option<String>) -> Content {
        Content { mode, sections: vec![], done: false, error: None, source, followups: vec![] }
    }

    /// Appends a follow-up question; the next streamed events belong to its answer.
    pub fn begin_followup(&mut self, question: &str) {
        self.followups.push(FollowTurn { question: question.to_string(), sections: vec![], done: false });
    }

    pub fn apply(&mut self, event: &AnswerEvent) {
        let (sections, done) = match self.followups.last_mut() {
            Some(f) => (&mut f.sections, &mut f.done),
            None => (&mut self.sections, &mut self.done),
        };
        match event {
            AnswerEvent::SectionStart { name } => {
                sections.push(Section { name: name.clone(), markdown: String::new() });
            }
            AnswerEvent::Delta(d) => {
                if sections.is_empty() {
                    sections.push(Section { name: "body".into(), markdown: String::new() });
                }
                if let Some(s) = sections.last_mut() {
                    s.markdown.push_str(d);
                }
            }
            AnswerEvent::SectionEnd => {}
            AnswerEvent::Done => *done = true,
            AnswerEvent::Error(kind) => self.error = Some(*kind),
        }
    }

    fn corrected(&self) -> Option<&str> {
        self.sections
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case("corrected"))
            .map(|s| s.markdown.trim())
            .filter(|t| !t.is_empty())
    }

    /// The replace button shows for a finished proofread with corrected text.
    pub fn has_replace(&self) -> bool {
        self.mode == Mode::Proofread && self.done && self.error.is_none() && self.corrected().is_some()
    }

    pub fn view(&self) -> View {
        if let Some(kind) = self.error {
            return View { blocks: vec![], loading: false, has_replace: false, error: Some(error_view(kind)) };
        }
        let source = self.source.as_deref().filter(|_| self.done);
        let mut blocks = section_blocks(&self.sections, source);
        for f in &self.followups {
            blocks.push(BlockSpec { kind: KIND_ASK, markdown: escape_md(f.question.trim()) });
            blocks.extend(section_blocks(&f.sections, None));
        }
        let finished = self.followups.last().map_or(self.done, |f| f.done);
        View { blocks, loading: !finished, has_replace: self.has_replace() && self.followups.is_empty(), error: None }
    }
}

/// Display blocks of one answer; `source` (proofread, finished) marks the corrected text against it.
fn section_blocks(sections: &[Section], source: Option<&str>) -> Vec<BlockSpec> {
    let mut blocks = vec![];
    let mut push = |kind: i32, md: &str| {
        let md = md.trim();
        if !md.is_empty() {
            blocks.push(BlockSpec { kind, markdown: md.to_string() });
        }
    };
    for s in sections {
        let md = s.markdown.as_str();
        match s.name.to_ascii_lowercase().as_str() {
            "headword" => {
                let md = md.trim();
                match md.split_once('\n') {
                    Some((first, rest)) => {
                        push(KIND_TITLE, first);
                        push(KIND_LEAD, rest);
                    }
                    None => push(KIND_TITLE, md),
                }
            }
            "senses" => push(KIND_BODY, md),
            "examples" | "notes" | "changes" | "source" => push(KIND_DIM, md),
            "translation" => push(KIND_LEAD, md),
            "corrected" => match source.map(|src| mark_changes(src, md.trim())) {
                Some(m) => push(KIND_DIFF, &m),
                None => push(KIND_DIFF, &escape_md(md.trim())),
            },
            _ => push(KIND_BODY, md),
        }
    }
    blocks
}

/// English name of a language code for the language menu; unknown codes show as written.
pub fn language_name(code: &str) -> String {
    let name = match code.to_ascii_lowercase().as_str() {
        "ru" => "Russian",
        "en" => "English",
        "uk" => "Ukrainian",
        "pl" => "Polish",
        "de" => "German",
        "fr" => "French",
        "es" => "Spanish",
        "it" => "Italian",
        "pt" => "Portuguese",
        "tr" => "Turkish",
        "zh" => "Chinese",
        "ja" => "Japanese",
        "ko" => "Korean",
        _ => return code.to_string(),
    };
    name.to_string()
}

/// Escapes markdown control characters so model text is shown as written.
pub fn escape_md(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '*' | '_' | '~' | '`' | '<' | '>' | '[' | ']' | '#') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Words of `text`, each flagged with whether a line break precedes it.
fn words(text: &str) -> Vec<(bool, &str)> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        for (j, w) in line.split_whitespace().enumerate() {
            out.push((i > 0 && j == 0, w));
        }
    }
    out
}

/// Corrected text as markdown: removed words dim and struck through with a red dot, inserted words underlined.
pub fn mark_changes(source: &str, corrected: &str) -> String {
    let a: Vec<&str> = words(source).into_iter().map(|(_, w)| w).collect();
    let b = words(corrected);
    // longest common subsequence table
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j].1 { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let mut out = String::new();
    let (mut i, mut j) = (0, 0);
    let sep = |out: &mut String, brk: bool| {
        if !out.is_empty() {
            out.push_str(if brk { "  \n" } else { " " });
        }
    };
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j].1 {
            sep(&mut out, b[j].0);
            out.push_str(&escape_md(b[j].1));
            i += 1;
            j += 1;
            continue;
        }
        // one run of removed words and inserted words between two matches
        let (mut del, mut ins) = (vec![], vec![]);
        let brk = b.get(j).is_some_and(|w| w.0);
        while (i < n || j < m) && !(i < n && j < m && a[i] == b[j].1) {
            if j < m && (i >= n || lcs[i][j + 1] >= lcs[i + 1][j]) {
                ins.push(b[j].1);
                j += 1;
            } else {
                del.push(a[i]);
                i += 1;
            }
        }
        sep(&mut out, brk);
        if !del.is_empty() {
            out.push_str(&format!("~~<font color=\"#9c9c9c\">{}</font>~~<font color=\"#e5383b\">\u{2d9}</font>", escape_md(&del.join(" "))));
        }
        if !ins.is_empty() {
            if !del.is_empty() {
                out.push(' ');
            }
            out.push_str(&format!("<u>{}</u>", escape_md(&ins.join(" "))));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(mode: Mode, events: &[AnswerEvent], source: Option<&str>) -> Content {
        let mut c = Content::new(mode, source.map(String::from));
        for e in events {
            c.apply(e);
        }
        c
    }

    fn sec(name: &str) -> AnswerEvent {
        AnswerEvent::SectionStart { name: name.into() }
    }

    fn d(t: &str) -> AnswerEvent {
        AnswerEvent::Delta(t.into())
    }

    #[test]
    fn follows_the_stream() {
        let mut c = Content::new(Mode::Translate, None);
        assert!(c.view().blocks.is_empty());
        assert!(c.view().loading);
        c.apply(&sec("translation"));
        c.apply(&d("Привет"));
        assert_eq!(c.view().blocks, vec![BlockSpec { kind: KIND_LEAD, markdown: "Привет".into() }]);
        c.apply(&AnswerEvent::Done);
        assert!(!c.view().loading);
        c.apply(&AnswerEvent::Error(ErrorKind::Network));
        let v = c.view();
        assert!(v.blocks.is_empty() && v.error.is_some());
    }

    #[test]
    fn lookup_splits_the_headword() {
        let c = feed(
            Mode::Translate,
            &[sec("headword"), d("**word** (noun)\nслово"), sec("senses"), d("1. a\n2. b"), sec("notes"), d("n"), AnswerEvent::Done],
            None,
        );
        let kinds: Vec<i32> = c.view().blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, [KIND_TITLE, KIND_LEAD, KIND_BODY, KIND_DIM]);
    }

    #[test]
    fn follow_up_answers_append_below_the_first() {
        let mut c = feed(Mode::Translate, &[sec("translation"), d("Привет"), AnswerEvent::Done], None);
        c.begin_followup("is it formal?");
        let v = c.view();
        assert!(v.loading, "the follow-up answer is pending");
        assert_eq!(v.blocks.last().map(|b| b.kind), Some(KIND_ASK));
        c.apply(&sec("translation"));
        c.apply(&d("Да"));
        c.apply(&AnswerEvent::Done);
        let v = c.view();
        assert!(!v.loading);
        let kinds: Vec<i32> = v.blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, [KIND_LEAD, KIND_ASK, KIND_LEAD]);
        assert_eq!(v.blocks[0].markdown, "Привет", "the first answer is untouched");
    }

    #[test]
    fn replace_needs_a_finished_proofread() {
        let ev = [sec("corrected"), d("Fixed"), sec("changes"), d("- x")];
        let c = feed(Mode::Proofread, &ev, None);
        assert!(!c.has_replace());
        let mut c = c;
        c.apply(&AnswerEvent::Done);
        assert!(c.has_replace() && c.view().has_replace);
        let t = feed(Mode::Translate, &[sec("corrected"), d("x"), AnswerEvent::Done], None);
        assert!(!t.has_replace());
    }

    #[test]
    fn changes_are_marked() {
        let m = mark_changes("Ths is a tset.", "This is a test.");
        assert!(m.contains("~~<font color=\"#9c9c9c\">Ths</font>~~"), "{m}");
        assert!(m.contains("<u>This</u>"), "{m}");
        assert!(m.contains(" is a "), "{m}");
        assert_eq!(mark_changes("same text", "same text"), "same text");
        assert!(mark_changes("a b", "a * b").contains("<u>\\*</u>"));
    }

    #[test]
    fn marked_text_parses_as_markdown() {
        let m = mark_changes("Yesterday I have gone to shop", "Yesterday I went to the shop");
        let st = slint::StyledText::from_markdown(&m);
        assert!(st.is_ok(), "{m}: {:?}", st.err());
        let st = slint::StyledText::from_markdown("1. one\n2. two\n\n- a\n- b\n\n**x** (y)");
        assert!(st.is_ok());
    }

    #[test]
    fn every_error_has_plain_words() {
        for k in [ErrorKind::QuotaAllKeys, ErrorKind::Network, ErrorKind::NoSelection, ErrorKind::UnreadableRegion, ErrorKind::Other] {
            let v = error_view(k);
            assert!(!v.title.is_empty() && !v.body.is_empty());
        }
        assert_eq!(error_view(ErrorKind::NoSelection).button, "");
    }
}
