//! The prompt around the audio, the tokenizer, the raw output's parsing (qwen_asr.inference.utils
//! parse_asr_output + detect_and_fix_repetitions, ported), and the runaway guard.

use std::path::Path;

use anyhow::{Result, anyhow};
use tokenizers::Tokenizer;

/// The languages the model was trained on (qwen_asr SUPPORTED_LANGUAGES). Hebrew is not one.
pub const SUPPORTED_LANGUAGES: [&str; 30] = [
    "Chinese",
    "English",
    "Cantonese",
    "Arabic",
    "German",
    "French",
    "Spanish",
    "Portuguese",
    "Indonesian",
    "Italian",
    "Korean",
    "Russian",
    "Thai",
    "Vietnamese",
    "Japanese",
    "Turkish",
    "Hindi",
    "Malay",
    "Dutch",
    "Swedish",
    "Danish",
    "Finnish",
    "Polish",
    "Czech",
    "Filipino",
    "Persian",
    "Greek",
    "Romanian",
    "Hungarian",
    "Macedonian",
];

const ASR_TEXT_TAG: &str = "<asr_text>";
const LANG_PREFIX: &str = "language ";

/// "cHINese" -> "Chinese" (normalize_language_name); None when not a supported language.
pub fn canonical_language(s: &str) -> Option<&'static str> {
    let s = s.trim();
    SUPPORTED_LANGUAGES
        .iter()
        .copied()
        .find(|l| l.eq_ignore_ascii_case(s))
}

pub struct AsrTokenizer {
    tok: Tokenizer,
    pub audio_pad: u32,
    /// <|endoftext|> and <|im_end|>: generation stops on either (generate's eos_token_id).
    pub eos: [u32; 2],
}

impl AsrTokenizer {
    pub fn load(path: &Path, audio_pad: u32) -> Result<Self> {
        let tok =
            Tokenizer::from_file(path).map_err(|e| anyhow!("loading {}: {e}", path.display()))?;
        let id = |s: &str| {
            tok.token_to_id(s)
                .ok_or_else(|| anyhow!("tokenizer has no {s}"))
        };
        let eos = [id("<|endoftext|>")?, id("<|im_end|>")?];
        if id("<|audio_pad|>")? != audio_pad {
            return Err(anyhow!(
                "tokenizer's <|audio_pad|> is not the config's {audio_pad}"
            ));
        }
        Ok(Self {
            tok,
            audio_pad,
            eos,
        })
    }

    pub fn encode(&self, s: &str) -> Result<Vec<u32>> {
        Ok(self
            .tok
            .encode(s, false)
            .map_err(|e| anyhow!("tokenizing: {e}"))?
            .get_ids()
            .to_vec())
    }

    /// batch_decode(skip_special_tokens=True, clean_up_tokenization_spaces=False).
    pub fn decode(&self, ids: &[u32]) -> Result<String> {
        self.tok
            .decode(ids, true)
            .map_err(|e| anyhow!("decoding: {e}"))
    }

    /// The reference prompt (the chat template with an empty-or-context system turn and one audio
    /// item, the generation prompt, "language X<asr_text>" when the language is forced, then a
    /// streaming prefix) with `audio_tokens` audio pads. Returns the ids and the first pad's index.
    pub fn prompt(
        &self,
        context: &str,
        audio_tokens: usize,
        language: Option<&str>,
        prefix: &str,
    ) -> Result<(Vec<u32>, usize)> {
        let head =
            format!("<|im_start|>system\n{context}<|im_end|>\n<|im_start|>user\n<|audio_start|>");
        let mut tail = String::from("<|audio_end|><|im_end|>\n<|im_start|>assistant\n");
        if let Some(l) = language {
            tail.push_str(LANG_PREFIX);
            tail.push_str(l);
            tail.push_str(ASR_TEXT_TAG);
        }
        tail.push_str(prefix);
        // The two halves meet at special tokens, which split pre-tokenization: encoding them apart
        // and splicing the pads between is the same as encoding the whole string.
        let mut ids = self.encode(&head)?;
        let at = ids.len();
        ids.extend(std::iter::repeat_n(self.audio_pad, audio_tokens));
        ids.extend(self.encode(&tail)?);
        Ok((ids, at))
    }
}

/// What a transcription says: the language the model named ("" for silence / unknown) and the text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Parsed {
    pub language: String,
    pub text: String,
}

/// parse_asr_output: "language English<asr_text>hello" -> (English, hello); "language None" -> empty;
/// no tag -> all text; a forced language -> the whole output is text.
pub fn parse_output(raw: &str, forced: Option<&str>) -> Parsed {
    let s = raw.trim();
    if s.is_empty() {
        return Parsed::default();
    }
    let s = fix_repetitions(s, 20);
    if let Some(l) = forced {
        return Parsed {
            language: l.to_string(),
            text: s,
        };
    }
    let Some((meta, text)) = s.split_once(ASR_TEXT_TAG) else {
        return Parsed {
            language: String::new(),
            text: s.trim().to_string(),
        };
    };
    if meta.to_lowercase().contains("language none") {
        return Parsed {
            language: String::new(),
            text: text.trim().to_string(),
        };
    }
    let mut language = String::new();
    for line in meta.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.to_lowercase().starts_with(LANG_PREFIX) {
            let v = line[LANG_PREFIX.len()..].trim();
            if !v.is_empty() {
                let mut c = v.chars();
                language = c
                    .next()
                    .map(|f| f.to_uppercase().collect::<String>())
                    .unwrap_or_default()
                    + &c.as_str().to_lowercase();
            }
            break;
        }
    }
    Parsed {
        language,
        text: text.trim().to_string(),
    }
}

