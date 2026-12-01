//! xAI streaming speech, the same socket the Python app uses.
//!
//! The API key is read from the voice-keyboard config when a take starts.
//! It is never written into this source file.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::session::Speech;

pub const STT_URL: &str = "wss://api.x.ai/v1/stt";
pub const DEFAULT_MODEL: &str = "grok-voice-transcribe-2.0";
const SAMPLE_RATE: i32 = 16_000;

#[derive(Clone, PartialEq, Eq)]
pub struct SpeechSettings {
    pub provider: String,
    pub model: String,
    pub language: String,
    key: String,
}

impl std::fmt::Debug for SpeechSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeechSettings")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("language", &self.language)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl SpeechSettings {
    pub fn authorization(&self) -> String {
        format!("Bearer {}", self.key)
    }

    pub fn websocket_url(&self) -> String {
        format!(
            "{STT_URL}?sample_rate={SAMPLE_RATE}&encoding=pcm&interim_results=true&language={}&model={}",
            query_encode(&self.language),
            query_encode(&self.model),
        )
    }
}

pub fn config_path(home: &Path, xdg_config_home: Option<&str>) -> PathBuf {
    match xdg_config_home {
        Some(dir) if !dir.is_empty() => Path::new(dir).join("voice-keyboard").join("config.toml"),
        _ => home.join(".config").join("voice-keyboard").join("config.toml"),
    }
}

pub fn parse_settings(text: &str) -> Result<SpeechSettings, String> {
    let mut provider = String::new();
    let mut model = String::new();
    let mut language = String::new();
    let mut key = String::new();
    let mut legacy_key = String::new();
    let mut table = String::new();
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = table_name(line) {
            table = name;
            continue;
        }
        let Some((name, value)) = split_assign(line) else {
            continue;
        };
        match (table.as_str(), name) {
            ("stt", "provider") => provider = value,
            ("stt", "model") => model = value,
            ("stt", "language") => language = value,
            ("providers.xai", "api_key") => key = value,
            ("xai", "api_key") => legacy_key = value,
            _ => {}
        }
    }
    if provider.is_empty() {
        provider = "xai".to_string();
    }
    if provider != "xai" {
        return Err(format!(
            "this binary speaks through xAI; config stt.provider is {provider}"
        ));
    }
    if key.is_empty() {
        key = legacy_key;
    }
    if key.is_empty() {
        return Err("xAI API key is missing from the voice-keyboard config".to_string());
    }
    if model.is_empty() {
        model = DEFAULT_MODEL.to_string();
    }
    if language.is_empty() {
        language = "en".to_string();
    }
    Ok(SpeechSettings { provider, model, language, key })
}

pub fn load_settings() -> Result<SpeechSettings, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set".to_string())?;
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let path = config_path(Path::new(&home), xdg.as_deref());
    let text = std::fs::read_to_string(&path).map_err(|_| {
        format!("could not read the voice-keyboard config at {}", path.display())
    })?;
    parse_settings(&text)
}

pub fn f32_to_pcm16(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len().saturating_mul(2));
    for sample in samples {
        let finite = if sample.is_finite() { *sample } else { 0.0 };
        let clamped = finite.clamp(-1.0, 1.0);
        let scaled = if clamped >= 1.0 {
            i16::MAX
        } else if clamped <= -1.0 {
            i16::MIN
        } else {
            (clamped * 32767.0).round() as i16
        };
        out.extend_from_slice(&scaled.to_le_bytes());
    }
    out
}

