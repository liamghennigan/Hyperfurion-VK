//! In-process speech. The Whisper model is compiled into the binary.
//! Each pass re-hears the whole take, so the molten engine holds commits
//! until the recording stops.

use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::session::Speech;
use super::text::normalize_transcript;

const MODEL: &[u8] = include_bytes!(env!("HFVK_WHISPER_MODEL"));
const MAX_SAMPLES: usize = 16_000 * 30;

extern "C" {
    fn hf_whisper_load(data: *const u8, len: usize) -> *mut c_void;
    fn hf_whisper_free(ctx: *mut c_void);
    fn hf_whisper_transcribe(ctx: *mut c_void, samples: *const f32, n: i32, out: *mut u8, out_len: i32) -> i32;
}

enum Msg {
    Audio(Vec<f32>),
    Reset,
    Finish(Sender<Result<String, String>>),
    Stop,
}

pub struct WhisperSpeech {
    tx: Sender<Msg>,
    latest: Arc<Mutex<Option<String>>>,
    seen: Option<String>,
    thread: Option<JoinHandle<()>>,
}

impl WhisperSpeech {
    pub fn start() -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let latest = Arc::new(Mutex::new(None));
        let shared = Arc::clone(&latest);
        let thread = thread::Builder::new()
            .name("dictation-speech".to_string())
            .spawn(move || worker(rx, shared))
            .map_err(|err| err.to_string())?;
        Ok(Self { tx, latest, seen: None, thread: Some(thread) })
    }
}

impl Drop for WhisperSpeech {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Speech for WhisperSpeech {
    fn revises_whole_utterance(&self) -> bool {
        true
    }

    fn reset(&mut self) {
        self.seen = None;
        let _ = self.tx.send(Msg::Reset);
        if let Ok(mut slot) = self.latest.lock() {
            *slot = None;
        }
    }

    fn push(&mut self, samples: &[f32]) {
        if !samples.is_empty() {
            let _ = self.tx.send(Msg::Audio(samples.to_vec()));
        }
    }

    fn partial(&mut self) -> Option<String> {
        let latest = self.latest.lock().ok()?.clone()?;
        if self.seen.as_ref() == Some(&latest) {
            None
        } else {
            self.seen = Some(latest.clone());
            Some(latest)
        }
    }

    fn finish(&mut self) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Msg::Finish(tx)).map_err(|_| "speech stopped".to_string())?;
        rx.recv_timeout(Duration::from_secs(120)).map_err(|_| "speech timed out".to_string())?
    }
}

fn worker(rx: Receiver<Msg>, latest: Arc<Mutex<Option<String>>>) {
    let ctx = unsafe { hf_whisper_load(MODEL.as_ptr(), MODEL.len()) };
    if ctx.is_null() {
        while let Ok(msg) = rx.recv() {
            match msg {
                Msg::Finish(reply) => {
                    let _ = reply.send(Err("speech model failed to load".to_string()));
                }
                Msg::Stop => break,
                Msg::Audio(_) | Msg::Reset => {}
            }
        }
        return;
    }
    let mut audio = Vec::<f32>::new();
    let mut heard_len = 0usize;
    loop {
        let msg = match rx.recv_timeout(Duration::from_millis(400)) {
            Ok(msg) => Some(msg),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut finishing: Option<Sender<Result<String, String>>> = None;
        if let Some(msg) = msg {
            match msg {
                Msg::Audio(chunk) => audio.extend(chunk),
                Msg::Reset => {
                    audio.clear();
                    heard_len = 0;
                    if let Ok(mut slot) = latest.lock() {
                        *slot = None;
                    }
                }
                Msg::Finish(reply) => finishing = Some(reply),
                Msg::Stop => break,
            }
        }
        while let Ok(extra) = rx.try_recv() {
            match extra {
                Msg::Audio(chunk) => audio.extend(chunk),
                Msg::Reset => {
                    audio.clear();
                    heard_len = 0;
                }
                Msg::Finish(reply) => finishing = Some(reply),
                Msg::Stop => {
                    unsafe { hf_whisper_free(ctx) };
                    return;
                }
            }
        }
        if audio.len() > MAX_SAMPLES {
            let drop_n = audio.len() - MAX_SAMPLES;
            audio.drain(..drop_n);
            heard_len = heard_len.saturating_sub(drop_n);
        }
        let should = finishing.is_some() || (audio.len() >= 6_400 && audio.len() > heard_len);
        if should && !audio.is_empty() {
            match transcribe(ctx, &audio) {
                Ok(text) => {
                    heard_len = audio.len();
                    if let Ok(mut slot) = latest.lock() {
                        *slot = Some(text.clone());
                    }
                    if let Some(reply) = finishing.take() {
                        let _ = reply.send(Ok(text));
                    }
                }
                Err(err) => {
                    if let Some(reply) = finishing.take() {
                        let _ = reply.send(Err(err));
                    }
                }
            }
        } else             if let Some(reply) = finishing.take() {
                let text = match latest.lock() {
                    Ok(slot) => match slot.clone() {
                        Some(text) => text,
                        None => String::new(),
                    },
                    Err(_) => String::new(),
                };
                let _ = reply.send(Ok(text));
            }
    }
    unsafe { hf_whisper_free(ctx) };
}

fn transcribe(ctx: *mut c_void, samples: &[f32]) -> Result<String, String> {
    let mut out = vec![0u8; 16_384];
    let n = i32::try_from(samples.len()).unwrap_or(i32::MAX);
    let wrote = unsafe { hf_whisper_transcribe(ctx, samples.as_ptr(), n, out.as_mut_ptr(), out.len() as i32) };
    if wrote < 0 {
        return Err("transcription failed".to_string());
    }
    let end = wrote as usize;
    let bytes = &out[..end.min(out.len())];
    let text = String::from_utf8_lossy(bytes);
    Ok(normalize_transcript(text.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_half_second_returns_a_transcript() {
        let mut speech = WhisperSpeech::start().expect("speech thread");
        speech.push(&vec![0.0f32; 8_000]);
        let text = speech.finish().expect("transcribe");
        let again = normalize_transcript(&text);
        assert_eq!(again, text);
        assert!(!text.contains('\n'));
    }
}
