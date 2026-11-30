//! Converge the focused app toward the desired text.
//!
//! The screen is edited only after the injector accepts the edit. A failed
//! keystroke abandons the take: nothing further is typed or deleted.

use super::text::{common_prefix_chars, pop_chars, take_chars};

pub trait Keys {
    fn type_text(&mut self, text: &str) -> Result<(), String>;
    fn delete_chars(&mut self, count: usize) -> Result<(), String>;
}

#[derive(Clone, Debug)]
pub struct Converger {
    screen: String,
    desired: String,
    abandoned: bool,
    burst: usize,
}

impl Converger {
    pub fn new(burst: usize) -> Self {
        Self {
            screen: String::new(),
            desired: String::new(),
            abandoned: false,
            burst: burst.max(1),
        }
    }

    pub fn screen(&self) -> &str {
        &self.screen
    }

    pub fn is_abandoned(&self) -> bool {
        self.abandoned
    }

    pub fn set_target(&mut self, text: &str) {
        if self.abandoned || text == self.desired {
            return;
        }
        self.desired = text.to_string();
    }

    pub fn abandon(&mut self) {
        self.abandoned = true;
    }

    pub fn reset(&mut self) {
        self.screen.clear();
        self.desired.clear();
        self.abandoned = false;
    }

    /// One burst toward the target. `Ok(false)` means the screen already matches.
    pub fn apply<K: Keys>(&mut self, keys: &mut K) -> Result<bool, String> {
        if self.abandoned || self.screen == self.desired {
            return Ok(false);
        }
        let prefix = common_prefix_chars(&self.screen, &self.desired);
        let screen_chars = self.screen.chars().count();
        if screen_chars > prefix {
            let count = (screen_chars - prefix).min(self.burst);
            keys.delete_chars(count)?;
            self.screen = pop_chars(&self.screen, count);
        } else {
            let typed = take_chars_from(&self.desired, screen_chars, self.burst);
            keys.type_text(typed)?;
            self.screen.push_str(typed);
        }
        Ok(true)
    }

    pub fn converge<K: Keys>(&mut self, keys: &mut K, steps: usize) -> Result<(), String> {
        for _ in 0..steps {
            if !self.apply(keys)? {
                return Ok(());
            }
        }
        Ok(())
    }
}

fn take_chars_from(text: &str, skip: usize, take: usize) -> &str {
    let start = text.char_indices().nth(skip).map(|(index, _)| index).unwrap_or(text.len());
    let rest = &text[start..];
    take_chars(rest, take)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Memo {
        screen: String,
        fail: bool,
    }

    impl Keys for Memo {
        fn type_text(&mut self, text: &str) -> Result<(), String> {
            if self.fail {
                return Err("typing failed".to_string());
            }
            self.screen.push_str(text);
            Ok(())
        }

        fn delete_chars(&mut self, count: usize) -> Result<(), String> {
            if self.fail {
                return Err("delete failed".to_string());
            }
            self.screen = pop_chars(&self.screen, count);
            Ok(())
        }
    }

    #[test]
    fn a_revision_repairs_in_place() {
        let mut keys = Memo::default();
        let mut converger = Converger::new(32);
        converger.set_target("Eye scream");
        converger.converge(&mut keys, 8).expect("type");
        assert_eq!(keys.screen, "Eye scream");
        converger.set_target("Ice cream cone");
        converger.converge(&mut keys, 8).expect("repair");
        assert_eq!(keys.screen, "Ice cream cone");
        assert_eq!(converger.screen(), "Ice cream cone");
    }

    #[test]
    fn a_failed_keystroke_leaves_the_screen_and_stops() {
        let mut keys = Memo { screen: String::new(), fail: true };
        let mut converger = Converger::new(8);
        converger.set_target("Hello");
        assert!(converger.apply(&mut keys).is_err());
        assert_eq!(converger.screen(), "");
        assert_eq!(keys.screen, "");
        converger.abandon();
        converger.set_target("Hello again");
        assert_eq!(converger.apply(&mut keys).expect("abandoned"), false);
        assert_eq!(converger.screen(), "");
    }

    #[test]
    fn bursts_respect_scalar_boundaries() {
        let mut keys = Memo::default();
        let mut converger = Converger::new(2);
        converger.set_target("héllo");
        assert!(converger.apply(&mut keys).expect("burst"));
        assert_eq!(keys.screen, "hé");
        converger.converge(&mut keys, 8).expect("rest");
        assert_eq!(keys.screen, "héllo");
    }

    #[test]
    fn a_shorter_target_deletes_only_the_disagreement() {
        let mut keys = Memo::default();
        let mut converger = Converger::new(32);
        converger.set_target("Hello");
        converger.converge(&mut keys, 4).expect("type");
        converger.set_target("Hi");
        assert!(converger.apply(&mut keys).expect("delete"));
        assert_eq!(keys.screen, "H");
    }
}
