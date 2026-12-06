//! THE READING CONTEXT: the conversation's last turns given to the talker where it takes context, so it embeds them itself
//! (Michael 2026-11-21: "take the embedding itself", "we dont need to hardcode any instructions as we can embed the two
//! last turns and it will always match naturally"). Optional, plain Rust, no app types: the NeuraWeave desktop's worker
//! and Rillio use the same pieces.
//!
//! - A [`ContextTurn`] is one turn of the conversation, the listener's (the person) or the reader's (the voice), carrying
//!   EVERY kind of content it has: its `text` whenever there is text (a written message, a transcript, a sentence just
//!   read) and its `codes` (12 Hz codec frames, 16 codes each) when there is audio of it (Michael: "if a kind of context is
//!   missing, for example when the previous turn was written, the written context should still pass just that the
//!   object wont contain the speech context").
//! - [`compose`] takes the last `listener_turns` and `reader_turns` of each role ([`ContextComposition`], any number:
//!   "can this be dynamic? number of turns increasable/decreasable?") and decides how each enters ([`Part`]).
//! - [`fit`] holds the composed context to one budget of prefill rows ([`CONTEXT_MAX_ROWS`]) by THE TRIM ORDER: text
//!   parts first, then a listener's frames, the reader's audio last (oldest first within each), and the last part left
//!   cut from its oldest end (the reader's audio to its last frames and the words that match); [`Kept`] says what stayed.
//!
//! HOW A TURN ENTERS (the audio-context probe, E:\ml-tools\voice-probe\audio-context\report.txt, 2026-11-21):
//! - The READER'S previous sentence WITH ITS AUDIO, in the reference's in-context (ICL) form: its words before the new
//!   text's in the text rows, its frames after the codec start row, so generation goes on from them in the voice's own
//!   delivery ([`Part::Icl`]; engine.rs, talker prefill_embeds_icl). THE DEFAULT, one sentence: read drift 1.98 st vs
//!   2.51 as shipped (paragraph at once 1.92), the lowest rate drift of all arms, nothing re-spoken in 659 clips; 2
//!   sentences were no better and double the prefill.
//! - A TEXT part ([`Part::Text`]) goes in the context slot BEFORE the role tokens, one chat turn
//!   `<|im_start|>user\n{texts, a line each}<|im_end|>\n` through text_embedding + text_projection with no codec row
//!   added (how the reference builds its instruction rows); a listener's codes ([`Part::Codes`]) go there too, a row a
//!   frame. THE LISTENER IS OFF BY DEFAULT IN ANY FORM: as text it cost the reader's voice identity (speaker similarity
//!   0.735 vs 0.83) and drifted the most; as audio it cloned the listener (0.27). A reader turn with no audio enters as
//!   text only when `reader_text` is on (off: unmeasured for identity; the text-context language arm, read-aloud.md).
//!
//! No context (None, zero turns, or nothing that enters) = the prefill as without it, byte for byte.
//!
//! ```no_run
//! use qwen3_tts_gpu::context::{compose, ContextComposition, ContextTurn, Role};
//! use qwen3_tts_gpu::engine::{Engine, Request, Speaker};
//! # fn demo(engine: &mut Engine, options: qwen3_tts::Options) -> anyhow::Result<()> {
//! let speak = |engine: &mut Engine, text: &str, turns: &[ContextTurn]| -> anyhow::Result<Vec<Vec<u32>>> {
//!     let (context, _kept) = engine.fit_context(compose(turns, &ContextComposition::default()), text)?;
//!     let req = Request { text, speaker: Speaker::Preset("ryan"), language: "english", options, first_frames: 4, chunk_frames: 12, context: Some(&context), streaming_text: false };
//!     let report = engine.speak(&req, &mut |_samples| true)?;
//!     // Feed a sentence back only when it came out whole (never one the length guard cut, nor a failed one).
//!     Ok(if report.capped || report.stopped { Vec::new() } else { report.codes })
//! };
//! let first = "A cache keeps a copy of data close to where it is used.";
//! let codes = speak(engine, first, &[])?;
//! let previous = ContextTurn { role: Role::Reader, text: Some(first.into()), codes: (!codes.is_empty()).then_some(codes) };
//! speak(engine, "When a request arrives, the program looks in the cache first.", &[previous])?;
//! # Ok(()) }
//! ```

use anyhow::Result;