pub fn public_error(message: &str, key: &str) -> String {
    if key.is_empty() {
        return message.to_string();
    }
    message.replace(key, "[redacted]")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Event {
    kind: String,
    text: String,
    is_final: bool,
    speech_final: bool,
    has_speech_final: bool,
    message: String,
}

pub struct TranscriptFeed {
    chunked: bool,
    final_text: String,
    interim: String,
    utterance_start: usize,
    done: bool,
    opened: bool,
    error: Option<String>,
}

impl TranscriptFeed {
    pub fn new() -> Self {
        Self {
            chunked: false,
            final_text: String::new(),
            interim: String::new(),
            utterance_start: 0,
            done: false,
            opened: false,
            error: None,
        }
    }

    pub fn push_json(&mut self, raw: &str) {
        let Some(event) = parse_event(raw) else {
            return;
        };
        if event.has_speech_final {
            self.chunked = true;
        }
        match event.kind.as_str() {
            "transcript.created" => self.opened = true,
            "transcript.partial" if self.chunked => self.on_chunk(&event),
            "transcript.partial" => {
                self.interim = event.text;
                if event.is_final {
                    self.final_text = merge_transcript(&self.final_text, &self.interim);
                    self.interim.clear();
                }
            }
            "transcript.done" => {
                if self.chunked {
                    self.final_text = reconcile_utterance(&self.final_text, &event.text);
                } else {
                    self.final_text = merge_transcript(&self.final_text, &event.text);
                }
                self.interim.clear();
                self.done = true;
            }
            "error" => {
                let message = if event.message.is_empty() {
                    "speech-to-text provider failed".to_string()
                } else {
                    event.message
                };
                self.error = Some(message);
                self.done = true;
            }
            _ => {}
        }
    }

    pub fn assembled(&self) -> String {
        if self.chunked {
            join_transcript(&self.final_text, &self.interim)
        } else {
            dedupe_repeated(&merge_transcript(&self.final_text, &self.interim))
        }
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    pub fn is_open(&self) -> bool {
        self.opened
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn on_chunk(&mut self, event: &Event) {
        if !event.is_final {
            self.interim = event.text.clone();
            return;
        }
        if event.speech_final {
            let before = take_chars(&self.final_text, self.utterance_start);
            let spoken = skip_chars(&self.final_text, self.utterance_start).trim();
            self.final_text = join_transcript(before, &reconcile_utterance(spoken, &event.text));
            self.utterance_start = self.final_text.chars().count();
        } else {
            self.final_text = join_transcript(&self.final_text, event.text.trim());
        }
        self.interim.clear();
    }
}

impl Default for TranscriptFeed {
    fn default() -> Self {
        Self::new()
    }
}

enum Cmd {
    Reset,
    Audio(Vec<u8>),
    Finish(Sender<Result<String, String>>),
    Stop,
}

pub struct XaiSpeech {
    tx: Sender<Cmd>,
    shared: Arc<Mutex<Shared>>,
    seen: Option<String>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    text: String,
    error: Option<String>,
}

impl XaiSpeech {
    pub fn start() -> Result<Self, String> {
        let settings = load_settings()?;
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared { text: String::new(), error: None }));
        let worker_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("dictation-xai".to_string())
            .spawn(move || worker(rx, worker_shared, settings))
            .map_err(|err| err.to_string())?;
        Ok(Self { tx, shared, seen: None, thread: Some(thread) })
    }
}

impl Drop for XaiSpeech {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Speech for XaiSpeech {
    fn revises_whole_utterance(&self) -> bool {
        false
    }

    fn reset(&mut self) {
        self.seen = None;
        if let Ok(mut shared) = self.shared.lock() {
            shared.text.clear();
            shared.error = None;
        }
        let _ = self.tx.send(Cmd::Reset);
    }

    fn push(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let _ = self.tx.send(Cmd::Audio(f32_to_pcm16(samples)));
    }

    fn partial(&mut self) -> Option<String> {
        let text = self.shared.lock().ok()?.text.clone();
        if text.is_empty() || self.seen.as_ref() == Some(&text) {
            None
        } else {
            self.seen = Some(text.clone());
            Some(text)
        }
    }

    fn finish(&mut self) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Cmd::Finish(tx)).map_err(|_| "speech stopped".to_string())?;
        rx.recv_timeout(Duration::from_secs(30)).map_err(|_| "speech timed out".to_string())?
    }
}

