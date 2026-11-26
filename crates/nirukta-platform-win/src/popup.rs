//! Placeholder popup: content model and GDI drawing. The window itself lives
//! in `ui.rs`. Replaced by the glass popup later; kept small on purpose.

use nirukta_core::{AnswerEvent, ErrorKind, Mode, Section};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, FillRect, FrameRect, HDC,
    HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, CLIP_DEFAULT_PRECIS,
};
use windows::core::w;

pub const BG: COLORREF = rgb(0x12, 0x12, 0x14);
pub const BORDER: COLORREF = rgb(0x2c, 0x2c, 0x31);
pub const TEXT: COLORREF = rgb(0xde, 0xde, 0xde);
pub const DIM: COLORREF = rgb(0x8a, 0x8a, 0x92);
pub const RED: COLORREF = rgb(0xe5, 0x48, 0x4d);
pub const BUTTON: COLORREF = rgb(0xc9, 0x35, 0x3a);

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

/// What the popup shows.
#[derive(Debug, Clone)]
pub struct Model {
    pub mode: Mode,
    pub sections: Vec<Section>,
    pub done: bool,
    pub error: Option<ErrorKind>,
}

impl Model {
    pub fn new(mode: Mode) -> Model {
        Model { mode, sections: vec![], done: false, error: None }
    }

    pub fn apply(&mut self, event: &AnswerEvent) {
        match event {
            AnswerEvent::SectionStart { name } => {
                self.sections.push(Section { name: name.clone(), markdown: String::new() });
            }
            AnswerEvent::Delta(d) => {
                if self.sections.is_empty() {
                    self.sections.push(Section { name: "body".into(), markdown: String::new() });
                }
                if let Some(s) = self.sections.last_mut() {
                    s.markdown.push_str(d);
                }
            }
            AnswerEvent::SectionEnd => {}
            AnswerEvent::Done => self.done = true,
            AnswerEvent::Error(kind) => self.error = Some(*kind),
        }
    }

    /// The replace button shows for a finished proofread with corrected text.
    pub fn has_replace(&self) -> bool {
        self.mode == Mode::Proofread
            && self.done
            && self.error.is_none()
            && self.sections.iter().any(|s| s.name.eq_ignore_ascii_case("corrected") && !s.markdown.trim().is_empty())
    }

    /// Display blocks, top to bottom.
    pub fn blocks(&self) -> Vec<Block> {
        let mut out = vec![];
        let single = self.sections.len() == 1;
        for s in &self.sections {
            if !single {
                out.push(Block { kind: Kind::Head, text: s.name.to_uppercase() });
            }
            out.push(Block { kind: Kind::Body, text: strip_md(&s.markdown) });
        }
        if let Some(kind) = self.error {
            out.push(Block { kind: Kind::Error, text: error_text(kind).into() });
        } else if out.is_empty() {
            out.push(Block { kind: Kind::Head, text: "...".into() });
        }
        out
    }
}

fn error_text(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::QuotaAllKeys => "Quota exhausted for every key",
        ErrorKind::Network => "Network error",
        ErrorKind::NoSelection => "No text selected",
        ErrorKind::UnreadableRegion => "Cannot read the region",
        ErrorKind::Other => "Something went wrong",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Head,
    Body,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    pub text: String,
}

/// Plain-text rendition of markdown for the GDI popup: drops emphasis and code
/// marks and heading hashes, turns list dashes into bullets.
pub fn strip_md(md: &str) -> String {
    let mut out = Vec::new();
    for line in md.trim().lines() {
        let l = line.trim_end();
        let t = l.trim_start();
        let indent = &l[..l.len() - t.len()];
        let t = t.trim_start_matches('#').trim_start();
        let t = match t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            Some(rest) => format!("\u{2022} {rest}"),
            None => t.to_string(),
        };
        out.push(format!("{indent}{}", t.replace("**", "").replace("__", "").replace('`', "")));
    }
    out.join("\r\n")
}

/// Fonts for one DPI.
pub struct Fonts {
    pub dpi: u32,
    body: HFONT,
    head: HFONT,
}

impl Fonts {
    pub fn new(dpi: u32) -> Fonts {
        let make = |px: i32, weight: i32| {
            let height = -(px * dpi as i32 / 96);
            // SAFETY: plain GDI call with a static face name.
            unsafe {
                CreateFontW(
                    height,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    FF_DONTCARE.0 as u32,
                    w!("Segoe UI"),
                )
            }
        };
        Fonts { dpi, body: make(14, FW_NORMAL.0 as i32), head: make(11, FW_SEMIBOLD.0 as i32) }
    }

    fn for_kind(&self, kind: Kind) -> HFONT {
        if kind == Kind::Head { self.head } else { self.body }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        // SAFETY: the fonts are ours and no longer selected anywhere.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.body.0));
            let _ = DeleteObject(HGDIOBJ(self.head.0));
        }
    }
}