/// detect_and_fix_repetitions(text, threshold): a character repeated more than `thresh` times in a
/// row becomes one, then the first pattern of 1..=20 characters repeated `thresh`+ times in a row
/// becomes one copy (and the rest is fixed recursively). Operates on characters, as Python does.
pub fn fix_repetitions(text: &str, thresh: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut res: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let mut count = 1;
        while i + count < chars.len() && chars[i + count] == chars[i] {
            count += 1;
        }
        if count > thresh {
            res.push(chars[i]);
        } else {
            res.extend_from_slice(&chars[i..i + count]);
        }
        i += count;
    }
    fix_patterns(&res, thresh, 20).into_iter().collect()
}

fn fix_patterns(s: &[char], thresh: usize, max_len: usize) -> Vec<char> {
    let n = s.len();
    let min_repeat_chars = thresh * 2;
    if n < min_repeat_chars {
        return s.to_vec();
    }
    let mut result = Vec::with_capacity(n);
    let mut i = 0;
    while i + min_repeat_chars <= n {
        for k in 1..=max_len {
            if i + k * thresh > n {
                break;
            }
            let pattern = &s[i..i + k];
            let valid = (1..thresh).all(|rep| {
                let st = i + rep * k;
                s.get(st..st + k) == Some(pattern)
            });
            if valid {
                let mut end = i + thresh * k;
                while end + k <= n && &s[end..end + k] == pattern {
                    end += k;
                }
                result.extend_from_slice(pattern);
                result.extend(fix_patterns(&s[end..], thresh, max_len));
                return result;
            }
        }
        result.push(s[i]);
        i += 1;
    }
    result.extend_from_slice(&s[i..]);
    result
}

/// The runaway guard (Rillio's recognizer gate saw "ううう..." run to the token cap on a 0.6B
/// region): the decode stops when the newest tokens are one pattern of 1..=MAX_PATTERN tokens
/// repeated RUNAWAY_REPEATS times, and the token budget follows the audio's length.
pub const RUNAWAY_REPEATS: usize = 8;
pub const MAX_PATTERN: usize = 8;

/// True when `ids` ends in a pattern of 1..=MAX_PATTERN tokens repeated RUNAWAY_REPEATS times.
pub fn runaway(ids: &[u32]) -> bool {
    (1..=MAX_PATTERN).any(|k| {
        let need = k * RUNAWAY_REPEATS;
        if ids.len() < need {
            return false;
        }
        let tail = &ids[ids.len() - need..];
        let p = &tail[need - k..];
        tail.chunks_exact(k).all(|c| c == p)
    })
}

/// Tokens a region of `seconds` of audio may produce: the language header and 12 tokens a second
/// (fast Japanese is ~8 characters a second, about one token each; English ~4 tokens a second),
/// never past the reference's max_new_tokens (512).
pub fn token_budget(seconds: f32) -> usize {
    (16.0 + 12.0 * seconds).ceil().min(512.0) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_three_shapes() {
        assert_eq!(
            parse_output("language English<asr_text>Hello there.", None),
            Parsed {
                language: "English".into(),
                text: "Hello there.".into()
            }
        );
        assert_eq!(
            parse_output("language None<asr_text>", None),
            Parsed::default()
        );
        assert_eq!(parse_output("just text", None).text, "just text");
        assert_eq!(
            parse_output("こんにちは", Some("Japanese")).language,
            "Japanese"
        );
        assert_eq!(
            parse_output("language japanese\n<asr_text>はい", None).language,
            "Japanese"
        );
    }

    #[test]
    fn repetitions_collapse_like_the_reference() {
        // 25 of one character -> one.
        let s = format!("a{}b", "う".repeat(25));
        assert_eq!(fix_repetitions(&s, 20), "aうb");
        // 20 or fewer stay.
        let s = "う".repeat(20);
        assert_eq!(fix_repetitions(&s, 20), s);
        // A 2-character pattern 21 times -> once.
        let s = format!("x{}y", "ab".repeat(21));
        assert_eq!(fix_repetitions(&s, 20), "xaby");
    }

    #[test]
    fn runaway_needs_eight_repeats() {
        let mut ids = vec![1, 2, 3];
        ids.extend([7; 7]);
        assert!(!runaway(&ids));
        ids.push(7);
        assert!(runaway(&ids));
        let mut ids: Vec<u32> = vec![9];
        for _ in 0..8 {
            ids.extend([4, 5, 6]);
        }
        assert!(runaway(&ids));
        ids.pop();
        assert!(!runaway(&ids));
    }

    #[test]
    fn budget_grows_with_audio_and_caps() {
        assert_eq!(token_budget(1.0), 28);
        assert_eq!(token_budget(100.0), 512);
    }
}