/// The most prefill rows a context takes (text tokens and frames alike): one previous sentence of up to ~10 s (the probe
/// measured 47 frames on average for one), and with it MAX_PROMPT_TOKENS of text, the talker's 256 prefill rows and the
/// length guard's frames after them in its 1024 positions (engine.rs).
pub const CONTEXT_MAX_ROWS: usize = 160;
/// Whether parts with audio enter as audio: the measured default (the audio-context probe).
pub const AUDIO_TURNS_DEFAULT: bool = true;

/// Whose turn: the person listening, or the voice reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Listener,
    Reader,
}

/// 12 Hz codec frames, 16 codes each (the talker's `Frames` items).
pub type Codes = Vec<Vec<u32>>;

/// One turn with every content it has (at least one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextTurn {
    pub role: Role,
    pub text: Option<String>,
    pub codes: Option<Codes>,
}

impl ContextTurn {
    /// A written turn: text, no audio.
    pub fn text(role: Role, text: &str) -> Self {
        Self { role, text: Some(text.to_string()), codes: None }
    }
}

/// How many turns of each role, and how they may enter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextComposition {
    pub listener_turns: usize,
    pub reader_turns: usize,
    /// Parts with audio enter as audio (a reader's in the ICL form).
    pub audio: bool,
    /// A reader turn with no audio that enters enters as text (in the slot).
    pub reader_text: bool,
}

impl Default for ContextComposition {
    /// The measured default: no listener, the reader's previous sentence with its audio.
    fn default() -> Self {
        Self { listener_turns: 0, reader_turns: 1, audio: AUDIO_TURNS_DEFAULT, reader_text: false }
    }
}

/// How a part enters the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Words in the context slot, before the role tokens.
    Text(String),
    /// Frames in the context slot (a listener's audio).
    Codes(Codes),
    /// The reader's words and their frames, in-context: the words before the new text's, the frames after the start row.
    Icl { text: String, codes: Codes },
}

/// A composed context: the parts that enter, oldest first, each with its turn's role.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadingContext {
    pub parts: Vec<(Role, Part)>,
}

impl ReadingContext {
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }
}

/// What [`fit`] kept: the parts composed, the parts kept within the budget, the rows they take, and `cut`: what was
/// taken off the front of the one part left when it alone was over the budget (frames of an audio part, words of a text;
/// 0 when nothing was cut).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub asked: usize,
    pub kept: usize,
    pub rows: usize,
    pub cut: usize,
}

fn text_of(turn: &ContextTurn) -> Option<String> {
    turn.text.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
}

/// The part `turn` enters as under `how`, or none.
fn part_of(turn: &ContextTurn, how: &ContextComposition) -> Option<Part> {
    let codes = turn.codes.as_ref().filter(|c| how.audio && !c.is_empty());
    match turn.role {
        Role::Listener => match codes {
            Some(c) => Some(Part::Codes(c.clone())),
            None => text_of(turn).map(Part::Text),
        },
        Role::Reader => match (codes, text_of(turn)) {
            // The ICL form needs the words the frames say.
            (Some(c), Some(t)) => Some(Part::Icl { text: t, codes: c.clone() }),
            (_, Some(t)) if how.reader_text => Some(Part::Text(t)),
            _ => None,
        },
    }
}

/// The last `how.listener_turns` listener turns and `how.reader_turns` reader turns of `turns` (oldest first) that
/// enter, in their order. Zero of both is no context.
pub fn compose(turns: &[ContextTurn], how: &ContextComposition) -> ReadingContext {
    let mut want = [how.listener_turns, how.reader_turns];
    let mut picked: Vec<(Role, Part)> = Vec::new();
    for turn in turns.iter().rev() {
        let left = &mut want[match turn.role {
            Role::Listener => 0,
            Role::Reader => 1,
        }];
        if *left == 0 {
            continue;
        }
        if let Some(p) = part_of(turn, how) {
            picked.push((turn.role, p));
            *left -= 1;
        }
    }
    picked.reverse();
    ReadingContext { parts: picked }
}

/// THE TRIM ORDER (the read-aloud tone diagnosis, 2026-12-04, E:\ml-tools\qwen-tts-research\diag-2026-12-04; Michael: "your
/// approaches make sense, lets do them"): how long a part holds on when the context is over its budget. Text goes first
/// (the lookahead, a sentence behind given as text, a listener's words), then a listener's frames, the reader's audio
/// last: the sentence behind WITH ITS AUDIO is what keeps the voice where it was (round two: the register step between
/// sentences +0.97 st with no context, +1.53 st with that sentence as text alone, i.e. text without its audio is worse
/// than nothing). Dropping by age alone dropped that audio first (it sits before the lookahead), and the worker's own
/// reports showed reads that kept only the lookahead or nothing: the largest timbre jump measured (d_explain s3, 0.20
/// against a median 0.02) was such a sentence.
fn hold_rank(part: &Part) -> u8 {
    match part {
        Part::Text(_) => 0,
        Part::Codes(_) => 1,
        Part::Icl { .. } => 2,
    }
}

