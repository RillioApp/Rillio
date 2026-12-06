//! THE DICTATION POLICY: how much context a word gets on each side before it is committed (the ASR falloff, 2026-12-04;
//! Michael: "a context falloff like heat for perpetuity, at the front and back", "lets make it part of the infference
//! engine, not the app", then for dictation "lets make the window small and skewd towards the past so it feels responsive
//! to the user, and skew it more with time so if the user doesnt continue it still reaches the latest word", and "i think
//! better let silence speed up the skew"). Research record and the sweep behind every constant:
//! E:\ml-tools\asr-research\report.md.
//!
//! The window the recognizer re-reads is small and skewed to the past, thinning with distance:
//!   - BEHIND, the nearest `behind_audio_s` of committed speech stays in the window as AUDIO, its words handed to the
//!     decoder as the forced prefix (they are not decided again, the model reads on from them); `behind_text_words`
//!     committed words before that go in as TEXT only (the prompt's system turn, Qwen3-ASR's context); older is dropped.
//!   - AHEAD, a word is committed once the audio after it is at least L: the LOOKAHEAD REQUIREMENT, which is not fixed
//!     but decays as the word waits ([`Policy::required`]): L = lookahead_max_s · shape(progress / horizon_s), where the
//!     word's progress runs at 1 s a second while speech goes on and faster the more surely the audio since it is silence
//!     (`1 + silence_gain · silence`, silence = 1 - the VAD's speech probability, vad.rs speech_prob). So while the
//!     person talks, words get the benefit of what follows; a breath nudges them forward; sustained silence commits the
//!     last word quickly; an unsure VAD (noise, a trailing-off word) degrades between the two; and with nothing new at
//!     all the requirement still reaches zero. The explicit stop commits everything at once (dictate.rs finish).

/// The decay's shape over x = progress / horizon: 1 at x = 0, 0 from x = 1 on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Curve {
    Linear,
    /// exp(-3x), cut to 0 at x = 1 (falls fast first, then lingers).
    Exp,
    /// (1 + cos(pi x)) / 2 (holds first, then falls).
    Cosine,
}

