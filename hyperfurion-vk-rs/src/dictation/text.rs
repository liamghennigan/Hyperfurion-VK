//! Shared text helpers for the molten transcript and the keystroke encoder.
//! Newlines never survive: this port does not press Enter.

/// Collapse line breaks into spaces. Idempotent for any Unicode string.
pub fn normalize_transcript(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push(' ');
        } else if ch == '\n' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn capitalize_word(token: &str) -> String {
    let mut chars = token.chars();
    match chars.next() {
        Some(first) => {
            let mut word = String::new();
            for ch in first.to_uppercase() {
                word.push(ch);
            }
            word.push_str(chars.as_str());
            word
        }
        None => String::new(),
    }
}

pub fn ends_sentence(token: &str) -> bool {
    token
        .chars()
        .rev()
        .find(|ch| !matches!(ch, '"' | '\'' | ')' | ']' | '»' | '”' | '’'))
        .is_some_and(|ch| matches!(ch, '.' | '!' | '?'))
}

/// How many leading scalars `a` and `b` share.
pub fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars()
        .zip(b.chars())
        .take_while(|(left, right)| left == right)
        .count()
}

pub fn pop_chars(text: &str, n: usize) -> String {
    let keep = text.chars().count().saturating_sub(n);
    text.chars().take(keep).collect()
}

pub fn take_chars(text: &str, n: usize) -> &str {
    if n == 0 {
        return "";
    }
    match text.char_indices().nth(n) {
        Some((byte, _)) => &text[..byte],
        None => text,
    }
}

/// Split `text` into pieces whose UTF-16 length is at most `max_units`.
/// A scalar that is longer than `max_units` is emitted alone, never sliced.
pub fn chunk_utf16(text: &str, max_units: usize) -> Vec<String> {
    let limit = max_units.max(1);
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut units = 0usize;
    for ch in text.chars() {
        let mut buf = [0u16; 2];
        let need = ch.encode_utf16(&mut buf).len();
        if units > 0 && units + need > limit {
            chunks.push(std::mem::take(&mut current));
            units = 0;
        }
        current.push(ch);
        units += need;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// A token may freeze because it is finalized, because it survived the
/// stability horizon, or because a non-ASCII word survived one update.
pub fn token_committable(
    finalized: bool,
    stable_count: u32,
    required: u32,
    elapsed_ms: u64,
    horizon_ms: u64,
    non_ascii: bool,
) -> bool {
    if finalized {
        return true;
    }
    if stable_count >= required && elapsed_ms >= horizon_ms {
        return true;
    }
    non_ascii && stable_count >= 1
}

pub fn effective_stability(adaptive: bool, configured: u32, revision_depth: f64) -> u32 {
    if !adaptive {
        return configured;
    }
    let depth = ceil_nonneg(revision_depth).min(6);
    configured.max(depth)
}

fn ceil_nonneg(value: f64) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let whole = value as u32;
    if (whole as f64) < value {
        whole.saturating_add(1)
    } else {
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_is_idempotent_and_removes_breaks() {
        let once = normalize_transcript("a\r\nb\nc\rd");
        assert_eq!(once, "a b c d");
        assert_eq!(normalize_transcript(&once), once);
        assert_eq!(normalize_transcript("café"), "café");
    }

    #[test]
    fn prefix_and_take_follow_scalars() {
        assert_eq!(common_prefix_chars("héllo", "hélp"), 3);
        assert_eq!(common_prefix_chars("café", "cáfe"), 1);
        assert_eq!(take_chars("héllo", 2), "hé");
        assert_eq!(pop_chars("héllo", 2), "hél");
        assert_eq!(take_chars("ab", 0), "");
        assert_eq!(take_chars("ab", 9), "ab");
    }

    #[test]
    fn utf16_chunks_do_not_split_emoji() {
        let chunks = chunk_utf16("hi😀!", 2);
        assert!(chunks.iter().all(|chunk| {
            let units: usize = chunk.chars().map(|ch| ch.encode_utf16(&mut [0; 2]).len()).sum();
            units <= 2 || chunk.chars().count() == 1
        }));
        assert_eq!(chunks.concat(), "hi😀!");
        assert_eq!(chunk_utf16("", 4), Vec::<String>::new());
    }

    #[test]
    fn commit_gate_is_closed_just_below_the_horizon() {
        assert!(!token_committable(false, 1, 1, 99, 100, false));
        assert!(token_committable(false, 1, 1, 100, 100, false));
        assert!(!token_committable(false, 0, 1, 100, 100, false));
        assert!(token_committable(true, 0, 5, 0, 100, false));
        assert!(token_committable(false, 1, 9, 0, 100, true));
        assert!(!token_committable(false, 0, 9, 0, 100, true));
    }

    #[test]
    fn stability_grows_with_revision_depth_and_ignores_nan() {
        assert_eq!(effective_stability(false, 2, 9.0), 2);
        assert_eq!(effective_stability(true, 2, 0.0), 2);
        assert_eq!(effective_stability(true, 2, 3.1), 4);
        assert_eq!(effective_stability(true, 2, 100.0), 6);
        assert_eq!(effective_stability(true, 2, f64::NAN), 2);
    }
}