#[cfg(target_os = "macos")]
fn worker(rx: Receiver<Cmd>, shared: Arc<Mutex<Shared>>, settings: SpeechSettings) {
    let mut socket: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut feed = TranscriptFeed::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut audio_bytes: usize = 0;
    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(cmd) => Some(cmd),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if let Some(cmd) = cmd {
            match cmd {
                Cmd::Stop => {
                    close_socket(&mut socket);
                    break;
                }
                Cmd::Reset => {
                    close_socket(&mut socket);
                    feed = TranscriptFeed::new();
                    pending.clear();
                    audio_bytes = 0;
                    clear_shared(&shared);
                    match connect(&settings) {
                        Ok(opened) => socket = opened,
                        Err(message) => remember_error(&shared, &message),
                    }
                }
                Cmd::Audio(bytes) => {
                    if socket.is_null() {
                        pending.extend(bytes);
                    } else if send_bytes(socket, &bytes, false).is_err() {
                        remember_error(&shared, "could not send audio to xAI speech");
                    } else {
                        audio_bytes += bytes.len();
                    }
                }
                Cmd::Finish(reply) => {
                    let result = finish_take(&mut socket, &mut feed, &pending, audio_bytes, &settings, &shared);
                    pending.clear();
                    let _ = reply.send(result);
                }
            }
        }
        if !socket.is_null() {
            poll_events(socket, &mut feed, &shared, &settings);
        }
    }
    close_socket(&mut socket);
}

#[cfg(not(target_os = "macos"))]
fn worker(rx: Receiver<Cmd>, shared: Arc<Mutex<Shared>>, settings: SpeechSettings) {
    let _ = settings;
    let message = "xAI speech is available in the macOS build".to_string();
    remember_error(&shared, &message);
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Finish(reply) => {
                let _ = reply.send(Err(message.clone()));
            }
            Cmd::Stop => break,
            Cmd::Reset | Cmd::Audio(_) => {}
        }
    }
}

#[cfg(target_os = "macos")]
fn finish_take(
    socket: &mut *mut std::ffi::c_void,
    feed: &mut TranscriptFeed,
    pending: &[u8],
    mut audio_bytes: usize,
    settings: &SpeechSettings,
    shared: &SharedHandle,
) -> Result<String, String> {
    if socket.is_null() {
        return Err(shared_error(shared).unwrap_or_else(|| "speech is not connected".to_string()));
    }
    if !pending.is_empty() {
        if send_bytes(*socket, pending, false).is_err() {
            let message = "could not send audio to xAI speech".to_string();
            remember_error(shared, &message);
            return Err(message);
        }
        audio_bytes += pending.len();
    }
    let done = b"{\"type\":\"audio.done\"}";
    if send_bytes(*socket, done, true).is_err() {
        let message = "could not finish the xAI speech take".to_string();
        remember_error(shared, &message);
        return Err(message);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if feed.is_done() {
            break;
        }
        if !poll_events(*socket, feed, shared, settings) {
            thread::sleep(Duration::from_millis(20));
        }
    }
    close_socket(socket);
    if let Some(message) = feed.error() {
        let message = public_error(message, &settings.key);
        return Err(message);
    }
    if !feed.is_done() {
        return Err("speech returned no transcript".to_string());
    }
    let text = feed.assembled();
    if text.trim().is_empty() {
        if audio_bytes == 0 {
            return Err("no audio captured".to_string());
        }
        return Err("speech returned no transcript".to_string());
    }
    Ok(text)
}

#[cfg(target_os = "macos")]
type SharedHandle = Arc<Mutex<Shared>>;