impl Curve {
    pub fn at(self, x: f32) -> f32 {
        if x >= 1.0 {
            return 0.0;
        }
        let x = x.max(0.0);
        match self {
            Curve::Linear => 1.0 - x,
            Curve::Exp => (-3.0 * x).exp(),
            Curve::Cosine => 0.5 * (1.0 + (std::f32::consts::PI * x).cos()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    /// Seconds of new audio between re-reads while words are undecided.
    pub update_s: f32,
    /// Seconds of speech before the first read after a quiet stretch (the first words' latency).
    pub first_update_s: f32,
    /// BEHIND, audio: committed speech kept in the window when it moves, its words the forced prefix.
    pub behind_audio_s: f32,
    /// BEHIND, text: committed words before the window given as the prompt's context.
    pub behind_text_words: usize,
    /// The newest committed words left OUT of the forced prefix (still in the window's audio): the read says them again,
    /// so the punctuation after the last committed word (a sentence's end, a comma) is decided by a read that heard what
    /// follows it, not forced to go on mid-sentence from a prefix that stops at the bare word. 0 forces them all.
    pub reread_units: usize,
    /// The window moves (forward, to keep `behind_audio_s` behind the undecided words) once it is this long.
    pub window_max_s: f32,
    /// AHEAD: L_MAX, the most audio after a word asked for before it is committed.
    pub lookahead_max_s: f32,
    /// The progress over which L falls from L_MAX to 0 (seconds while speech goes on).
    pub horizon_s: f32,
    /// How much faster progress runs in sure silence (rate = 1 + gain · silence).
    pub silence_gain: f32,
    pub curve: Curve,
    /// THE BOUNDARY: a word with another word read after it is committed only once that next word has been read this
    /// many times at its place (or is ready itself), so a split the model makes once ("work" | "trees") is not committed
    /// before a read with more audio could join it ("worktrees"). 1 = no wait.
    pub boundary_reads: usize,
    /// PUNCTUATION WAITS FOR WHAT FOLLOWS (Michael 2026-12-05: "a lot of time when i record something i stop becuase i'm
    /// thinking not becuase i want to stop"): punctuation the model writes after the newest word it read (a read whose
    /// audio ends in a pause, with nothing after the word) is never committed because time passed or the window moved;
    /// it is shown undecided and settled by the first read that hears words after it (the model's own reading of the
    /// join, with the pause and the next speech in its audio), or by the person's stop. false = the earlier engine,
    /// which committed such a mark once the silence had sped its wait past the requirement.
    pub settle_punct: bool,
    /// RESEARCH (probe 1, 2026-12-06), 0 = off: the window's start moves only by whole blocks of this many seconds (the
    /// encoder's 8 s attention block), so the blocks left in the window keep their place in the encoder's grid and a
    /// growing window's reads can reuse them (GpuAsr reusable_windows) between moves.
    pub window_block_s: f32,
    /// RESEARCH (probe 3), 0 = off: a read holding a run of this many words of the context it was given (the app's
    /// context and the committed text, `behind_text_words`) is cut where the run starts: the model copied the prompt.
    pub echo_cut_words: usize,
}

// Every value below is read off the sweep (13 dev clips, 22 min, simulated clock with instant reads; E:\ml-tools\
// asr-research\report.md, sweep-s1/s2.png). WER differences under about 0.7 points there are about 10 words: noise.
/// 0.3 s: 2.5 reads a second for 0.15 s less commit delay; 1.0 s: half the reads, 0.4 s more delay and fewer revisions
/// (5.8 vs 13.7 a minute). 0.5 is the middle; the GPU's duty rule stretches it on a slow device anyway.
pub const UPDATE_S: f32 = 0.5;
/// 0.3 s: first text 0.34 s after speech starts (0.52 at 0.5; today's engine 0.58), WER and cased WER no worse (4.05 /
/// 15.6 vs 4.39 / 16.2: within noise).
pub const FIRST_UPDATE_S: f32 = 0.3;
/// The knee: 0 s costs 1 WER point and 3 cased points (a prefix with no audio under it); 0.5 to 5 s are flat, more only
/// widens every read.
pub const BEHIND_AUDIO_S: f32 = 2.0;
/// No gain from 12 or 30 committed words as context; 60 cost 1.5 WER points (the model copies context into the text).
pub const BEHIND_TEXT_WORDS: usize = 0;
/// Measured harmful: saying the last committed word again cost 0.7 WER points at 1 and 3.7 at 2 (the forced prefix's
/// sentence-end loss it was meant to fix stayed). Kept as a knob, off.
pub const REREAD_UNITS: usize = 0;
/// 5 to 20 s are within noise of each other (20: best cased WER, twice the audio per read); 8 keeps the window small.
pub const WINDOW_MAX_S: f32 = 8.0;
/// L_MAX: 0 commits each word as first read (WER 11.8 vs 4.5); 0.3 to 2.5 s are within noise on WER while the commit
/// delay grows 0.56 -> 0.96 s; 1.0 halves the pause errors of 0.3.
pub const LOOKAHEAD_MAX_S: f32 = 1.0;
/// 1 s: 0.5 s delay, 2 s: 0.76, 4 s: 0.98, WER within noise; 2 with the Exp curve gives 0.57.
pub const HORIZON_S: f32 = 2.0;
/// The silence speed-up: 0 leaves the last word 0.92 s after the person stops, 6 -> 0.27 s, 15 -> 0.12 s, 40 -> 0.02 s.
/// Faster costs quality at mid-sentence pauses (a word committed there before the sentence goes on): 15 cost 1.5 cased
/// points, 40 cost 1 WER point; 15 with Exp and 0.3 s first reads together cost 0.8 WER and 3.5 cased. 6 is the knee.
pub const SILENCE_GAIN: f32 = 6.0;
/// Exp (falls fast, then lingers) commits 0.2 s sooner than Linear at the same WER but with more errors at pauses (0.36 a
/// pause vs 0.29); Cosine reads as Linear at a 0.5 s read cadence.
pub const CURVE: Curve = Curve::Linear;
/// 2 measured on the held-out set (27 clips, report.md "Fix 1"): developer terms written as one word 6 -> 9 of 24
/// ("worktree" 0 -> 2 of 8), term accuracy 82.5 -> 85, pause errors 0.48 -> 0.44, last word to commit unchanged (0.24 s),
/// commit delay p50 +0.18 s; WER 5.93 -> 6.01 and cased WER 16.40 -> 17.03 (both within the set's noise, about 10 words).
/// 3 is the same as 2. On the measured clock: WER 6.25 against 5.75, commit delay p50 +0.2 s; with a project context
/// (Dictation.context) terms 20 -> 22 of 24 for the same delay. It costs more latency than it buys: off.
pub const BOUNDARY_READS: usize = 1;
/// Measured (E:\ml-tools\asr-research\punct, PREREG.md, an_06.txt, pz-results.jsonl): the model's own next-token mass
/// after a held-out boundary tells a sentence end from a mid-clause pause at AUC 0.71 with only silence after the word,
/// 0.98 with the speech that follows (pitch flattened: the same, so it reads words and what follows, not intonation),
/// and greedy writes "." at 90% of thinking pauses before what follows is heard. On the 97-clip pause set (settle off ->
/// on): stops at commas 77 -> 30 of 146, wrong stops at thinking pauses 9 -> 6 (1 s) and 13 -> 8 (2.5 s) of 72, WER
/// 3.31 -> 3.29, commit delay and last-word commit unchanged; question marks 51 -> 44 of 81 (the read that settles the
/// mark has less of the question in its window: open).
pub const SETTLE_PUNCT: bool = true;

impl Default for Policy {
    fn default() -> Self {
        Self {
            update_s: UPDATE_S,
            first_update_s: FIRST_UPDATE_S,
            behind_audio_s: BEHIND_AUDIO_S,
            behind_text_words: BEHIND_TEXT_WORDS,
            reread_units: REREAD_UNITS,
            window_max_s: WINDOW_MAX_S,
            lookahead_max_s: LOOKAHEAD_MAX_S,
            horizon_s: HORIZON_S,
            silence_gain: SILENCE_GAIN,
            curve: CURVE,
            boundary_reads: BOUNDARY_READS,
            settle_punct: SETTLE_PUNCT,
            window_block_s: 0.0,
            echo_cut_words: 0,
        }
    }
}

impl Policy {
    /// L: the audio (seconds) a word must have after it to be committed, given its progress.
    pub fn required(&self, progress_s: f32) -> f32 {
        if self.horizon_s <= 0.0 {
            return 0.0;
        }
        self.lookahead_max_s * self.curve.at(progress_s / self.horizon_s)
    }

    /// Progress a waiting word makes over `dt_s` of audio whose silence (1 - speech probability) is `silence`.
    pub fn progress(&self, dt_s: f32, silence: f32) -> f32 {
        dt_s * (1.0 + self.silence_gain * silence.clamp(0.0, 1.0))
    }
}

/// A word (or, in scripts written without spaces, a character) of a transcript: its span in the text.
pub fn units(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                out.push(&text[s..i]);
            }
        } else if is_unspaced(c) {
            if let Some(s) = start.take() {
                out.push(&text[s..i]);
            }
            // A character of an unspaced script is a unit of its own; punctuation right after it stays with it.
            let mut end = i + c.len_utf8();
            while let Some(&(j, p)) = it.peek() {
                if p.is_whitespace() || p.is_alphanumeric() {
                    break;
                }
                end = j + p.len_utf8();
                it.next();
            }
            out.push(&text[i..end]);
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        out.push(&text[s..]);
    }
    out
}

/// CJK ideographs, kana, hangul, Thai: written without spaces between words.
pub fn is_unspaced(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xAC00..=0xD7AF | 0x0E00..=0x0E7F)
}

