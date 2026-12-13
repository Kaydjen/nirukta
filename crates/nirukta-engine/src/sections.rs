//! Incremental parser of the tagged-markdown answer format.
//!
//! The model writes sections, each opened by a line holding only `[[name]]`.
//! Text deltas of any granularity go in; section events come out.

use nirukta_core::AnswerEvent;

const DEFAULT_SECTION: &str = "body";

#[derive(Debug, Default)]
pub struct SectionParser {
    /// Received text not yet turned into events (a possible partial tag).
    buf: String,
    line_start: bool,
    current: Option<String>,
    /// Whether the current section already got visible content.
    has_content: bool,
    /// Trailing whitespace held back until more content follows.
    held: String,
}

impl SectionParser {
    pub fn new() -> Self {
        Self { line_start: true, ..Self::default() }
    }

    /// Feeds one text delta.
    pub fn push(&mut self, chunk: &str) -> Vec<AnswerEvent> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        self.drain(false, &mut out);
        out
    }

    /// Flushes pending text and closes the open section; no `Done`.
    pub fn close(&mut self) -> Vec<AnswerEvent> {
        let mut out = Vec::new();
        self.drain(true, &mut out);
        if self.current.take().is_some() {
            out.push(AnswerEvent::SectionEnd);
        }
        self.held.clear();
        out
    }

    /// `close` followed by `Done`.
    pub fn finish(&mut self) -> Vec<AnswerEvent> {
        let mut out = self.close();
        out.push(AnswerEvent::Done);
        out
    }

    fn drain(&mut self, last: bool, out: &mut Vec<AnswerEvent>) {
        while !self.buf.is_empty() {
            if self.line_start && self.buf.starts_with('[') {
                match tag_at(&self.buf) {
                    Tag::Full { name, len } => {
                        self.buf.drain(..len);
                        self.open(name, out);
                        continue;
                    }
                    Tag::Maybe if !last => return,
                    Tag::Maybe => {
                        // A tag at the very end of the stream has no newline after it.
                        let trimmed = self.buf.trim_end();
                        if let Some(name) = trimmed.strip_prefix("[[").and_then(|r| r.strip_suffix("]]"))
                            && valid_name(name)
                        {
                            let name = name.to_string();
                            self.buf.clear();
                            self.open(name, out);
                            return;
                        }
                    }
                    Tag::No => {}
                }
            }
            let end = self.buf.find('\n').map_or(self.buf.len(), |i| i + 1);
            let line: String = self.buf.drain(..end).collect();
            self.line_start = line.ends_with('\n');
            self.text(&line, out);
        }
    }

    fn open(&mut self, name: String, out: &mut Vec<AnswerEvent>) {
        if self.current.take().is_some() {
            out.push(AnswerEvent::SectionEnd);
        }
        self.held.clear();
        self.has_content = false;
        out.push(AnswerEvent::SectionStart { name: name.clone() });
        self.current = Some(name);
        self.line_start = true;
    }

    fn text(&mut self, s: &str, out: &mut Vec<AnswerEvent>) {
        let mut text = std::mem::take(&mut self.held);
        text.push_str(s);
        let keep = text.trim_end().len();
        self.held = text.split_off(keep);
        if !self.has_content {
            text = text.trim_start().to_string();
        }
        if text.is_empty() {
            return;
        }
        if self.current.is_none() {
            self.current = Some(DEFAULT_SECTION.to_string());
            out.push(AnswerEvent::SectionStart { name: DEFAULT_SECTION.to_string() });
        }
        self.has_content = true;
        out.push(AnswerEvent::Delta(text));
    }
}

enum Tag {
    Full { name: String, len: usize },
    /// The buffer is a prefix of a possible tag line; wait for more text.
    Maybe,
    No,
}

fn name_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(name_byte)
}

