//! The dictation hotkey. Hyperfurion VK's default is `control+alt+v` in
//! `auto` mode: a tap toggles, a hold talks until release. The threshold is
//! 280 ms. This state machine is the same one on every platform; only the
//! key codes differ.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyMode {
    Auto,
    Toggle,
    Hold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    Toggle,
    HoldStart,
    HoldStop,
    HoldCancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub modifiers: Vec<String>,
    pub trigger: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

pub fn parse_binding(spec: &str) -> Result<Binding, ParseError> {
    let parts: Vec<String> = spec
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(canonicalize)
        .collect();
    if parts.is_empty() {
        return Err(ParseError { message: "hotkey is empty".to_string() });
    }
    if parts.len() < 2 {
        return Err(ParseError {
            message: "hotkey needs a modifier and a key".to_string(),
        });
    }
    let trigger = parts[parts.len() - 1].clone();
    let modifiers = parts[..parts.len() - 1].to_vec();
    for name in modifiers.iter().chain(std::iter::once(&trigger)) {
        if !known_name(name) {
            return Err(ParseError { message: format!("unsupported hotkey key: {name}") });
        }
    }
    for name in &modifiers {
        if !is_modifier(name) {
            return Err(ParseError { message: format!("unsupported hotkey modifier: {name}") });
        }
    }
    Ok(Binding { modifiers, trigger })
}

fn canonicalize(part: &str) -> String {
    match part.to_ascii_lowercase().as_str() {
        "ctrl" => "control".to_string(),
        "option" | "opt" => "alt".to_string(),
        "cmd" | "command" | "win" | "meta" | "super" => "super".to_string(),
        other => other.to_string(),
    }
}

fn is_modifier(name: &str) -> bool {
    matches!(name, "control" | "alt" | "shift" | "super")
}

fn known_name(name: &str) -> bool {
    is_modifier(name)
        || matches!(name, "space" | "tab" | "backspace" | "escape" | "enter")
        || (name.chars().count() == 1 && name.chars().next().is_some_and(|ch| ch.is_ascii_alphanumeric()))
}

#[derive(Clone, Debug)]
pub struct GestureMachine {
    mode: HotkeyMode,
    binding: Binding,
    threshold_ms: u64,
    down: Vec<(u64, String)>,
    latched: bool,
    pending: bool,
    holding: bool,
    aborted: bool,
    deadline_ms: Option<u64>,
    swallowing: bool,
}

impl GestureMachine {
    pub fn new(mode: HotkeyMode, binding: Binding, threshold_ms: u64) -> Self {
        Self {
            mode,
            binding,
            threshold_ms,
            down: Vec::new(),
            latched: false,
            pending: false,
            holding: false,
            aborted: false,
            deadline_ms: None,
            swallowing: false,
        }
    }

    pub fn standard() -> Result<Self, ParseError> {
        Ok(Self::new(HotkeyMode::Auto, parse_binding("control+alt+v")?, 280))
    }

    /// Rebind without touching gesture state when `spec` is not a hotkey.
    pub fn set_binding(&mut self, spec: String) -> Result<(), ParseError> {
        let binding = parse_binding(&spec)?;
        self.binding = binding;
        Ok(())
    }

    pub fn binding(&self) -> &Binding {
        &self.binding
    }

    pub fn should_swallow(&mut self, name: &str, down: bool) -> bool {
        if name != self.binding.trigger || is_modifier(name) {
            return false;
        }
        if !down {
            let swallowed = self.swallowing;
            self.swallowing = false;
            return swallowed;
        }
        if self.swallowing {
            return true;
        }
        self.swallowing = self.modifiers_held();
        self.swallowing
    }

