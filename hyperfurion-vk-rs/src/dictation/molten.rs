//! Molten dictation: a transcript stream becomes one desired string.
//!
//! Committed text is frozen. The molten tail can still be rewritten until it
//! survives the stability horizon, the provider finalizes it, or the tail
//! grows past `max_molten_chars`. A whole-clip re-decode (`hold_commits`)
//! freezes nothing until the final transcript. That is how a local model
//! that re-hears the whole take behaves in Hyperfurion VK.

use super::text::{capitalize_word, effective_stability, ends_sentence, normalize_transcript, token_committable};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowConfig {
    pub stability_ms: u64,
    pub stability_updates: u32,
    pub max_molten_chars: usize,
    pub adaptive: bool,
    pub hold_commits: bool,
}

impl Default for FlowConfig {
    fn default() -> Self {
        Self {
            stability_ms: 1500,
            stability_updates: 2,
            max_molten_chars: 160,
            adaptive: true,
            hold_commits: false,
        }
    }
}

#[derive(Clone, Debug)]
struct Meta {
    first_seen_ms: u64,
    stable_count: u32,
}

#[derive(Clone, Debug)]
pub struct FlowEngine {
    config: FlowConfig,
    tokens: Vec<String>,
    meta: Vec<Meta>,
    committed: usize,
    committed_render: String,
    final_tokens: usize,
    revision_depth: f64,
}

impl FlowEngine {
    pub fn new(config: FlowConfig) -> Self {
        Self {
            config,
            tokens: Vec::new(),
            meta: Vec::new(),
            committed: 0,
            committed_render: String::new(),
            final_tokens: 0,
            revision_depth: 0.0,
        }
    }

    pub fn committed_text(&self) -> &str {
        &self.committed_render
    }

    pub fn desired(&self) -> String {
        if self.committed == 0 {
            return render(&self.tokens, true);
        }
        if self.committed >= self.tokens.len() {
            return self.committed_render.clone();
        }
        let mut out = self.committed_render.clone();
        let mut cap = ends_sentence(last_token(&self.committed_render));
        for token in &self.tokens[self.committed..] {
            if !out.is_empty() {
                out.push(' ');
            }
            if cap {
                out.push_str(&capitalize_word(token));
            } else {
                out.push_str(token);
            }
            cap = ends_sentence(token);
        }
        out
    }

    pub fn on_transcript(&mut self, merged: &str, is_final: bool, now_ms: u64) {
        let normalized = normalize_transcript(merged);
        let mut incoming: Vec<String> = normalized.split_whitespace().map(str::to_string).collect();
        if incoming.len() < self.committed {
            incoming = self.tokens[..self.committed].to_vec();
        }
        let old_molten = self.tokens[self.committed..].to_vec();
        let old_meta = self.meta[self.committed..].to_vec();
        let new_molten = incoming[self.committed..].to_vec();
        let mut prefix = 0usize;
        while prefix < old_molten.len()
            && prefix < new_molten.len()
            && old_molten[prefix].to_lowercase() == new_molten[prefix].to_lowercase()
        {
            prefix += 1;
        }
        if !old_molten.is_empty() {
            let depth = (old_molten.len() - prefix) as f64;
            if depth > 0.0 {
                self.revision_depth = self.revision_depth.max(depth);
            }
        }
        let mut merged_meta = Vec::with_capacity(new_molten.len());
        for (index, _) in new_molten.iter().enumerate() {
            if index < prefix {
                let mut meta = old_meta[index].clone();
                meta.stable_count = meta.stable_count.saturating_add(1);
                merged_meta.push(meta);
            } else {
                merged_meta.push(Meta { first_seen_ms: now_ms, stable_count: 0 });
            }
        }
        let mut kept = self.tokens[..self.committed].to_vec();
        kept.extend(new_molten);
        self.tokens = kept;
        self.meta.truncate(self.committed);
        self.meta.extend(merged_meta);
        if is_final {
            self.final_tokens = self.tokens.len();
        }
        self.revision_depth = decay(self.revision_depth, 0.98);
        self.commit_ready(now_ms);
    }

    pub fn on_tick(&mut self, now_ms: u64) {
        self.revision_depth = decay(self.revision_depth, 0.995);
        self.commit_ready(now_ms);
    }

    pub fn finalize(&mut self, merged: &str, now_ms: u64) -> String {
        self.on_transcript(merged, true, now_ms);
        while self.committed < self.tokens.len() {
            self.commit_one();
        }
        self.committed_render.clone()
    }

