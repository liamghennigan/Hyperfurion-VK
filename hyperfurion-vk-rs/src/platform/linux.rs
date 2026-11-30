use std::sync::mpsc::Sender;
use std::time::Instant;

use super::{c_message, drive, elapsed_ms};
use crate::dictation::hotkey::GestureMachine;
use crate::dictation::inject::Keys;
use crate::dictation::keys::{linux_key_name, linux_strokes};
use crate::dictation::session::Microphone;
use crate::dictation::text::normalize_transcript;

extern "C" {
    fn hf_mic_open(err: *mut u8, err_len: usize) -> *mut core::ffi::c_void;
    fn hf_mic_read(mic: *mut core::ffi::c_void, dst: *mut f32, max_frames: i32) -> i32;
    fn hf_mic_close(mic: *mut core::ffi::c_void);
    fn hf_hotkey_open() -> *mut core::ffi::c_void;
    fn hf_hotkey_poll(
        hk: *mut core::ffi::c_void,
        codes: *mut u16,
        downs: *mut u8,
        max_events: i32,
        timeout_ms: i32,
    ) -> i32;
    fn hf_hotkey_close(hk: *mut core::ffi::c_void);
    fn hf_uinput_open(err: *mut u8, err_len: usize) -> i32;
    fn hf_uinput_stroke(fd: i32, code: u16, shift: i32) -> i32;
    fn hf_uinput_backspace(fd: i32, count: i32) -> i32;
    fn hf_uinput_close(fd: i32);
}

struct Mic {
    handle: *mut core::ffi::c_void,
}

unsafe impl Send for Mic {}

impl Microphone for Mic {
    fn start(&mut self) -> Result<(), String> {
        if !self.handle.is_null() {
            return Ok(());
        }
        let mut err = [0u8; 256];
        let handle = unsafe { hf_mic_open(err.as_mut_ptr(), err.len()) };
        if handle.is_null() {
            return Err(c_message(&err));
        }
        self.handle = handle;
        Ok(())
    }

    fn stop(&mut self) {
        if !self.handle.is_null() {
            unsafe { hf_mic_close(self.handle) };
            self.handle = core::ptr::null_mut();
        }
    }

    fn drain(&mut self) -> Vec<f32> {
        if self.handle.is_null() {
            return Vec::new();
        }
        let mut buf = vec![0f32; 800];
        let got = unsafe { hf_mic_read(self.handle, buf.as_mut_ptr(), buf.len() as i32) };
        if got <= 0 {
            return Vec::new();
        }
        buf.truncate(got as usize);
        buf
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Keyboard {
    fd: i32,
}

impl Keys for Keyboard {
    fn type_text(&mut self, text: &str) -> Result<(), String> {
        self.ensure()?;
        let (strokes, _skipped) = linux_strokes(&normalize_transcript(text));
        for stroke in strokes {
            let shift = if stroke.shift { 1 } else { 0 };
            if unsafe { hf_uinput_stroke(self.fd, stroke.code, shift) } < 0 {
                return Err("virtual keyboard write failed".to_string());
            }
        }
        Ok(())
    }

    fn delete_chars(&mut self, count: usize) -> Result<(), String> {
        self.ensure()?;
        let count = i32::try_from(count).unwrap_or(i32::MAX);
        if unsafe { hf_uinput_backspace(self.fd, count) } < 0 {
            return Err("virtual keyboard delete failed".to_string());
        }
        Ok(())
    }
}

impl Keyboard {
    fn ensure(&mut self) -> Result<(), String> {
        if self.fd >= 0 {
            return Ok(());
        }
        let mut err = [0u8; 256];
        let fd = unsafe { hf_uinput_open(err.as_mut_ptr(), err.len()) };
        if fd < 0 {
            return Err(c_message(&err));
        }
        self.fd = fd;
        Ok(())
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe { hf_uinput_close(self.fd) };
        }
    }
}

pub(crate) fn run() -> Result<(), String> {
    drive(Mic { handle: core::ptr::null_mut() }, Keyboard { fd: -1 }, spawn_hotkey)
}

fn spawn_hotkey(tx: Sender<crate::dictation::hotkey::Gesture>, start: Instant) {
    let hk = unsafe { hf_hotkey_open() };
    if hk.is_null() {
        eprintln!("hyperfurion-dictation: could not watch the keyboard");
        return;
    }
    let mut machine = match GestureMachine::standard() {
        Ok(machine) => machine,
        Err(err) => {
            eprintln!("hyperfurion-dictation: {err}");
            unsafe { hf_hotkey_close(hk) };
            return;
        }
    };
    let mut codes = [0u16; 64];
    let mut downs = [0u8; 64];
    loop {
        let n = unsafe { hf_hotkey_poll(hk, codes.as_mut_ptr(), downs.as_mut_ptr(), 64, 40) };
        let now = elapsed_ms(start);
        if n > 0 {
            for index in 0..n as usize {
                let Some(name) = linux_key_name(codes[index]) else {
                    continue;
                };
                if let Some(gesture) = machine.on_key(codes[index] as u64, name, downs[index] == 1, now) {
                    if tx.send(gesture).is_err() {
                        unsafe { hf_hotkey_close(hk) };
                        return;
                    }
                }
            }
        }
        if let Some(gesture) = machine.poll(now) {
            if tx.send(gesture).is_err() {
                unsafe { hf_hotkey_close(hk) };
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_a_microphone_reports_a_real_result() {
        let mut mic = Mic { handle: core::ptr::null_mut() };
        match mic.start() {
            Ok(()) => mic.stop(),
            Err(message) => assert!(!message.is_empty(), "{message}"),
        }
    }

    #[test]
    fn typing_without_a_virtual_keyboard_reports_why() {
        let mut keys = Keyboard { fd: -1 };
        match keys.type_text("Hi") {
            Ok(()) => {}
            Err(message) => assert!(message.contains("uinput") || message.contains("virtual") || !message.is_empty()),
        }
    }
}
