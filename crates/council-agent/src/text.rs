//! Small text helpers shared by the agent.

/// Truncate `s` to at most `max_bytes` bytes without splitting a character.
///
/// `String::truncate` **panics** when the byte index is not a UTF-8 character
/// boundary — and it is not, whenever a multi-byte character straddles the
/// cut. A Turkish "ş" is two bytes, an emoji is four. Truncating a JSON tool
/// result at a fixed byte offset therefore panics as soon as the text at that
/// offset happens to be non-ASCII, which for this project means: all the time.
///
/// The cut moves back to the nearest character boundary, so the result is
/// always valid UTF-8 and never longer than `max_bytes`.
pub fn truncate_at_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_untouched() {
        assert_eq!(truncate_at_boundary("hello", 8), "hello");
        assert_eq!(truncate_at_boundary("hello", 5), "hello");
    }

    #[test]
    fn truncation_never_splits_a_character() {
        // "ş" is two bytes: a cut at byte 5 lands inside it.
        let text = "ağaçşey";
        let cut = truncate_at_boundary(text, 5);
        assert!(cut.len() <= 5, "cut was {} bytes", cut.len());
        assert!(text.starts_with(cut), "the cut must be a prefix");
        assert!(std::str::from_utf8(cut.as_bytes()).is_ok());
    }

    #[test]
    fn truncation_survives_emoji() {
        let text = "ok🎉🎉🎉done";
        let cut = truncate_at_boundary(text, 5);
        assert!(cut.len() <= 5);
        assert!(text.starts_with(cut));
    }

    #[test]
    fn a_cut_inside_a_multibyte_character_moves_back_to_the_boundary() {
        // 'ş' occupies bytes 2..4, so byte 3 is inside it.
        let text = "abşcd";
        let cut = truncate_at_boundary(text, 3);
        assert_eq!(cut, "ab");
    }
}