    fn commit_ready(&mut self, now_ms: u64) {
        let required = effective_stability(
            self.config.adaptive,
            self.config.stability_updates,
            self.revision_depth,
        );
        while self.committed < self.tokens.len() {
            let meta = &self.meta[self.committed];
            let elapsed = now_ms.saturating_sub(meta.first_seen_ms);
            let ready = if self.config.hold_commits {
                self.committed < self.final_tokens
            } else {
                token_committable(
                    self.committed < self.final_tokens,
                    meta.stable_count,
                    required,
                    elapsed,
                    self.config.stability_ms,
                    !self.tokens[self.committed].is_ascii(),
                )
            };
            if !ready {
                break;
            }
            self.commit_one();
        }
        if self.config.hold_commits {
            return;
        }
        while self.committed < self.tokens.len() {
            let molten = self.desired().chars().count().saturating_sub(self.committed_render.chars().count());
            if molten <= self.config.max_molten_chars {
                break;
            }
            self.commit_one();
        }
    }

    fn commit_one(&mut self) {
        self.committed += 1;
        self.committed_render = render(&self.tokens[..self.committed], true);
    }
}

fn render(tokens: &[String], mut capitalize: bool) -> String {
    let mut out = String::new();
    for token in tokens {
        if !out.is_empty() {
            out.push(' ');
        }
        if capitalize {
            out.push_str(&capitalize_word(token));
        } else {
            out.push_str(token);
        }
        capitalize = ends_sentence(token);
    }
    out
}

fn last_token(text: &str) -> &str {
    text.split_whitespace().last().unwrap_or("")
}

fn decay(depth: f64, factor: f64) -> f64 {
    if !depth.is_finite() || depth <= 0.0 {
        0.0
    } else {
        depth * factor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(stability_ms: u64, updates: u32, max_molten: usize, hold: bool) -> FlowEngine {
        FlowEngine::new(FlowConfig {
            stability_ms,
            stability_updates: updates,
            max_molten_chars: max_molten,
            adaptive: false,
            hold_commits: hold,
        })
    }

    #[test]
    fn nothing_commits_before_stability_and_a_revision_rewrites() {
        let mut engine = engine(1000, 2, 160, false);
        engine.on_transcript("hello world", false, 0);
        assert_eq!(engine.desired(), "Hello world");
        assert_eq!(engine.committed_text(), "");
        engine.on_transcript("yellow whirled", false, 100);
        assert_eq!(engine.desired(), "Yellow whirled");
    }

    #[test]
    fn stable_words_freeze_and_a_later_revision_cannot_cross_them() {
        let mut engine = engine(100, 1, 160, false);
        engine.on_transcript("hello world", false, 0);
        engine.on_transcript("hello world again", false, 200);
        engine.on_tick(500);
        engine.on_transcript("goodbye planet again", false, 600);
        let desired = engine.desired();
        assert!(desired.starts_with("Hello world"), "{desired}");
        assert!(!desired.starts_with("Goodbye"));
    }

    #[test]
    fn a_final_transcript_locks_the_floor() {
        let mut engine = engine(1500, 2, 160, false);
        engine.on_transcript("hello world", true, 0);
        engine.on_transcript("yellow whirled", false, 100);
        assert_eq!(engine.desired(), "Hello world");
    }

    #[test]
    fn molten_tail_stays_within_the_character_cap() {
        let mut engine = engine(60_000, 99, 20, false);
        engine.on_transcript("a very long sentence that keeps going and going", false, 0);
        let molten = engine.desired().chars().count() - engine.committed_text().chars().count();
        assert!(molten <= 20, "molten {molten} desired {}", engine.desired());
    }

    #[test]
    fn whole_clip_redecode_does_not_freeze_a_revised_prefix() {
        let mut engine = engine(100, 1, 20, true);
        let said = "hello wrld this sentence is long enough to pass the molten cap";
        engine.on_transcript(said, false, 0);
        engine.on_transcript(said, false, 200);
        engine.on_tick(5_000);
        assert_eq!(engine.committed_text(), "");
        let corrected = "yellow world this sentence is long enough to pass the molten cap";
        engine.on_transcript(corrected, false, 5_100);
        assert!(engine.desired().starts_with("Yellow world"), "{}", engine.desired());
        assert!(!engine.desired().contains("wrld"));
        let finished = engine.finalize(corrected, 6_000);
        assert!(finished.starts_with("Yellow world"), "{finished}");
        assert!(!finished.contains("wrld"));
    }

    #[test]
    fn whole_clip_redecode_freezes_once_final() {
        let mut engine = engine(100, 1, 20, true);
        engine.on_transcript("hello world", true, 0);
        engine.on_transcript("yellow whirled", false, 1_000);
        assert_eq!(engine.desired(), "Hello world");
    }

    #[test]
    fn desired_prefix_never_shrinks_as_words_commit() {
        let mut engine = engine(50, 1, 160, false);
        let mut previous = String::new();
        let mut now = 0u64;
        let mut said = String::new();
        for word in ["the", "quick", "brown", "fox", "jumps", "over", "the", "lazy", "dog"] {
            if !said.is_empty() {
                said.push(' ');
            }
            said.push_str(word);
            engine.on_transcript(&said, false, now);
            engine.on_tick(now + 200);
            let desired = engine.desired();
            assert!(desired.starts_with(&previous), "{desired} vs {previous}");
            previous = engine.committed_text().to_string();
            now += 300;
        }
    }
}