/// What decides whether two readings of a unit are the same word: lowercase letters and digits (casing and punctuation
/// may change while it waits; the newest reading is the one committed).
pub fn key(unit: &str) -> String {
    let k: String = unit
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if k.is_empty() { unit.to_string() } else { k }
}

/// Two keys that read as the same word heard a little differently ("contribution" / "contributions", "boland" /
/// "bolan"): one starts with the other, or at most a third of the longer differs (edit distance).
pub fn same_word(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.starts_with(b) || b.starts_with(a) {
        return true;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb)).min(cur + 1).min(row[j] + 1);
            prev = cur;
        }
    }
    row[b.len()] * 3 <= a.len().max(b.len())
}

/// Punctuation that closes what is before it (no space before it).
pub fn is_closing(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | '!'
            | '?'
            | ';'
            | ':'
            | ')'
            | ']'
            | '}'
            | '…'
            | '%'
            | '。'
            | '、'
            | '！'
            | '？'
            | '，'
            | '；'
            | '：'
    )
}

/// A unit's trailing punctuation: (the word, its punctuation). The punctuation after a word depends on what follows it
/// (a pause read as a sentence's end, or a comma), so the engine holds it undecided until a read with words after it.
pub fn split_trailing(unit: &str) -> (&str, &str) {
    let core = unit.trim_end_matches(|c: char| !c.is_alphanumeric());
    if core.is_empty() {
        (unit, "")
    } else {
        (core, &unit[core.len()..])
    }
}