/// The frames of an in-context part kept from its end, and its words cut to match: the same share of its words as of its
/// frames, rounded DOWN (at least one): a word left in the text whose audio was cut would be read as still to say, and
/// spoken again; a little audio at the front with no words, before what the kept words say, leaves the end, where
/// generation goes on from, aligned. Words are whitespace's; a text of one "word" in a script written without spaces
/// (CJK) is cut by characters; one Latin word stays whole.
pub fn icl_tail(text: &str, codes: &Codes, keep: usize) -> Part {
    let frames = codes.len().max(1);
    let share = |n: usize| (n * keep / frames).clamp(1, n.max(1));
    let words: Vec<&str> = text.split_whitespace().collect();
    let text = if words.len() >= 2 {
        words[words.len() - share(words.len())..].join(" ")
    } else if text.chars().any(|c| c as u32 >= 0x2E80) {
        let chars: Vec<char> = text.trim().chars().collect();
        chars[chars.len() - share(chars.len())..].iter().collect()
    } else {
        text.trim().to_string()
    };
    Part::Icl { text, codes: codes[codes.len() - keep..].to_vec() }
}

/// `ctx` within `budget` rows by `rows_of` (the engine's count): parts dropped by THE TRIM ORDER (text first, the
/// reader's audio last; the oldest first within a kind) while more than one is left; if the one left is still over, it is
/// cut from its oldest end until it fits: a text by words, a listener's frames by frames, the reader's audio to its LAST
/// frames with its words cut to match (icl_tail: the most recent audio, rather than none). Nothing fits = empty.
pub fn fit(mut ctx: ReadingContext, budget: usize, rows_of: &dyn Fn(&ReadingContext) -> Result<usize>) -> Result<(ReadingContext, Kept)> {
    let asked = ctx.parts.len();
    if budget == 0 {
        return Ok((ReadingContext::default(), Kept { asked, ..Kept::default() }));
    }
    let mut rows = rows_of(&ctx)?;
    while rows > budget && ctx.parts.len() > 1 {
        let drop = (0..ctx.parts.len()).min_by_key(|&i| (hold_rank(&ctx.parts[i].1), i)).unwrap_or(0);
        ctx.parts.remove(drop);
        rows = rows_of(&ctx)?;
    }
    let mut cut = 0;
    if rows > budget && let Some((role, part)) = ctx.parts.pop() {
        let len = match &part {
            Part::Text(t) => t.split_whitespace().count(),
            Part::Codes(c) | Part::Icl { codes: c, .. } => c.len(),
        };
        let tail = |keep: usize| -> ReadingContext {
            let p = match &part {
                Part::Text(t) => {
                    let w: Vec<&str> = t.split_whitespace().collect();
                    Part::Text(w[w.len() - keep..].join(" "))
                }
                Part::Codes(c) => Part::Codes(c[c.len() - keep..].to_vec()),
                Part::Icl { text, codes } => icl_tail(text, codes, keep),
            };
            ReadingContext { parts: vec![(role, p)] }
        };
        // The most of its end that fits (a binary search over what is kept; the rows grow with it).
        let (mut lo, mut hi) = (0usize, len.saturating_sub(1));
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if rows_of(&tail(mid))? <= budget {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        if lo > 0 {
            ctx = tail(lo);
            rows = rows_of(&ctx)?;
            cut = len - lo;
        } else {
            ctx = ReadingContext::default();
            rows = 0;
        }
    }
    let kept = ctx.parts.len();
    Ok((ctx, Kept { asked, kept, rows, cut }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spoken(role: Role, text: &str, frames: usize) -> ContextTurn {
        ContextTurn { role, text: Some(text.into()), codes: Some(vec![vec![1; 16]; frames]) }
    }
    /// Rows as the engine counts them: one wrapped turn per run of slot texts (5 template tokens + a token a word), a row
    /// a frame, an ICL part its words and its frames.
    fn rows(ctx: &ReadingContext) -> Result<usize> {
        let mut n = 0;
        let mut in_text = false;
        for (_, p) in &ctx.parts {
            match p {
                Part::Text(t) => {
                    n += t.split_whitespace().count() + if in_text { 0 } else { 5 };
                    in_text = true;
                }
                Part::Codes(c) => {
                    n += c.len();
                    in_text = false;
                }
                Part::Icl { text, codes } => n += text.split_whitespace().count() + codes.len(),
            }
        }
        Ok(n)
    }
    fn shown(ctx: &ReadingContext) -> Vec<String> {
        ctx.parts
            .iter()
            .map(|(_, p)| match p {
                Part::Text(t) => t.clone(),
                Part::Codes(c) => format!("<{} frames>", c.len()),
                Part::Icl { text, codes } => format!("{text}+<{}>", codes.len()),
            })
            .collect()
    }
    fn conversation() -> Vec<ContextTurn> {
        vec![
            ContextTurn::text(Role::Listener, "an older question"),
            spoken(Role::Listener, "how does it work", 9),
            spoken(Role::Reader, "one", 10),
            spoken(Role::Reader, "two", 11),
            ContextTurn::text(Role::Reader, "three"),
            spoken(Role::Reader, "four", 13),
            spoken(Role::Reader, "five", 14),
        ]
    }
    const TEXT_ONLY: ContextComposition = ContextComposition { listener_turns: 1, reader_turns: 2, audio: false, reader_text: true };

    #[test]
    fn the_default_is_the_readers_previous_sentence_with_its_audio_and_no_listener() {
        let c = conversation();
        assert_eq!(shown(&compose(&c, &ContextComposition::default())), ["five+<14>"]);
        // The first sentence of a read: no previous audio, and a reader's text alone does not enter by default.
        assert!(compose(&[ContextTurn::text(Role::Reader, "upcoming")], &ContextComposition::default()).is_empty());
    }

    #[test]
    fn the_counts_take_the_last_turns_of_each_role_and_zero_is_no_context() {
        let c = conversation();
        let of = |l, r| shown(&compose(&c, &ContextComposition { listener_turns: l, reader_turns: r, ..TEXT_ONLY }));
        assert!(compose(&c, &ContextComposition { listener_turns: 0, reader_turns: 0, ..TEXT_ONLY }).is_empty());
        assert_eq!(of(1, 0), ["how does it work"]);
        assert_eq!(of(0, 1), ["five"]);
        assert_eq!(of(1, 2), ["how does it work", "four", "five"]);
        assert_eq!(of(2, 5), ["an older question", "how does it work", "one", "two", "three", "four", "five"]);
        assert_eq!(of(5, 9).len(), 7);
    }

    #[test]
    fn a_written_turn_passes_its_text_and_audio_enters_only_where_it_exists_and_is_on() {
        let c = conversation();
        // Audio off: every part is text (a spoken turn still passes its words).
        assert!(compose(&c, &TEXT_ONLY).parts.iter().all(|(_, p)| matches!(p, Part::Text(_))));
        // Audio on, a mix: the written listener and the written reader sentence pass as text, the spoken ones as audio.
        let mix = ContextComposition { listener_turns: 2, reader_turns: 3, audio: true, reader_text: true };
        assert_eq!(shown(&compose(&c, &mix)), ["an older question", "<9 frames>", "three", "four+<13>", "five+<14>"]);
        // A reader turn of audio alone cannot be in-context (no words): nothing of it enters.
        let only_audio = [ContextTurn { role: Role::Reader, text: None, codes: Some(vec![vec![0; 16]; 3]) }];
        assert!(compose(&only_audio, &mix).is_empty());
    }

    #[test]
    fn fit_drops_the_oldest_first_and_reports_what_it_kept() {
        let c = conversation();
        let five = compose(&c, &ContextComposition { listener_turns: 1, reader_turns: 5, ..TEXT_ONLY });
        // 5 template rows + a word each: 14 rows for the six; a budget of 8 keeps the newest three.
        let (kept, k) = fit(five.clone(), 8, &rows).unwrap();
        assert_eq!(shown(&kept), ["three", "four", "five"]);
        assert_eq!(k, Kept { asked: 6, kept: 3, rows: 8, cut: 0 });
        assert_eq!(fit(five, 160, &rows).unwrap().1.kept, 6);
        // The last text left is cut from its oldest end; nothing fits = no context.
        let long = ReadingContext { parts: vec![(Role::Listener, Part::Text("a b c d e f g h".into()))] };
        let (cut, k) = fit(long.clone(), 8, &rows).unwrap();
        assert_eq!(shown(&cut), ["f g h"]);
        assert_eq!(k, Kept { asked: 1, kept: 1, rows: 8, cut: 5 });
        assert_eq!(fit(long, 5, &rows).unwrap().1, Kept { asked: 1, kept: 0, rows: 0, cut: 0 });
        // Five reader sentences with their audio under one budget: the newest that fit; the last left over it alone keeps
        // its last frames (its one word whole).
        let audio5 = compose(&c, &ContextComposition { listener_turns: 0, reader_turns: 5, audio: true, reader_text: false });
        assert_eq!(shown(&audio5), ["one+<10>", "two+<11>", "four+<13>", "five+<14>"]);
        let (m, k) = fit(audio5.clone(), 30, &rows).unwrap();
        assert_eq!(shown(&m), ["four+<13>", "five+<14>"]);
        assert_eq!(k, Kept { asked: 4, kept: 2, rows: 29, cut: 0 });
        let (m, k) = fit(audio5.clone(), 10, &rows).unwrap();
        assert_eq!(shown(&m), ["five+<9>"]);
        assert_eq!(k, Kept { asked: 4, kept: 1, rows: 10, cut: 5 });
        assert_eq!(fit(audio5, 1, &rows).unwrap().1, Kept { asked: 4, kept: 0, rows: 0, cut: 0 });
    }

    #[test]
    fn fit_drops_text_before_the_readers_audio_whatever_their_order() {
        // The read-aloud shape: the sentence behind with its audio, then the next as text (the lookahead). Over the budget
        // the lookahead goes, though it is the newer part (the tone diagnosis, d_explain s3).
        let ctx = ReadingContext {
            parts: vec![
                (Role::Listener, Part::Text("the question".into())),
                (Role::Reader, Part::Icl { text: "behind".into(), codes: vec![vec![1; 16]; 20] }),
                (Role::Reader, Part::Text("the next sentence ahead".into())),
            ],
        };
        // 7 + 21 + 4 = 32 rows (the two texts one run). 25: the oldest text goes first (the listener's: 30 left), then
        // the lookahead; 21 fits.
        let (m, k) = fit(ctx.clone(), 25, &rows).unwrap();
        assert_eq!(shown(&m), ["behind+<20>"]);
        assert_eq!(k, Kept { asked: 3, kept: 1, rows: 21, cut: 0 });
        // A listener's frames hold on longer than any text, the reader's audio longer still.
        let with_codes = ReadingContext {
            parts: vec![
                (Role::Listener, Part::Codes(vec![vec![0; 16]; 4])),
                (Role::Reader, Part::Icl { text: "behind".into(), codes: vec![vec![1; 16]; 20] }),
                (Role::Reader, Part::Text("ahead".into())),
            ],
        };
        assert_eq!(shown(&fit(with_codes.clone(), 26, &rows).unwrap().0), ["<4 frames>", "behind+<20>"]);
        assert_eq!(shown(&fit(with_codes, 24, &rows).unwrap().0), ["behind+<20>"]);
    }

    #[test]
    fn an_icl_part_over_the_budget_keeps_its_last_frames_and_the_words_that_match() {
        let icl = |text: &str, frames: usize| ReadingContext { parts: vec![(Role::Reader, Part::Icl { text: text.into(), codes: (0..frames as u32).map(|i| vec![i; 16]).collect() })] };
        // 10 words + 100 frames = 110 rows; 56: the last frames (the most recent audio) and the same share of words,
        // rounded down.
        let (m, k) = fit(icl("a b c d e f g h i j", 100), 56, &rows).unwrap();
        let Part::Icl { text, codes } = &m.parts[0].1 else { panic!() };
        assert_eq!(codes.last(), Some(&vec![99; 16]));
        assert_eq!(text.split_whitespace().count(), 10 * codes.len() / 100);
        assert!(text.ends_with('j'));
        assert_eq!(k.rows, codes.len() + text.split_whitespace().count());
        assert!(k.rows <= 56 && k.cut == 100 - codes.len());
        // At least one word stays: the words never all go while frames stay.
        let (m, _) = fit(icl("a b c d e f g h i j", 100), 6, &rows).unwrap();
        assert!(matches!(&m.parts[0].1, Part::Icl { text, codes } if text == "j" && codes.len() == 5));
        // A text written without spaces is cut by characters, from its end.
        let (m, _) = fit(icl("一二三四五六七八九十", 100), 56, &rows).unwrap();
        assert!(matches!(&m.parts[0].1, Part::Icl { text, .. } if text.ends_with('十') && text.chars().count() < 10));
    }
}