#[cfg(target_os = "macos")]
fn poll_events(socket: *mut std::ffi::c_void, feed: &mut TranscriptFeed, shared: &SharedHandle, settings: &SpeechSettings) -> bool {
    let mut buf = vec![0u8; 64 * 1024];
    let mut text = 0i32;
    let n = unsafe { hf_ws_recv(socket, buf.as_mut_ptr(), buf.len() as i32, &mut text, 40) };
    if n == 0 {
        return false;
    }
    if n < 0 {
        let message = unsafe { std::ffi::CStr::from_ptr(hf_ws_last_error(socket)) }
            .to_string_lossy()
            .to_string();
        let message = public_error(&message, &settings.key);
        remember_error(shared, &message);
        feed.error = Some(message);
        feed.done = true;
        return true;
    }
    let raw = String::from_utf8_lossy(&buf[..n as usize]).to_string();
    let raw = raw.trim_start().to_string();
    if text == 0 && !raw.starts_with('{') {
        return true;
    }
    feed.push_json(&raw);
    if let Some(message) = feed.error().map(|message| public_error(message, &settings.key)) {
        remember_error(shared, &message);
        return true;
    }
    let text = feed.assembled();
    if let Ok(mut slot) = shared.lock() {
        slot.text = text;
    }
    true
}

#[cfg(target_os = "macos")]
fn connect(settings: &SpeechSettings) -> Result<*mut std::ffi::c_void, String> {
    let url = std::ffi::CString::new(settings.websocket_url()).map_err(|_| "speech address is invalid".to_string())?;
    let auth = std::ffi::CString::new(settings.authorization()).map_err(|_| "speech credentials are invalid".to_string())?;
    let mut err = [0u8; 256];
    let mut socket = unsafe { hf_ws_connect(url.as_ptr(), auth.as_ptr(), err.as_mut_ptr(), err.len()) };
    if socket.is_null() {
        let end = err.iter().position(|byte| *byte == 0).unwrap_or(err.len());
        let message = String::from_utf8_lossy(&err[..end]).trim().to_string();
        let message = if message.is_empty() {
            "could not connect to xAI speech".to_string()
        } else {
            public_error(&message, &settings.key)
        };
        return Err(message);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut feed = TranscriptFeed::new();
    let shared = Arc::new(Mutex::new(Shared { text: String::new(), error: None }));
    while std::time::Instant::now() < deadline {
        if !poll_events(socket, &mut feed, &shared, settings) {
            continue;
        }
        if let Some(message) = feed.error() {
            let message = public_error(message, &settings.key);
            close_socket(&mut socket);
            return Err(message);
        }
        if feed.is_open() {
            eprintln!("hyperfurion-dictation: speech connected");
            return Ok(socket);
        }
    }
    close_socket(&mut socket);
    Err("timed out waiting for xAI speech".to_string())
}

#[cfg(target_os = "macos")]
fn send_bytes(socket: *mut std::ffi::c_void, bytes: &[u8], text: bool) -> Result<(), ()> {
    let rc = unsafe { hf_ws_send(socket, bytes.as_ptr(), bytes.len() as i32, if text { 1 } else { 0 }) };
    if rc < 0 { Err(()) } else { Ok(()) }
}

#[cfg(target_os = "macos")]
fn close_socket(socket: &mut *mut std::ffi::c_void) {
    if !socket.is_null() {
        unsafe { hf_ws_close(*socket) };
        *socket = std::ptr::null_mut();
    }
}

#[cfg(target_os = "macos")]
extern "C" {
    fn hf_ws_connect(url: *const i8, authorization: *const i8, err: *mut u8, err_len: usize) -> *mut std::ffi::c_void;
    fn hf_ws_send(ws: *mut std::ffi::c_void, bytes: *const u8, len: i32, text: i32) -> i32;
    fn hf_ws_recv(ws: *mut std::ffi::c_void, buf: *mut u8, cap: i32, text: *mut i32, timeout_ms: i32) -> i32;
    fn hf_ws_last_error(ws: *mut std::ffi::c_void) -> *const i8;
    fn hf_ws_close(ws: *mut std::ffi::c_void);
}

fn clear_shared(shared: &Arc<Mutex<Shared>>) {
    if let Ok(mut slot) = shared.lock() {
        slot.text.clear();
        slot.error = None;
    }
}

fn remember_error(shared: &Arc<Mutex<Shared>>, message: &str) {
    if let Ok(mut slot) = shared.lock() {
        slot.error = Some(message.to_string());
    }
}

fn shared_error(shared: &Arc<Mutex<Shared>>) -> Option<String> {
    shared.lock().ok().and_then(|slot| slot.error.clone())
}

fn query_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let plain = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if plain {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn strip_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut quote = '\0';
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let ch = bytes[index] as char;
        if in_string {
            if ch == '\\' {
                index += 2;
                continue;
            }
            if ch == quote {
                in_string = false;
            }
        } else if ch == '"' || ch == '\'' {
            in_string = true;
            quote = ch;
        } else if ch == '#' {
            return &line[..index];
        }
        index += 1;
    }
    line
}

