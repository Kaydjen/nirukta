//! Platform-neutral core of nirukta: configuration, hotkey parsing, domain
//! types, platform traits and the application state machine.

pub mod config;
pub mod domain;
pub mod hotkey;
pub mod platform;
pub mod state;
pub mod store;

pub use config::{Config, ConfigError};
pub use domain::{AnswerEvent, ErrorKind, Input, Mode, Request, Section, TextKind, Turn, classify};
pub use hotkey::{Hotkey, HotkeyError, Key, Modifiers};
pub use state::{Event, Phase};
pub use store::{ConfigEvent, ConfigStore, ConfigWatcher, watch};