/// Classifies the start of `s`, which begins with `[`, as a tag line.
fn tag_at(s: &str) -> Tag {
    let b = s.as_bytes();
    if b.len() == 1 {
        return Tag::Maybe;
    }
    if b[1] != b'[' {
        return Tag::No;
    }
    let after_open = &b[2..];
    let name_len = after_open.iter().take_while(|c| name_byte(**c)).count();
    let tail = &after_open[name_len..];
    if tail.is_empty() {
        return Tag::Maybe;
    }
    if name_len == 0 || tail[0] != b']' {
        return Tag::No;
    }
    if tail.len() == 1 {
        return Tag::Maybe;
    }
    if tail[1] != b']' {
        return Tag::No;
    }
    // "[[name]]" is complete: only blanks may precede the newline.
    let after = &tail[2..];
    let blanks = after.iter().take_while(|c| matches!(**c, b' ' | b'\t' | b'\r')).count();
    match after.get(blanks) {
        Some(b'\n') => Tag::Full { name: s[2..2 + name_len].to_string(), len: 2 + name_len + 2 + blanks + 1 },
        Some(_) => Tag::No,
        None => Tag::Maybe,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AnswerEvent::*;

    fn run(chunks: &[&str]) -> Vec<AnswerEvent> {
        let mut p = SectionParser::new();
        let mut out: Vec<_> = chunks.iter().flat_map(|c| p.push(c)).collect();
        out.extend(p.finish());
        out
    }

    /// Merges adjacent deltas so tests do not depend on chunking.
    fn norm(events: Vec<AnswerEvent>) -> Vec<AnswerEvent> {
        let mut out: Vec<AnswerEvent> = Vec::new();
        for e in events {
            if let (Delta(add), Some(Delta(last))) = (&e, out.last_mut()) {
                last.push_str(add);
            } else {
                out.push(e);
            }
        }
        out
    }

    fn start(n: &str) -> AnswerEvent {
        SectionStart { name: n.into() }
    }
    fn d(t: &str) -> AnswerEvent {
        Delta(t.into())
    }

    #[test]
    fn many_sections() {
        let ev = norm(run(&["[[translation]]\nПривет, мир\n\n[[notes]]\nНичего.\n"]));
        assert_eq!(ev, [start("translation"), d("Привет, мир"), SectionEnd, start("notes"), d("Ничего."), SectionEnd, Done]);
    }

    #[test]
    fn tag_split_across_chunks() {
        let ev = norm(run(&["[[", "transla", "tion]", "]", "\nhi\n[", "[notes]]\nx"]));
        assert_eq!(ev, [start("translation"), d("hi"), SectionEnd, start("notes"), d("x"), SectionEnd, Done]);
    }

    #[test]
    fn char_by_char_equals_whole() {
        let text = "intro\n[[a]]\none\ntwo\n\n[[b]]\n[[c]]\nthree [[not a tag]] end\n";
        let chars: Vec<String> = text.chars().map(String::from).collect();
        let refs: Vec<&str> = chars.iter().map(String::as_str).collect();
        assert_eq!(norm(run(&refs)), norm(run(&[text])));
    }

    #[test]
    fn text_before_first_tag_goes_to_body() {
        let ev = norm(run(&["Just text\n[[notes]]\nn"]));
        assert_eq!(ev, [start("body"), d("Just text"), SectionEnd, start("notes"), d("n"), SectionEnd, Done]);
    }

    #[test]
    fn no_tags_at_all() {
        assert_eq!(norm(run(&["plain"])), [start("body"), d("plain"), SectionEnd, Done]);
    }

    #[test]
    fn empty_section_and_unknown_name() {
        let ev = norm(run(&["[[notes]]\n\n[[weird_name-2]]\nx"]));
        assert_eq!(ev, [start("notes"), SectionEnd, start("weird_name-2"), d("x"), SectionEnd, Done]);
    }

    #[test]
    fn brackets_in_text_are_not_tags() {
        let ev = norm(run(&["[[a]]\nsee [[b]] and\n[[B]] and [ok]\n[[c]] tail\n"]));
        assert_eq!(ev, [start("a"), d("see [[b]] and\n[[B]] and [ok]\n[[c]] tail"), SectionEnd, Done]);
    }

    #[test]
    fn cut_stream_keeps_partial_text() {
        let mut p = SectionParser::new();
        let mut ev = p.push("[[translation]]\nhalf a sen");
        ev.extend(p.push("\n[[no"));
        ev.extend(p.close());
        assert_eq!(norm(ev), [start("translation"), d("half a sen\n[[no"), SectionEnd]);
    }

    #[test]
    fn tag_without_newline_at_end_of_stream() {
        assert_eq!(norm(run(&["[[a]]\nx\n[[b]]"])), [start("a"), d("x"), SectionEnd, start("b"), SectionEnd, Done]);
    }

    #[test]
    fn crlf_after_tag() {
        assert_eq!(norm(run(&["[[a]]\r\nx"])), [start("a"), d("x"), SectionEnd, Done]);
    }
}
