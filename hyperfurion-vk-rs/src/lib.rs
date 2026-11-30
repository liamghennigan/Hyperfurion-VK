//! Molten live dictation.
//!
//! The platform code is private. What an assistant could share later is the
//! session: a hotkey, a microphone, a speech engine, and keystrokes into the
//! focused app. This crate does not include an assistant.

#[allow(dead_code)]
mod buildkit;
pub mod dictation;
mod platform;

pub use dictation::hotkey::{parse_binding, Binding, Gesture, GestureMachine, HotkeyMode, ParseError};
pub use dictation::inject::Converger;
pub use dictation::molten::{FlowConfig, FlowEngine};
pub use dictation::text::normalize_transcript;

pub fn run() -> Result<(), String> {
    platform::run()
}
