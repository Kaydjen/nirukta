//! Prompt templates: built-in defaults, overridable by files in `prompts_dir`.

use std::path::PathBuf;

use nirukta_core::{Input, Mode, Request, TextKind, classify};

/// Which prompt a request uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Lookup,
    Translate,
    Proofread,
    Region,
}

impl PromptKind {
    /// Picks the prompt of a request: images are read, proofread stays proofread,
    /// other text is a lookup (word) or a translation (phrase).
    pub fn of(request: &Request) -> Self {
        // A follow-up keeps the kind of the conversation: its input is a question, not text to translate.
        if let Some(first) = request.thread.first() {
            return match request.mode {
                Mode::Region => Self::Region,
                Mode::Proofread => Self::Proofread,
                Mode::Translate => match classify(&first.question) {
                    TextKind::Lookup => Self::Lookup,
                    TextKind::Translate => Self::Translate,
                },
            };
        }
        match (&request.input, request.mode) {
            (Input::Png(_), _) => Self::Region,
            (Input::Text(_), Mode::Proofread) => Self::Proofread,
            (Input::Text(t), _) => match classify(t) {
                TextKind::Lookup => Self::Lookup,
                TextKind::Translate => Self::Translate,
            },
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Lookup => "lookup",
            Self::Translate => "translate",
            Self::Proofread => "proofread",
            Self::Region => "region",
        }
    }

    fn builtin(self) -> &'static str {
        match self {
            Self::Lookup => include_str!("../prompts/lookup.md"),
            Self::Translate => include_str!("../prompts/translate.md"),
            Self::Proofread => include_str!("../prompts/proofread.md"),
            Self::Region => include_str!("../prompts/region.md"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Prompts {
    dir: Option<PathBuf>,
}

impl Prompts {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir }
    }

    /// The system instruction for `kind`, placeholders filled. Starts with a
    /// marker line naming the prompt kind.
    pub fn system(&self, kind: PromptKind, target_lang: &str, follow_up: bool) -> String {
        let template = self
            .dir
            .as_ref()
            .and_then(|d| std::fs::read_to_string(d.join(format!("{}.md", kind.name()))).ok())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| kind.builtin().to_string());
        let mut text = template
            .replace("{target_lang_name}", language_name(target_lang))
            .replace("{target_lang}", target_lang);
        if follow_up {
            text.push_str(
                "\nThe user continues the conversation: answer their latest message, using the same sections.\n",
            );
        }
        format!("<!-- nirukta:mode={} -->\n{text}", kind.name())
    }
}

fn language_name(code: &str) -> &str {
    match code.to_ascii_lowercase().as_str() {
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
        _ => code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(mode: Mode, input: Input) -> Request {
        Request { mode, input, target_lang: "ru".into(), thread: vec![] }
    }

    #[test]
    fn kind_selection() {
        assert_eq!(PromptKind::of(&req(Mode::Translate, Input::Text("word".into()))), PromptKind::Lookup);
        assert_eq!(PromptKind::of(&req(Mode::Translate, Input::Text("a whole sentence here.".into()))), PromptKind::Translate);
        assert_eq!(PromptKind::of(&req(Mode::Proofread, Input::Text("word".into()))), PromptKind::Proofread);
        assert_eq!(PromptKind::of(&req(Mode::Region, Input::Png(vec![1]))), PromptKind::Region);
        let mut follow = req(Mode::Translate, Input::Text("what does it mean here?".into()));
        follow.thread = vec![nirukta_core::Turn { question: "word".into(), answer: "x".into() }];
        assert_eq!(PromptKind::of(&follow), PromptKind::Lookup);
    }

    #[test]
    fn defaults_and_override() {
        let p = Prompts::new(None).system(PromptKind::Lookup, "ru", false);
        assert!(p.starts_with("<!-- nirukta:mode=lookup -->"));
        assert!(p.contains("Russian (ru)") && !p.contains("{target_lang"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lookup.md"), "custom {target_lang}").unwrap();
        let p = Prompts::new(Some(dir.path().into()));
        assert!(p.system(PromptKind::Lookup, "pl", false).ends_with("custom pl"));
        assert!(p.system(PromptKind::Translate, "pl", false).contains("translator"));
    }
}