fn table_name(line: &str) -> Option<String> {
    let line = line.trim();
    if line.starts_with('[') && line.ends_with(']') && !line.starts_with("[[") {
        Some(line[1..line.len() - 1].trim().to_string())
    } else {
        None
    }
}

fn split_assign(line: &str) -> Option<(&str, String)> {
    let (name, raw) = line.split_once('=')?;
    let name = name.trim();
    if name.is_empty() || name.contains(' ') {
        return None;
    }
    Some((name, parse_toml_string(raw.trim())?))
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let mut chars = raw.chars();
    let quote = chars.next()?;
    if quote != '"' && quote != '\'' {
        let bare = raw.split_whitespace().next().unwrap_or("");
        if bare.is_empty() {
            return None;
        }
        return Some(bare.to_string());
    }
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        if ch == quote {
            return Some(out);
        }
        if quote == '"' && ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => out.push(other),
                None => return None,
            }
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_event(input: &str) -> Option<Event> {
    let mut parser = Json::new(input.trim());
    parser.object()?;
    let mut event = Event {
        kind: String::new(),
        text: String::new(),
        is_final: false,
        speech_final: false,
        has_speech_final: false,
        message: String::new(),
    };
    if parser.peek() == Some('}') {
        return Some(event);
    }
    loop {
        let key = parser.string()?;
        parser.eat(':')?;
        match key.as_str() {
            "type" => event.kind = parser.string()?,
            "text" => event.text = parser.string()?,
            "message" => event.message = parser.string()?,
            "is_final" => event.is_final = parser.bool()?,
            "speech_final" => {
                event.speech_final = parser.bool()?;
                event.has_speech_final = true;
            }
            _ => parser.skip_value()?,
        }
        if parser.peek() == Some(',') {
            parser.bump();
            continue;
        }
        break;
    }
    parser.eat('}')?;
    Some(event)
}

struct Json<'a> {
    raw: &'a [u8],
    at: usize,
}

impl<'a> Json<'a> {
    fn new(text: &'a str) -> Self {
        Self { raw: text.as_bytes(), at: 0 }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_ws();
        self.raw.get(self.at).map(|byte| *byte as char)
    }

    fn bump(&mut self) {
        self.at += 1;
    }

    fn eat(&mut self, want: char) -> Option<()> {
        if self.peek() == Some(want) {
            self.bump();
            Some(())
        } else {
            None
        }
    }

    fn object(&mut self) -> Option<()> {
        self.eat('{')
    }

