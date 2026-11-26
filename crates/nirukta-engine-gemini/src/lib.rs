//! Gemini streaming engine: REST client with SSE parsing, key rotation over a
//! model chain, persisted daily usage, prompt files and the tagged-markdown
//! section parser.

mod engine;
pub mod prompts;
pub mod sections;
pub mod usage;
mod wire;

pub use engine::{EngineError, GeminiEngine, key_id};
pub use prompts::{PromptKind, Prompts};
pub use sections::SectionParser;
pub use usage::{ModelUsage, Usage, default_usage_path, quota_day};
