//! Telling speech from sound.

/// Whether a transcript contains words somebody said.
///
/// Given a clip without speech, the transcription model returns nothing, bare
/// punctuation, or a bracketed description such as `[typing]`. Passing any of
/// those to the cleanup model gets a reply about the missing transcript, which
/// would land in the user's text.
pub fn heard_speech(transcript: &str) -> bool {
    let mut depth = 0usize;
    transcript.chars().any(|c| {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && c.is_alphanumeric()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_and_silence_are_not_speech() {
        for quiet in [
            "",
            "  \n",
            ".",
            "…",
            "[typing]",
            "[Baby cooing].",
            "(silence)",
        ] {
            assert!(!heard_speech(quiet), "{quiet:?}");
        }
    }

    #[test]
    fn words_are_speech_even_beside_a_described_sound() {
        for spoken in [
            "Yes.",
            "[typing] rename it",
            "7",
            "修正する",
            "ship it (maybe)",
        ] {
            assert!(heard_speech(spoken), "{spoken:?}");
        }
    }
}
