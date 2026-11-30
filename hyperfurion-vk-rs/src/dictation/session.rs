//! One dictation session. The platform supplies the microphone, the
//! keystrokes, and the speech engine. The session does the same thing on
//! every operating system.

use super::hotkey::Gesture;
use super::inject::{Converger, Keys};
use super::molten::{FlowConfig, FlowEngine};
use super::text::normalize_transcript;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Starting,
    Listening,
    Processing,
    Result,
    Error,
}

pub trait Microphone {
    fn start(&mut self) -> Result<(), String>;
    fn stop(&mut self);
    fn drain(&mut self) -> Vec<f32>;
}

pub trait Speech {
    fn revises_whole_utterance(&self) -> bool;
    fn reset(&mut self);
    fn push(&mut self, samples: &[f32]);
    fn partial(&mut self) -> Option<String>;
    fn finish(&mut self) -> Result<String, String>;
}

pub trait Status {
    fn show(&mut self, phase: Phase, detail: &str);
}

#[derive(Debug)]
pub struct SessionError {
    pub message: String,
}

pub struct DictationSession<M, K, P, S> {
    mic: M,
    keys: K,
    speech: P,
    status: S,
    engine: FlowEngine,
    converger: Converger,
    recording: bool,
    last_partial: String,
    phase: Phase,
    detail: String,
}