/// `text` with `unit` after it: a space between two units of spaced scripts, none next to an unspaced one, none
/// before closing punctuation.
pub fn join(text: &mut String, unit: &str) {
    let spaced = |c: Option<char>| c.is_some_and(|c| !is_unspaced(c) && !is_closing(c));
    if !text.is_empty()
        && text.chars().last().is_some_and(|c| !is_unspaced(c))
        && spaced(unit.chars().next())
    {
        text.push(' ');
    }
    text.push_str(unit);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_requirement_falls_from_its_max_to_zero_over_the_horizon() {
        let p = Policy {
            lookahead_max_s: 1.0,
            horizon_s: 2.0,
            curve: Curve::Linear,
            ..Policy::default()
        };
        assert_eq!(p.required(0.0), 1.0);
        assert!((p.required(1.0) - 0.5).abs() < 1e-6);
        assert_eq!(p.required(2.0), 0.0);
        assert_eq!(p.required(9.0), 0.0);
        for c in [Curve::Exp, Curve::Cosine] {
            let p = Policy { curve: c, ..p };
            assert_eq!(p.required(0.0), 1.0);
            assert_eq!(p.required(2.0), 0.0);
            assert!(p.required(0.5) > p.required(1.5));
        }
    }

    #[test]
    fn silence_speeds_the_decay_and_speech_keeps_the_base_rate() {
        let p = Policy {
            silence_gain: 6.0,
            ..Policy::default()
        };
        assert_eq!(p.progress(0.1, 0.0), 0.1);
        assert!((p.progress(0.1, 1.0) - 0.7).abs() < 1e-6);
        // Unsure (half silent): in between, so an unsure VAD degrades gracefully.
        assert!((p.progress(0.1, 0.5) - 0.4).abs() < 1e-6);
    }

    #[test]
    fn units_are_words_and_unspaced_characters() {
        assert_eq!(
            units("  Open the file.  Now"),
            vec!["Open", "the", "file.", "Now"]
        );
        assert_eq!(units("今日は、晴れ"), vec!["今", "日", "は、", "晴", "れ"]);
        assert_eq!(units("use 東京 now"), vec!["use", "東", "京", "now"]);
        assert!(units("   ").is_empty());
    }

    #[test]
    fn keys_ignore_casing_and_punctuation() {
        assert_eq!(key("Owls,"), key("owls—"));
        assert_ne!(key("owl"), key("owls"));
        assert_eq!(key("—"), "—");
    }

    #[test]
    fn join_spaces_spaced_scripts_only() {
        let mut s = String::new();
        for u in ["Open", "the", "東", "京", "file."] {
            join(&mut s, u);
        }
        assert_eq!(s, "Open the東京file.");
        let mut s = String::from("Done.");
        join(&mut s, "Next");
        assert_eq!(s, "Done. Next");
        let mut s = String::from("procession");
        join(&mut s, ",");
        join(&mut s, "were");
        assert_eq!(s, "procession, were");
    }

    #[test]
    fn trailing_punctuation_splits_off() {
        assert_eq!(split_trailing("procession."), ("procession", "."));
        assert_eq!(split_trailing("prairie.\""), ("prairie", ".\""));
        assert_eq!(split_trailing("word"), ("word", ""));
        assert_eq!(split_trailing("—"), ("—", ""));
    }
}