    pub fn on_key(&mut self, id: u64, name: &str, down: bool, now_ms: u64) -> Option<Gesture> {
        if down {
            if self.down.iter().any(|(held, _)| *held == id) {
                return None;
            }
            self.down.push((id, name.to_string()));
        } else if let Some(index) = self.down.iter().position(|(held, _)| *held == id) {
            self.down.remove(index);
        } else {
            return None;
        }

        if self.binding.modifiers.is_empty()
            && down
            && name != self.binding.trigger
            && (self.latched || self.holding)
            && !self.aborted
        {
            self.aborted = true;
            self.pending = false;
            self.deadline_ms = None;
            if self.holding {
                self.holding = false;
                return Some(Gesture::HoldCancel);
            }
            return None;
        }

        if self.aborted {
            if !self.named_down(&self.binding.trigger) {
                self.aborted = false;
                self.latched = false;
            }
            return None;
        }

        let pressed = self.combo_pressed();
        match self.mode {
            HotkeyMode::Toggle => {
                if pressed && !self.latched {
                    self.latched = true;
                    Some(Gesture::Toggle)
                } else if !pressed {
                    self.latched = false;
                    None
                } else {
                    None
                }
            }
            HotkeyMode::Hold => {
                if pressed && !self.holding {
                    self.holding = true;
                    Some(Gesture::HoldStart)
                } else if !pressed && self.holding {
                    self.holding = false;
                    Some(Gesture::HoldStop)
                } else {
                    None
                }
            }
            HotkeyMode::Auto => {
                if pressed && !self.latched {
                    self.latched = true;
                    self.pending = true;
                    self.deadline_ms = Some(now_ms.saturating_add(self.threshold_ms));
                    None
                } else if !pressed && self.latched {
                    self.latched = false;
                    self.deadline_ms = None;
                    if self.pending {
                        self.pending = false;
                        Some(Gesture::Toggle)
                    } else if self.holding {
                        self.holding = false;
                        Some(Gesture::HoldStop)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        }
    }

    pub fn poll(&mut self, now_ms: u64) -> Option<Gesture> {
        let due = self
            .deadline_ms
            .is_some_and(|deadline| now_ms >= deadline);
        if self.mode == HotkeyMode::Auto && self.latched && self.pending && due && self.combo_pressed()
        {
            self.pending = false;
            self.deadline_ms = None;
            self.holding = true;
            Some(Gesture::HoldStart)
        } else {
            None
        }
    }

    /// A keyboard disappeared. A hold in progress is cancelled, not treated
    /// as a deliberate release. A pending tap is dropped.
    pub fn abandon_ids(&mut self, ids: &[u64]) -> Option<Gesture> {
        self.down.retain(|(id, _)| !ids.contains(id));
        self.deadline_ms = None;
        if self.combo_pressed() {
            return None;
        }
        self.pending = false;
        self.latched = false;
        if self.holding {
            self.holding = false;
            Some(Gesture::HoldCancel)
        } else {
            None
        }
    }

    fn combo_pressed(&self) -> bool {
        self.named_down(&self.binding.trigger) && self.modifiers_held()
    }

    fn modifiers_held(&self) -> bool {
        self.binding.modifiers.iter().all(|name| self.named_down(name))
    }

    fn named_down(&self, name: &str) -> bool {
        self.down.iter().any(|(_, held)| held == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto() -> GestureMachine {
        GestureMachine::standard().expect("default binding")
    }

    fn chord_down(machine: &mut GestureMachine, now: u64) {
        assert_eq!(machine.on_key(1, "control", true, now), None);
        assert_eq!(machine.on_key(2, "alt", true, now), None);
        assert_eq!(machine.on_key(3, "v", true, now), None);
    }

    #[test]
    fn tap_toggles_and_hold_talks() {
        let mut machine = auto();
        chord_down(&mut machine, 0);
        assert_eq!(machine.poll(279), None);
        assert_eq!(machine.on_key(3, "v", false, 100), Some(Gesture::Toggle));

        chord_down(&mut machine, 1_000);
        assert_eq!(machine.poll(1_280), Some(Gesture::HoldStart));
        assert_eq!(machine.on_key(3, "v", false, 1_500), Some(Gesture::HoldStop));
    }

    #[test]
    fn trigger_alone_does_nothing_and_a_bad_binding_is_rejected() {
        let mut machine = auto();
        assert_eq!(machine.on_key(3, "v", true, 0), None);
        assert_eq!(machine.poll(1_000), None);
        let before = machine.binding().clone();
        assert!(machine.set_binding("not a key".to_string()).is_err());
        assert_eq!(machine.binding(), &before);
        assert!(parse_binding("").is_err());
        assert!(parse_binding("v").is_err());
        assert_eq!(parse_binding("ctrl+alt+v").expect("parse").trigger, "v");
    }

    #[test]
    fn toggle_and_hold_modes_and_swallow() {
        let binding = parse_binding("control+alt+v").expect("parse");
        let mut toggle = GestureMachine::new(HotkeyMode::Toggle, binding.clone(), 280);
        assert_eq!(toggle.on_key(1, "control", true, 0), None);
        assert_eq!(toggle.on_key(2, "alt", true, 0), None);
        assert!(toggle.should_swallow("v", true));
        assert_eq!(toggle.on_key(3, "v", true, 0), Some(Gesture::Toggle));
        assert!(toggle.should_swallow("v", false));
        assert_eq!(toggle.on_key(3, "v", false, 10), None);

        let mut hold = GestureMachine::new(HotkeyMode::Hold, binding, 280);
        assert_eq!(hold.on_key(1, "control", true, 0), None);
        assert_eq!(hold.on_key(2, "alt", true, 0), None);
        assert_eq!(hold.on_key(3, "v", true, 0), Some(Gesture::HoldStart));
        assert_eq!(hold.on_key(1, "control", false, 10), Some(Gesture::HoldStop));
    }

    #[test]
    fn a_vanishing_keyboard_cancels_a_hold() {
        let mut machine = auto();
        chord_down(&mut machine, 0);
        assert_eq!(machine.poll(280), Some(Gesture::HoldStart));
        assert_eq!(machine.abandon_ids(&[1, 2, 3]), Some(Gesture::HoldCancel));
    }

    #[test]
    fn two_control_keys_keep_the_chord_until_both_release() {
        let mut machine = auto();
        machine.on_key(1, "control", true, 0);
        machine.on_key(4, "control", true, 0);
        machine.on_key(2, "alt", true, 0);
        machine.on_key(3, "v", true, 0);
        assert_eq!(machine.on_key(1, "control", false, 10), None);
        assert_eq!(machine.poll(280), Some(Gesture::HoldStart));
    }

    #[test]
    fn releasing_an_unknown_key_does_not_drop_a_held_one() {
        let mut machine = auto();
        machine.on_key(1, "control", true, 0);
        assert_eq!(machine.on_key(99, "nope", false, 1), None);
        machine.on_key(2, "alt", true, 2);
        machine.on_key(3, "v", true, 2);
        assert_eq!(machine.poll(300), Some(Gesture::HoldStart));
    }

    #[test]
    fn a_bare_chord_stays_aborted_until_the_trigger_comes_up() {
        let mut machine = GestureMachine::new(
            HotkeyMode::Auto,
            Binding { modifiers: Vec::new(), trigger: "v".to_string() },
            280,
        );
        assert_eq!(machine.on_key(1, "v", true, 0), None);
        assert_eq!(machine.on_key(2, "a", true, 10), None);
        assert_eq!(machine.on_key(2, "a", false, 20), None);
        assert_eq!(machine.on_key(3, "b", true, 30), None);
        assert_eq!(machine.poll(400), None);
    }

    #[test]
    fn the_hold_deadline_does_not_wrap() {
        let mut machine = auto();
        chord_down(&mut machine, u64::MAX - 100);
        assert_eq!(machine.poll(200), None);
        assert_eq!(machine.poll(u64::MAX), Some(Gesture::HoldStart));
    }
}
