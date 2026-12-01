use std::sync::mpsc::Sender;
use std::thread;
use std::time::Instant;

use super::{c_message, drive, elapsed_ms};
use crate::dictation::hotkey::{Gesture, GestureMachine};
use crate::dictation::inject::Keys;
use crate::dictation::keys::{macos_key_name, macos_modifiers_down};
use crate::dictation::text::chunk_utf16;
use crate::dictation::session::Microphone;
use crate::dictation::text::normalize_transcript;

extern "C" {
    fn hf_mic_open(err: *mut u8, err_len: usize) -> *mut core::ffi::c_void;
    fn hf_mic_read(mic: *mut core::ffi::c_void, dst: *mut f32, max_frames: i32) -> i32;
    fn hf_mic_close(mic: *mut core::ffi::c_void);
    fn hf_hotkey_run(
        keys: extern "C" fn(u16, i32, *mut core::ffi::c_void) -> i32,
        tick: extern "C" fn(*mut core::ffi::c_void),
        user: *mut core::ffi::c_void,
    );
    fn hf_mac_last_flags() -> u64;
    fn hf_mac_last_flag_code() -> u16;
    fn hf_type_utf16(units: *const u16, count: i32) -> i32;
    fn hf_backspace(count: i32) -> i32;
}

struct Hook {
    machine: GestureMachine,
    tx: Sender<Gesture>,
    start: Instant,
    mods: Vec<u16>,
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
            Vec::new()
        } else {
            buf.truncate(got as usize);
            buf
        }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Keyboard;

impl Keys for Keyboard {
    fn type_text(&mut self, text: &str) -> Result<(), String> {
        let clean = normalize_transcript(text);
        for chunk in chunk_utf16(&clean, 18) {
            let units: Vec<u16> = chunk.encode_utf16().collect();
            if unsafe { hf_type_utf16(units.as_ptr(), units.len() as i32) } < 0 {
                return Err("could not type into the focused app".to_string());
            }
        }
        Ok(())
    }
    fn delete_chars(&mut self, count: usize) -> Result<(), String> {
        let count = i32::try_from(count).unwrap_or(i32::MAX);
        if unsafe { hf_backspace(count) } < 0 {
            return Err("could not delete typed text".to_string());
        }
        Ok(())
    }
}

pub(crate) fn run() -> Result<(), String> {
    request_microphone();
    drive(Mic { handle: core::ptr::null_mut() }, Keyboard, spawn_hotkey)
}

fn request_microphone() {
    thread::spawn(|| {
        let mut mic = Mic { handle: core::ptr::null_mut() };
        match mic.start() {
            Ok(()) => mic.stop(),
            Err(message) => eprintln!("hyperfurion-dictation: microphone: {message}"),
        }
    });
}

fn spawn_hotkey(tx: Sender<Gesture>, start: Instant) {
    let machine = match GestureMachine::standard() {
        Ok(machine) => machine,
        Err(err) => {
            eprintln!("hyperfurion-dictation: {err}");
            return;
        }
    };
    let hook = Box::new(Hook { machine, tx, start, mods: Vec::new() });
    let ptr = Box::into_raw(hook);
    unsafe { hf_hotkey_run(on_key, on_tick, ptr.cast()) };
}

extern "C" fn on_tick(user: *mut core::ffi::c_void) {
    if user.is_null() {
        return;
    }
    let hook = unsafe { &mut *user.cast::<Hook>() };
    if let Some(gesture) = hook.machine.poll(elapsed_ms(hook.start)) {
        eprintln!("hyperfurion-dictation: hotkey {gesture:?}");
        let _ = hook.tx.send(gesture);
    }
}

extern "C" fn on_key(code: u16, down: i32, user: *mut core::ffi::c_void) -> i32 {
    if user.is_null() {
        return 0;
    }
    let hook = unsafe { &mut *user.cast::<Hook>() };
    let now = elapsed_ms(hook.start);
    if down == 2 {
        let flags = unsafe { hf_mac_last_flags() };
        let changed = unsafe { hf_mac_last_flag_code() };
        let want = macos_modifiers_down(flags, changed);
        let previous = hook.mods.clone();
        for held in &previous {
            if !want.contains(held) {
                if let Some(name) = macos_key_name(*held) {
                    if let Some(gesture) = hook.machine.on_key(*held as u64, name, false, now) {
                        let _ = hook.tx.send(gesture);
                    }
                }
            }
        }
        for held in &want {
            if !previous.contains(held) {
                if let Some(name) = macos_key_name(*held) {
                    if let Some(gesture) = hook.machine.on_key(*held as u64, name, true, now) {
                        let _ = hook.tx.send(gesture);
                    }
                }
            }
        }
        hook.mods = want;
        return 0;
    }
    let Some(name) = macos_key_name(code) else {
        return 0;
    };
    let swallow = hook.machine.should_swallow(name, down == 1);
    if let Some(gesture) = hook.machine.on_key(code as u64, name, down == 1, now) {
        eprintln!("hyperfurion-dictation: hotkey {gesture:?}");
        let _ = hook.tx.send(gesture);
    }
    if swallow { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_a_microphone_reports_a_real_result() {
        let mut mic = Mic { handle: core::ptr::null_mut() };
        match mic.start() {
            Ok(()) => mic.stop(),
            Err(message) => assert!(!message.is_empty()),
        }
    }
}
