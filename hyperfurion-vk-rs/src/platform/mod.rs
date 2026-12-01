//! Operating-system edges. The session API above this module is the same
//! on macOS, Linux, and Windows.

use std::io::{self, Write};
use std::sync::mpsc::Sender;
use std::thread;
#[cfg(not(target_os = "macos"))]
use std::time::Duration;
use std::time::Instant;

use crate::dictation::hotkey::Gesture;
use crate::dictation::inject::Keys;
use crate::dictation::session::{DictationSession, Microphone, Phase, Status};
#[cfg(not(target_os = "macos"))]
use crate::dictation::speech::WhisperSpeech;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

struct LineStatus {
    last: String,
}

impl Status for LineStatus {
    fn show(&mut self, phase: Phase, detail: &str) {
        let label = match phase {
            Phase::Idle => "idle",
            Phase::Starting => "starting",
            Phase::Listening => "listening",
            Phase::Processing => "processing",
            Phase::Result => "result",
            Phase::Error => "error",
        };
        let line = if detail.is_empty() {
            format!("hyperfurion-dictation: {label}")
        } else {
            format!("hyperfurion-dictation: {label}: {detail}")
        };
        if line == self.last {
            return;
        }
        self.last = line.clone();
        let mut err = io::stderr().lock();
        let _ = writeln!(err, "{line}");
    }
}

pub(crate) fn run() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        linux::run()
    }
    #[cfg(target_os = "macos")]
    {
        macos::run()
    }
    #[cfg(target_os = "windows")]
    {
        windows::run()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err("this build is not for macOS, Linux, or Windows".to_string())
    }
}

fn drive<M, K, F>(mic: M, keys: K, spawn_hotkey: F) -> Result<(), String>
where
    M: Microphone + Send + 'static,
    K: Keys + Send + 'static,
    F: FnOnce(Sender<Gesture>, Instant) + Send + 'static,
{
    #[cfg(target_os = "macos")]
    let speech = crate::dictation::xai::XaiSpeech::start()?;
    #[cfg(not(target_os = "macos"))]
    let speech = WhisperSpeech::start()?;
    eprintln!("hyperfurion-dictation: ready");
    let mut session = DictationSession::new(mic, keys, speech, LineStatus { last: String::new() });
    let (tx, rx) = std::sync::mpsc::channel();
    let start = Instant::now();
    thread::Builder::new()
        .name("dictation-hotkey".to_string())
        .spawn(move || spawn_hotkey(tx, start))
        .map_err(|err| err.to_string())?;
    loop {
        let now = elapsed_ms(start);
        while let Ok(gesture) = rx.try_recv() {
            if let Err(err) = session.on_gesture(gesture, now) {
                eprintln!("hyperfurion-dictation: {}", err.message);
            }
        }
        if let Err(err) = session.turn(now) {
            eprintln!("hyperfurion-dictation: {}", err.message);
        }
        #[cfg(target_os = "macos")]
        macos::pump();
        #[cfg(not(target_os = "macos"))]
        thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

fn c_message(buf: &[u8]) -> String {
    let end = buf.iter().position(|byte| *byte == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}
