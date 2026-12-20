//! Local cleanup for hesitation sounds left behind by a batch transcript.
//!
//! Scribe's `no_verbatim` mode removes filler words and false starts, but the
//! model can still keep language-specific hesitation sounds such as Turkish
//! `eee` / `ııı` when they are sustained. When `batch_no_verbatim` is enabled,
//! the Scribe batch path drops those standalone sounds after the response
//! arrives. Only clearly elongated hesitation tokens are touched; real words
//! (including short words such as `o`, `bu` or `şey`) are never removed.

/// Remove standalone hesitation tokens from one finished batch transcript.
///
/// Tokens are whitespace-separated; a token counts only when its alphabetic
/// core is an elongated hesitation sound, so attached punctuation is dropped
/// with it. Sentence punctuation that was already attached to a real word is
/// preserved and duplicated commas left behind are collapsed.
pub fn strip_fillers(text: &str) -> String {
    let kept: Vec<&str> = text
        .split_whitespace()
        .filter(|token| !is_filler_token(token))
        .collect();
    tidy_punctuation(&kept.join(" "))
}

fn is_filler_token(token: &str) -> bool {
    let Some((start, end)) = alphabetic_bounds(token) else {
        return false;
    };
    is_filler_core(&token[start..end])
}

fn alphabetic_bounds(token: &str) -> Option<(usize, usize)> {
    let start = token
        .char_indices()
        .find(|(_, ch)| ch.is_alphabetic())
        .map(|(index, _)| index)?;
    let (end_index, end_char) = token
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_alphabetic())?;
    Some((start, end_index + end_char.len_utf8()))
}

fn is_filler_core(core: &str) -> bool {
    let lowered = core.to_lowercase();
    let chars: Vec<char> = lowered.chars().collect();
    if chars.len() < 2 {
        return false;
    }
    let first = chars[0];
    // "ee", "eee", "ııı", "aaa", "mmm", "eee" in any case.
    if chars.iter().all(|ch| *ch == first) {
        return is_vowel(first) || first == 'm';
    }
    // "hm", "hmm", "hmmm".
    first == 'h' && chars[1..].iter().all(|ch| *ch == 'm')
}

fn is_vowel(ch: char) -> bool {
    matches!(ch, 'a' | 'e' | 'ı' | 'i' | 'o' | 'ö' | 'u' | 'ü')
}

fn tidy_punctuation(text: &str) -> String {
    let mut cleaned = text.to_string();
    loop {
        let before = cleaned.clone();
        for (from, to) in [
            (" ,", ","),
            (" .", "."),
            (" !", "!"),
            (" ?", "?"),
            (" ;", ";"),
            (" :", ":"),
        ] {
            cleaned = cleaned.replace(from, to);
        }
        for (from, to) in [
            (", ,", ","),
            (",.", "."),
            (",!", "!"),
            (",?", "?"),
            (",;", ";"),
            (",:", ":"),
            (",,", ","),
        ] {
            cleaned = cleaned.replace(from, to);
        }
        if cleaned == before {
            break;
        }
    }
    cleaned.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::strip_fillers;

    #[test]
    fn removes_turkish_hesitations_between_commas() {
        assert_eq!(
            strip_fillers("Şimdi o paneli, eee, paneli kontrol ettiğimizde şöyle bir şey oluyor."),
            "Şimdi o paneli, paneli kontrol ettiğimizde şöyle bir şey oluyor."
        );
        assert_eq!(
            strip_fillers("Bir de ııı, şuraya bakalım."),
            "Bir de şuraya bakalım."
        );
        assert_eq!(strip_fillers("eee, Hmm, tamam."), "tamam.");
    }

    #[test]
    fn keeps_real_words_that_only_look_short() {
        // Single vowels and words like "o", "bu", "şey", "eee" inside a word stay.
        assert_eq!(strip_fillers("o bu şey oldu"), "o bu şey oldu");
        assert_eq!(strip_fillers("veee dedi"), "veee dedi");
        assert_eq!(strip_fillers("em tamam"), "em tamam");
        assert_eq!(strip_fillers("hm hm"), "");
    }

    #[test]
    fn cleans_punctuation_left_by_dropped_tokens() {
        assert_eq!(strip_fillers("paneli , eee , paneli"), "paneli, paneli");
        assert_eq!(strip_fillers("eee, merhaba ."), "merhaba.");
        assert_eq!(strip_fillers("   "), "");
    }
}
