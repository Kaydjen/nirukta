//! Platform and engine contracts. Definitions only: Windows implementations
//! live in `nirukta-platform-win`, the Gemini engine in `nirukta-engine-gemini`;
//! a Linux port implements the same traits.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use crate::domain::{AnswerEvent, Mode, Request};
use crate::hotkey::Hotkey;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PlatformError(pub String);

pub type PlatformResult<T> = Result<T, PlatformError>;

/// Rectangle in physical screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// Cheap cloneable cancellation flag shared between a caller and a running task.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Global hotkeys. Where the OS has no direct grab (Wayland), the implementation
/// may bind through a portal or report `Err`; the CLI commands always work.
pub trait Hotkeys {
    /// Binds `hotkey` to `mode`. Fails when the combination is taken by another app.
    fn register(&mut self, mode: Mode, hotkey: &Hotkey) -> PlatformResult<()>;
    fn unregister(&mut self, mode: Mode);
    /// Sets the callback invoked (on the implementation's thread) when a bound hotkey fires.
    fn set_handler(&mut self, handler: Box<dyn Fn(Mode) + Send>);
}

/// Reads the currently selected text of the foreground app.
pub trait SelectionReader {
    /// `Ok(None)` when nothing is selected.
    fn read_selection(&mut self) -> PlatformResult<Option<String>>;
}

/// Synthesizes key presses (copy, paste) in the foreground app.
pub trait KeySender {
    fn send_copy(&mut self) -> PlatformResult<()>;
    fn send_paste(&mut self) -> PlatformResult<()>;
}

/// Saves the clipboard on creation and restores it on drop; writes made while
/// the guard lives must be excluded from clipboard history.
pub trait ClipboardGuard {
    fn set_text(&mut self, text: &str) -> PlatformResult<()>;
    fn get_text(&mut self) -> PlatformResult<Option<String>>;
}

/// A frozen picture of the screen taken before the selection overlay appears.
pub trait ScreenSnapshot {
    fn size(&self) -> (u32, u32);
    /// Crops `rect` and encodes it as PNG.
    fn crop_png(&self, rect: Rect) -> PlatformResult<Vec<u8>>;
}

/// Lets the user drag a region over a snapshot.
pub trait RegionCapturer {
    type Snapshot: ScreenSnapshot;
    fn snapshot(&mut self) -> PlatformResult<Self::Snapshot>;
    /// Shows the overlay; `Ok(None)` when the user cancels (Esc).
    fn pick_region(&mut self, snapshot: &Self::Snapshot) -> PlatformResult<Option<Rect>>;
}

/// The no-focus, always-on-top popup showing the streamed answer.
pub trait PopupHost {
    fn show(&mut self, mode: Mode) -> PlatformResult<()>;
    fn apply(&mut self, event: &AnswerEvent);
    fn hide(&mut self);
    /// Current popup rectangle, if visible.
    fn rect(&self) -> Option<Rect>;
    /// The text the next answer is about; a proofread popup marks its changes against it.
    fn set_source(&mut self, _text: &str) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Command(Mode),
    OpenConfig,
    Settings,
    Reload,
    Quit,
}

/// Tray icon with a menu; user choices arrive through the handler.
pub trait Tray {
    fn set_handler(&mut self, handler: Box<dyn Fn(TrayAction) + Send>);
}

/// Streaming translation backend.
pub trait TranslationEngine {
    /// Streams the answer into `sink` and returns when the stream ended, the
    /// request failed (an `Error` event was sent) or `cancel` was triggered.
    /// Every non-cancelled run ends with exactly one `Done` or `Error` event.
    #[allow(async_fn_in_trait)]
    async fn stream(&self, request: Request, sink: Sender<AnswerEvent>, cancel: CancelToken);
}