/// Positions of everything inside the popup, in client pixels.
pub struct Layout {
    pub blocks: Vec<(Block, RECT)>,
    pub button: Option<RECT>,
    pub height: i32,
}

fn pad(scale: f32) -> i32 {
    (14.0 * scale) as i32
}

/// Lays out the model for a client width of `width` px.
pub fn layout(hdc: HDC, fonts: &Fonts, model: &Model, width: i32) -> Layout {
    let scale = fonts.dpi as f32 / 96.0;
    let p = pad(scale);
    let inner = (width - 2 * p).max(10);
    let mut y = p;
    let mut blocks = vec![];
    for block in model.blocks() {
        let gap = if block.kind == Kind::Head && !blocks.is_empty() { (8.0 * scale) as i32 } else { 0 };
        y += gap;
        let mut rc = RECT { left: 0, top: 0, right: inner, bottom: 0 };
        // An empty slice would hand DrawTextW a dangling pointer; empty blocks just take the minimum height.
        if !block.text.is_empty() {
            let mut text: Vec<u16> = block.text.encode_utf16().collect();
            // SAFETY: hdc is a valid DC; the font is ours.
            unsafe {
                SelectObject(hdc, HGDIOBJ(fonts.for_kind(block.kind).0));
                DrawTextW(hdc, &mut text, &mut rc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
            }
        }
        let h = rc.bottom.max((12.0 * scale) as i32);
        blocks.push((block, RECT { left: p, top: y, right: p + inner, bottom: y + h }));
        y += h + (4.0 * scale) as i32;
    }
    let mut button = None;
    if model.has_replace() {
        y += (6.0 * scale) as i32;
        let (bw, bh) = ((92.0 * scale) as i32, (30.0 * scale) as i32);
        button = Some(RECT { left: width - p - bw, top: y, right: width - p, bottom: y + bh });
        y += bh;
    }
    Layout { blocks, button, height: y + p }
}

/// Draws the popup into `hdc` (client size `w` x `h`).
pub fn paint(hdc: HDC, fonts: &Fonts, layout: &Layout, w: i32, h: i32) {
    let full = RECT { left: 0, top: 0, right: w, bottom: h };
    // SAFETY: brushes are created and freed here; DC and fonts are valid.
    unsafe {
        let bg = CreateSolidBrush(BG);
        FillRect(hdc, &full, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));
        let border = CreateSolidBrush(BORDER);
        FrameRect(hdc, &full, border);
        let _ = DeleteObject(HGDIOBJ(border.0));
        SetBkMode(hdc, TRANSPARENT);
        for (block, rc) in layout.blocks.iter().filter(|(b, _)| !b.text.is_empty()) {
            SelectObject(hdc, HGDIOBJ(fonts.for_kind(block.kind).0));
            SetTextColor(
                hdc,
                match block.kind {
                    Kind::Head => DIM,
                    Kind::Body => TEXT,
                    Kind::Error => RED,
                },
            );
            let mut rc = *rc;
            let mut text: Vec<u16> = block.text.encode_utf16().collect();
            DrawTextW(hdc, &mut text, &mut rc, DT_WORDBREAK | DT_NOPREFIX);
        }
        if let Some(rc) = layout.button {
            let brush = CreateSolidBrush(BUTTON);
            FillRect(hdc, &rc, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            SelectObject(hdc, HGDIOBJ(fonts.for_kind(Kind::Body).0));
            SetTextColor(hdc, rgb(0xff, 0xff, 0xff));
            let mut rc = rc;
            let mut text: Vec<u16> = "Replace".encode_utf16().collect();
            DrawTextW(hdc, &mut text, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_is_flattened() {
        assert_eq!(strip_md("**word** (noun)\n- one\n- `two`"), "word (noun)\r\n\u{2022} one\r\n\u{2022} two");
        assert_eq!(strip_md("## Title\ntext"), "Title\r\ntext");
        assert_eq!(strip_md("  \n"), "");
    }

    #[test]
    fn model_follows_the_stream() {
        let mut m = Model::new(Mode::Proofread);
        assert_eq!(m.blocks().len(), 1);
        assert!(!m.has_replace());
        for e in [
            AnswerEvent::SectionStart { name: "corrected".into() },
            AnswerEvent::Delta("Fixed text".into()),
            AnswerEvent::SectionEnd,
            AnswerEvent::SectionStart { name: "changes".into() },
            AnswerEvent::Delta("- a".into()),
            AnswerEvent::SectionEnd,
        ] {
            m.apply(&e);
        }
        assert!(!m.has_replace(), "not before Done");
        m.apply(&AnswerEvent::Done);
        assert!(m.has_replace());
        assert_eq!(m.blocks().len(), 4);
        let mut t = Model::new(Mode::Translate);
        t.apply(&AnswerEvent::Delta("x".into()));
        t.apply(&AnswerEvent::Done);
        assert!(!t.has_replace());
        t.apply(&AnswerEvent::Error(ErrorKind::Network));
        assert_eq!(t.blocks().last().unwrap().kind, Kind::Error);
    }
}