    fn string(&mut self) -> Option<String> {
        self.skip_ws();
        if self.raw.get(self.at) != Some(&b'"') {
            return None;
        }
        self.at += 1;
        let mut out = Vec::new();
        while self.at < self.raw.len() {
            let ch = self.raw[self.at];
            self.at += 1;
            if ch == b'"' {
                return String::from_utf8(out).ok();
            }
            if ch == b'\\' {
                let esc = *self.raw.get(self.at)?;
                self.at += 1;
                let decoded = match esc {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'n' => '\n',
                    b't' => '\t',
                    b'r' => '\r',
                    b'u' => {
                        if self.at + 4 > self.raw.len() {
                            return None;
                        }
                        let hex = std::str::from_utf8(&self.raw[self.at..self.at + 4]).ok()?;
                        let code = u32::from_str_radix(hex, 16).ok()?;
                        self.at += 4;
                        char::from_u32(code).unwrap_or('\u{FFFD}')
                    }
                    other => other as char,
                };
                let mut buf = [0u8; 4];
                out.extend_from_slice(decoded.encode_utf8(&mut buf).as_bytes());
            } else {
                out.push(ch);
            }
        }
        None
    }

    fn bool(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.at >= self.raw.len() {
            return None;
        }
        if self.raw[self.at..].starts_with(b"true") {
            self.at += 4;
            Some(true)
        } else if self.raw[self.at..].starts_with(b"false") {
            self.at += 5;
            Some(false)
        } else {
            None
        }
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match self.raw.get(self.at).copied()? {
            b'"' => {
                self.string()?;
            }
            b'{' => {
                self.bump();
                if self.peek() != Some('}') {
                    loop {
                        self.string()?;
                        self.eat(':')?;
                        self.skip_value()?;
                        if self.peek() != Some(',') {
                            break;
                        }
                        self.bump();
                    }
                }
                self.eat('}')?;
            }
            b'[' => {
                self.bump();
                if self.peek() != Some(']') {
                    loop {
                        self.skip_value()?;
                        if self.peek() != Some(',') {
                            break;
                        }
                        self.bump();
                    }
                }
                self.eat(']')?;
            }
            _ => {
                while self.at < self.raw.len() && !matches!(self.raw[self.at], b',' | b'}' | b']') {
                    self.at += 1;
                }
            }
        }
        Some(())
    }

    fn skip_ws(&mut self) {
        while self.at < self.raw.len() && self.raw[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }
}

struct Word {
    value: String,
    start: usize,
}

fn words(text: &str) -> Vec<Word> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if is_word_char(chars[index]) {
            let start = index;
            let mut value = String::new();
            while index < chars.len() && is_word_char(chars[index]) {
                value.push(chars[index].to_ascii_lowercase());
                index += 1;
            }
            out.push(Word { value, start });
        } else {
            index += 1;
        }
    }
    out
}

fn is_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '\''
}

fn take_chars(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((byte, _)) => &text[..byte],
        None => text,
    }
}

fn skip_chars(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((byte, _)) => &text[byte..],
        None => "",
    }
}

fn join_transcript(left: &str, right: &str) -> String {
    if left.is_empty() {
        return right.to_string();
    }
    if right.is_empty() {
        return left.to_string();
    }
    let left_space = left.chars().last().is_some_and(|ch| ch.is_whitespace());
    let right_space = right.chars().next().is_some_and(|ch| ch.is_whitespace());
    if left_space || right_space {
        format!("{left}{right}")
    } else {
        format!("{left} {right}")
    }
}

fn merge_transcript(current: &str, update: &str) -> String {
    if update.is_empty() {
        return current.to_string();
    }
    if current.is_empty() || update == current || update.starts_with(current) {
        return update.to_string();
    }
    if current.ends_with(update) {
        return current.to_string();
    }
    let current_words = words(current);
    let update_words = words(update);
    if !current_words.is_empty() && !update_words.is_empty() {
        if starts_with_words(&update_words, &current_words) {
            return update.to_string();
        }
        if ends_with_words(&current_words, &update_words) {
            return current.to_string();
        }
        if current_words.len() >= 3 && contains_words(&update_words, &current_words) {
            return update.to_string();
        }
        if update_words.len() >= 3 && contains_words(&current_words, &update_words) {
            return current.to_string();
        }
        if let Some(overlap) = word_prefix_overlap(&current_words, &update_words) {
            let prefix_end = current_words[current_words.len() - overlap].start;
            return join_transcript(take_chars(current, prefix_end).trim_end(), update);
        }
    }
    let current_chars: Vec<char> = current.chars().collect();
    let update_chars: Vec<char> = update.chars().collect();
    let max = current_chars.len().min(update_chars.len());
    for overlap in (1..=max).rev() {
        if current_chars[current_chars.len() - overlap..] == update_chars[..overlap] {
            return format!("{current}{}", skip_chars(update, overlap));
        }
    }
    join_transcript(current, update)
}