impl<M: Microphone, K: Keys, P: Speech, S: Status> DictationSession<M, K, P, S> {
    pub fn new(mic: M, keys: K, speech: P, status: S) -> Self {
        let hold = speech.revises_whole_utterance();
        Self {
            mic,
            keys,
            speech,
            status,
            engine: FlowEngine::new(config_for(hold)),
            converger: Converger::new(32),
            recording: false,
            last_partial: String::new(),
            phase: Phase::Idle,
            detail: String::new(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn recording(&self) -> bool {
        self.recording
    }

    pub fn screen(&self) -> &str {
        self.converger.screen()
    }

    pub fn on_gesture(&mut self, gesture: Gesture, now_ms: u64) -> Result<String, SessionError> {
        match gesture {
            Gesture::Toggle => {
                if self.recording {
                    self.end(now_ms)
                } else {
                    self.begin()?;
                    Ok(String::new())
                }
            }
            Gesture::HoldStart => {
                if !self.recording {
                    self.begin()?;
                }
                Ok(String::new())
            }
            Gesture::HoldStop | Gesture::HoldCancel => {
                if self.recording {
                    self.end(now_ms)
                } else {
                    Ok(String::new())
                }
            }
        }
    }

    pub fn turn(&mut self, now_ms: u64) -> Result<(), SessionError> {
        if !self.recording {
            return Ok(());
        }
        let samples = self.mic.drain();
        if !samples.is_empty() {
            self.speech.push(&samples);
        }
        if let Some(partial) = self.speech.partial() {
            let text = normalize_transcript(&partial);
            if text != self.last_partial {
                self.last_partial = text.clone();
                self.engine.on_transcript(&text, false, now_ms);
            }
        }
        self.engine.on_tick(now_ms);
        self.push_screen()?;
        let desired = self.engine.desired();
        if desired != self.detail {
            self.set_phase(Phase::Listening, &desired);
        }
        Ok(())
    }

    fn begin(&mut self) -> Result<(), SessionError> {
        if self.recording {
            return Ok(());
        }
        self.set_phase(Phase::Starting, "");
        if let Err(message) = self.mic.start() {
            // The microphone never opened, so the take did not start.
            // Phase is the only change, and it records the failure.
            self.set_phase(Phase::Error, &message);
            return Err(SessionError { message });
        }
        self.speech.reset();
        let hold = self.speech.revises_whole_utterance();
        self.engine = FlowEngine::new(config_for(hold));
        self.converger.reset();
        self.last_partial.clear();
        self.recording = true;
        self.set_phase(Phase::Listening, "");
        Ok(())
    }

    fn end(&mut self, now_ms: u64) -> Result<String, SessionError> {
        if !self.recording {
            return Ok(self.engine.desired());
        }
        self.set_phase(Phase::Processing, "");
        self.mic.stop();
        let final_text = match self.speech.finish() {
            Ok(text) => normalize_transcript(&text),
            Err(message) => {
                self.converger.abandon();
                self.recording = false;
                self.set_phase(Phase::Error, &message);
                return Err(SessionError { message });
            }
        };
        let rendered = self.engine.finalize(&final_text, now_ms);
        self.converger.set_target(&rendered);
        if let Err(err) = self.push_screen() {
            self.recording = false;
            self.set_phase(Phase::Error, &err.message);
            return Err(err);
        }
        self.recording = false;
        self.set_phase(Phase::Result, &rendered);
        Ok(rendered)
    }

    fn push_screen(&mut self) -> Result<(), SessionError> {
        self.converger.set_target(&self.engine.desired());
        match self.converger.converge(&mut self.keys, 64) {
            Ok(()) => Ok(()),
            Err(message) => {
                self.converger.abandon();
                Err(SessionError { message })
            }
        }
    }

    fn set_phase(&mut self, phase: Phase, detail: &str) {
        self.phase = phase;
        self.detail = detail.to_string();
        self.status.show(phase, detail);
    }
}

fn config_for(hold_commits: bool) -> FlowConfig {
    FlowConfig {
        hold_commits,
        ..FlowConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictation::text::pop_chars;

    struct FakeMic {
        fail: bool,
        started: bool,
        chunks: Vec<Vec<f32>>,
    }

    impl Microphone for FakeMic {
        fn start(&mut self) -> Result<(), String> {
            if self.fail {
                return Err("no microphone".to_string());
            }
            self.started = true;
            Ok(())
        }
        fn stop(&mut self) {
            self.started = false;
        }
        fn drain(&mut self) -> Vec<f32> {
            self.chunks.pop().unwrap_or_default()
        }
    }

    struct FakeKeys {
        screen: String,
    }

    impl Keys for FakeKeys {
        fn type_text(&mut self, text: &str) -> Result<(), String> {
            self.screen.push_str(text);
            Ok(())
        }
        fn delete_chars(&mut self, count: usize) -> Result<(), String> {
            self.screen = pop_chars(&self.screen, count);
            Ok(())
        }
    }

    struct ScriptSpeech {
        lines: Vec<String>,
        index: usize,
        whole: bool,
        pushed: usize,
    }

    impl Speech for ScriptSpeech {
        fn revises_whole_utterance(&self) -> bool {
            self.whole
        }
        fn reset(&mut self) {
            self.index = 0;
            self.pushed = 0;
        }
        fn push(&mut self, samples: &[f32]) {
            self.pushed += samples.len();
        }
        fn partial(&mut self) -> Option<String> {
            if self.index < self.lines.len() {
                let line = self.lines[self.index].clone();
                self.index += 1;
                Some(line)
            } else {
                None
            }
        }
        fn finish(&mut self) -> Result<String, String> {
            Ok(self.lines.last().cloned().unwrap_or_default())
        }
    }

    #[derive(Default)]
    struct Log {
        lines: Vec<(Phase, String)>,
    }

    impl Status for Log {
        fn show(&mut self, phase: Phase, detail: &str) {
            self.lines.push((phase, detail.to_string()));
        }
    }

    fn session(lines: &[&str], whole: bool, mic_fail: bool) -> DictationSession<FakeMic, FakeKeys, ScriptSpeech, Log> {
        DictationSession::new(
            FakeMic { fail: mic_fail, started: false, chunks: vec![vec![0.0; 160]] },
            FakeKeys { screen: String::new() },
            ScriptSpeech {
                lines: lines.iter().map(|line| (*line).to_string()).collect(),
                index: 0,
                whole,
                pushed: 0,
            },
            Log::default(),
        )
    }

    #[test]
    fn words_stream_and_reconcile_when_the_take_stops() {
        let mut session = session(&["hello", "hello world", "hello world how are you"], false, false);
        session.on_gesture(Gesture::Toggle, 0).expect("start");
        assert!(session.recording());
        for now in [100u64, 200, 300] {
            session.turn(now).expect("turn");
        }
        assert!(!session.screen().is_empty(), "molten text should land while recording");
        let final_text = session.on_gesture(Gesture::Toggle, 1_000).expect("stop");
        assert_eq!(final_text, "Hello world how are you");
        assert_eq!(session.screen(), final_text);
        assert_eq!(session.phase(), Phase::Result);
    }

    #[test]
    fn a_molten_revision_repairs_what_was_typed() {
        let mut session = session(&["eye scream", "eye scream cone", "ice cream cone"], false, false);
        session.on_gesture(Gesture::HoldStart, 0).expect("hold");
        session.turn(10).expect("t1");
        assert_eq!(session.screen(), "Eye scream");
        session.turn(20).expect("t2");
        session.turn(30).expect("t3");
        assert_eq!(session.screen(), "Ice cream cone");
        let final_text = session.on_gesture(Gesture::HoldStop, 40).expect("stop");
        assert_eq!(final_text, "Ice cream cone");
        assert_eq!(session.screen(), final_text);
    }

    #[test]
    fn a_whole_clip_model_replaces_an_early_mishear() {
        let misheard = "misheard purple lanterns drift over the quiet harbor tonight";
        let corrected = "corrected purple lanterns drift over the quiet harbor tonight";
        let mut session = session(&[misheard, corrected], true, false);
        session.on_gesture(Gesture::Toggle, 0).expect("start");
        session.turn(10).expect("wrong");
        session.turn(20).expect("fixed");
        assert!(session.screen().starts_with("Corrected"), "{}", session.screen());
        assert!(!session.screen().contains("Misheard"));
        let final_text = session.on_gesture(Gesture::Toggle, 30).expect("stop");
        assert!(final_text.starts_with("Corrected"), "{final_text}");
        assert!(!final_text.contains("Misheard"));
        assert_eq!(session.screen(), final_text);
    }

    #[test]
    fn a_missing_microphone_does_not_start_a_take() {
        let mut session = session(&["hello"], false, true);
        let err = session.on_gesture(Gesture::Toggle, 0).expect_err("mic");
        assert!(err.message.contains("microphone"));
        assert!(!session.recording());
        assert_eq!(session.phase(), Phase::Error);
        assert_eq!(session.screen(), "");
    }

    #[test]
    fn status_walks_starting_listening_and_result() {
        let mut session = session(&["hello"], false, false);
        session.on_gesture(Gesture::Toggle, 0).expect("start");
        session.turn(10).expect("turn");
        let final_text = session.on_gesture(Gesture::Toggle, 20).expect("stop");
        assert_eq!(final_text, "Hello");
        let phases: Vec<Phase> = session.status.lines.iter().map(|(phase, _)| *phase).collect();
        assert!(phases.contains(&Phase::Starting));
        assert!(phases.contains(&Phase::Listening));
        assert!(phases.contains(&Phase::Processing));
        assert_eq!(phases.last().copied(), Some(Phase::Result));
    }
}