fn reconcile_utterance(spoken: &str, utterance: &str) -> String {
    let utterance = utterance.trim();
    if utterance.is_empty() {
        return spoken.to_string();
    }
    if spoken.trim().is_empty() {
        return utterance.to_string();
    }
    let spoken_words = words(spoken);
    let utterance_words = words(utterance);
    if utterance_words.len() > spoken_words.len() && starts_with_words(&utterance_words, &spoken_words) {
        let tail_start = utterance_words[spoken_words.len()].start;
        return join_transcript(spoken, skip_chars(utterance, tail_start));
    }
    spoken.to_string()
}

fn dedupe_repeated(text: &str) -> String {
    let found = words(text);
    if found.len() < 8 {
        return text.to_string();
    }
    let values: Vec<&str> = found.iter().map(|word| word.value.as_str()).collect();
    for block in (4..=found.len() / 2).rev() {
        if block * 2 != found.len() {
            continue;
        }
        if values[..block] == values[block..block * 2] {
            return take_chars(text, found[block].start).trim_end().to_string();
        }
    }
    text.to_string()
}

fn starts_with_words(words: &[Word], prefix: &[Word]) -> bool {
    words.len() >= prefix.len()
        && words.iter().zip(prefix).all(|(word, pre)| word.value == pre.value)
}

fn ends_with_words(words: &[Word], suffix: &[Word]) -> bool {
    words.len() >= suffix.len()
        && words[words.len() - suffix.len()..]
            .iter()
            .zip(suffix)
            .all(|(word, suf)| word.value == suf.value)
}

fn contains_words(words: &[Word], needle: &[Word]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > words.len() {
        return false;
    }
    words.windows(needle.len()).any(|window| {
        window.iter().zip(needle).all(|(word, need)| word.value == need.value)
    })
}

fn word_prefix_overlap(current: &[Word], update: &[Word]) -> Option<usize> {
    let max = current.len().min(update.len());
    for overlap in (1..=max).rev() {
        if current[current.len() - overlap..]
            .iter()
            .zip(&update[..overlap])
            .all(|(left, right)| left.value == right.value)
        {
            return Some(overlap);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unset_model_is_grok_and_the_key_stays_out_of_debug() {
        let settings = parse_settings("[stt]\nprovider = \"xai\"\n\n[providers.xai]\napi_key = \"fixture-key\"\n").expect("parse");
        assert_eq!(settings.model, DEFAULT_MODEL);
        assert_eq!(settings.language, "en");
        assert!(settings.websocket_url().contains("model=grok-voice-transcribe-2.0"));
        assert!(settings.websocket_url().contains("sample_rate=16000"));
        assert!(settings.websocket_url().starts_with(STT_URL));
        let rendered = format!("{settings:?}");
        assert!(!rendered.contains("fixture-key"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn a_configured_model_is_encoded_and_a_foreign_provider_is_rejected() {
        let settings = parse_settings(
            "[stt]\nprovider = \"xai\"\nmodel = \"custom model\"\nlanguage = \"en\"\n[providers.xai]\napi_key = \"fixture-key\"\n",
        )
        .expect("parse");
        assert!(settings.websocket_url().contains("model=custom%20model"));
        assert!(!settings.websocket_url().contains("grok-voice-transcribe-2.0"));
        let err = parse_settings("[stt]\nprovider = \"openai\"\n[providers.xai]\napi_key = \"fixture-key\"\n").unwrap_err();
        assert!(err.contains("openai"));
        assert!(parse_settings("[stt]\nprovider = \"xai\"\n").is_err());
    }

    #[test]
    fn config_path_follows_xdg_then_home() {
        let home = Path::new("/Users/example");
        assert_eq!(
            config_path(home, None),
            PathBuf::from("/Users/example/.config/voice-keyboard/config.toml")
        );
        assert_eq!(
            config_path(home, Some("/tmp/xdg")),
            PathBuf::from("/tmp/xdg/voice-keyboard/config.toml")
        );
    }

    #[test]
    fn pcm_boundaries_clamp_and_skip_non_finite_samples() {
        assert_eq!(f32_to_pcm16(&[0.0]), vec![0, 0]);
        assert_eq!(f32_to_pcm16(&[1.0]), i16::MAX.to_le_bytes().to_vec());
        assert_eq!(f32_to_pcm16(&[-1.0]), i16::MIN.to_le_bytes().to_vec());
        assert_eq!(f32_to_pcm16(&[2.0, f32::NAN, f32::NEG_INFINITY]), {
            let mut out = i16::MAX.to_le_bytes().to_vec();
            out.extend_from_slice(&0i16.to_le_bytes());
            out.extend_from_slice(&0i16.to_le_bytes());
            out
        });
    }

    #[test]
    fn errors_that_echo_the_key_are_scrubbed() {
        assert_eq!(public_error("rejected fixture-key now", "fixture-key"), "rejected [redacted] now");
        assert!(!public_error("Bearer fixture-key", "fixture-key").contains("fixture-key"));
    }

    #[test]
    fn chunk_finals_append_and_an_utterance_only_adds_new_words() {
        let mut feed = TranscriptFeed::new();
        feed.push_json(r#"{"type":"transcript.partial","text":"hello","is_final":false,"speech_final":false}"#);
        assert_eq!(feed.assembled(), "hello");
        feed.push_json(r#"{"type":"transcript.partial","text":"hello world","is_final":true,"speech_final":false}"#);
        assert_eq!(feed.assembled(), "hello world");
        feed.push_json(r#"{"type":"transcript.partial","text":"again","is_final":true,"speech_final":false}"#);
        assert_eq!(feed.assembled(), "hello world again");
        feed.push_json(r#"{"type":"transcript.partial","text":"hello world again","is_final":true,"speech_final":true}"#);
        assert_eq!(feed.assembled(), "hello world again");
        feed.push_json(r#"{"type":"transcript.partial","text":"please","is_final":true,"speech_final":false}"#);
        assert_eq!(feed.assembled(), "hello world again please");
        feed.push_json(r#"{"type":"transcript.partial","text":"please thanks","is_final":true,"speech_final":true}"#);
        assert_eq!(feed.assembled(), "hello world again please thanks");
        feed.push_json(r#"{"type":"transcript.done","text":""}"#);
        assert!(feed.is_done());
        assert_eq!(feed.assembled(), "hello world again please thanks");
    }

    #[test]
    fn a_quoted_transcript_and_an_error_event_stay_intact() {
        let mut feed = TranscriptFeed::new();
        feed.push_json(r#"{"type":"transcript.partial","text":"say \"hi\"","is_final":false}"#);
        assert_eq!(feed.assembled(), "say \"hi\"");
        feed.push_json(r#"{"type":"error","message":"provider failed"}"#);
        assert_eq!(feed.error(), Some("provider failed"));
        assert!(feed.is_done());
    }

    #[test]
    fn a_repeated_phrase_collapses_and_a_shorter_update_does_not_duplicate() {
        assert_eq!(dedupe_repeated("one two three four one two three four"), "one two three four");
        assert_eq!(merge_transcript("hello world", "world"), "hello world");
        assert_eq!(reconcile_utterance("", "hello"), "hello");
        assert_eq!(reconcile_utterance("hello", ""), "hello");
    }
}
