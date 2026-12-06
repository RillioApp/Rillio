//! DICTATION: an audio stream in, committed and undecided text out, the context policy (policy.rs) inside.
//!
//! The recognizer re-reads a small window of the newest audio every `update_s` while words are undecided. The window
//! starts `behind_audio_s` of committed speech back, and those committed words are handed in as the decoder's forced
//! prefix, so a read decodes only what is undecided and never decides a committed word again; committed words before
//! the window go in as context text (`behind_text_words`). Each read's words are tracked by position: a word that reads
//! the same (policy::key) from one read to the next keeps the audio position where it was first heard and its PROGRESS
//! (policy.rs: audio time waited, faster in silence); a changed word starts again. A word is committed, with every word
//! before it, once the audio the latest read had after it is at least the requirement L(progress). Committed text never
//! changes. The person's stop (`finish`) reads what is undecided once more and commits all of it.
//!
//! Boundary reconciliation: the prefix stops `reread_units` short of the last committed word, so each read says that
//! word again and its punctuation (a sentence's end, or a comma, once the audio after it is heard) is taken from the
//! read, while undecided; the word said again is dropped (a reading that only adds letters grows it, the committed
//! text only grows). When the window moves past every committed word (`behind_audio_s` 0, or a long pause), the audio
//! may still begin with the end of the last committed word; a read that starts with the last committed words again (by
//! key, at most DEDUPE_UNITS) has them dropped.
//!
//! Input: 16 kHz mono f32 in any chunk size. The time base is the audio's own (a word's wait is audio time), so the
//! policy is the same whatever the device's speed; a slow device only reads less often (PARTIAL_DUTY).

use anyhow::Result;

use crate::policy::{self, Policy};
use crate::text::fix_repetitions;
use crate::vad::{EnergyDetector, FRAME};
use crate::{Recognizer, Request, Transcript};

const RATE: f32 = 16_000.0;
const FRAME_S: f32 = FRAME as f32 / RATE;

/// Committed units the start of a moved window may repeat (the end of a word cut by the window's edge).
pub const DEDUPE_UNITS: usize = 2;
/// Speech frames (20 ms, probability over a half) that ask for a read: a click or a key is not dictation.
pub const SPEECH_FRAMES_TO_READ: usize = 3;
/// The window never grows past this (the GPU model's prefill holds 40 s of audio): reached with nothing to move past
/// (no committed word in it), everything undecided is committed and the window starts again at the newest audio.
pub const WINDOW_HARD_MAX_S: f32 = 30.0;
/// Seconds a read may cost per second of new audio before the cadence stretches (stream.rs's rule).
pub const PARTIAL_DUTY: f64 = 0.8;
/// THE CONTEXT ECHO: a read that opens with this many or more of the context's words in a row said them from the prompt,
/// not the audio (measured: a project glossary given as context came out whole at a speech onset, "NeuraWeave, worktree,
/// worktrees, pnpm, ..."); the run is dropped. Two in a row is ordinary speech ("the worktree").
pub const CONTEXT_ECHO_WORDS: usize = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum Said {
    /// The text changed: `committed` never changes again (it only grows); `tail` is the undecided rest.
    Update { committed: String, tail: String },
    /// The stream ended: the whole text, committed.
    Final { language: String, text: String },
}

#[derive(Debug, Clone)]
struct Word {
    text: String,
    key: String,
    /// The audio position (sample) where this reading of the word was first heard (the end of the read it appeared in).
    seen: usize,
    /// Its progress toward commit (policy.rs), seconds.
    progress: f32,
    /// Reads that said it at its place (policy boundary_reads).
    reads: usize,
}

/// What the engine did (the research harness reads it).
#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub reads: usize,
    pub read_audio_s: f64,
    pub read_cost_s: f64,
    /// Where the window moved, in samples.
    pub edges: Vec<usize>,
    /// Reads whose word said again (policy reread_units) came out a little different from the committed one.
    pub reread_changed: usize,
    /// Reads whose continuation went on inside the last committed word (`glue`).
    pub glued: usize,
    /// Commits a word waited for because the word after it had not been read enough (policy boundary_reads).
    pub boundary_waits: usize,
    /// Reads that opened with the context's words (CONTEXT_ECHO_WORDS), dropped.
    pub context_echoes: usize,
    /// RESEARCH (probe 2): per read, (tokens of the draft the read was expected to say again: the reread committed
    /// words and the undecided tail, tokens of the read's continuation, the leading tokens the two share). The shared
    /// run is what a one-pass verification of the old draft would accept.
    pub drafts: Vec<(usize, usize, usize)>,
    /// RESEARCH (probe 3, Policy echo_cut_words): reads cut where a run of the context's words began.
    pub echo_cuts: usize,
    /// Reads whose guessed language was none of the person's languages (`set_languages`, several): read again forced to
    /// the first of them.
    pub language_forced: usize,
}

pub struct Dictation {
    pub policy: Policy,
    /// The forced language (the prompt's own header, never a read's guess); None: the model names it.
    pub language: Option<String>,
    /// The person's languages when there are several (`set_languages`): a guess among them is kept, any other replaced.
    languages: Vec<String>,
    /// The app's own context (names, terms), before the committed text behind the window.
    pub context: String,
    detector: EnergyDetector,
    /// Audio from `base` on (the window's start and after).
    audio: Vec<f32>,
    base: usize,
    pending: Vec<f32>,
    pub samples: usize,
    /// The window's start (absolute sample).
    anchor: usize,
    committed: Vec<Word>,
    committed_text: String,
    /// The trailing punctuation of the last committed word while it is undecided: committed while it was the newest
    /// word read, its punctuation (a pause read as a sentence's end?) waits for a read with words after it.
    held: String,
    /// The last committed word's punctuation is still undecided (`held` is the latest guess at it).
    open: bool,
    /// committed[in_window..] are the window's forced prefix.
    in_window: usize,
    /// "language English<asr_text>" once the model said it (the forced prefix's head).
    header: Option<String>,
    language_said: String,
    tail: Vec<Word>,
    /// The audio end of the latest read.
    read_end: usize,
    /// Where the cadence counts from: the latest read, or the onset of speech after a quiet stretch.
    cadence_from: usize,
    /// Speech frames heard since the latest read (runs of SPEECH_FRAMES_TO_READ or more only).
    speech_since_read: usize,
    /// Speech frames in a row now.
    speech_run: usize,
    last_cost_s: f64,
    told: (String, String),
    pub stats: Stats,
}

impl Dictation {
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            language: None,
            languages: Vec::new(),
            context: String::new(),
            detector: EnergyDetector::default(),
            audio: Vec::new(),
            base: 0,
            pending: Vec::new(),
            samples: 0,
            anchor: 0,
            committed: Vec::new(),
            committed_text: String::new(),
            held: String::new(),
            open: false,
            in_window: 0,
            header: None,
            language_said: String::new(),
            tail: Vec::new(),
            read_end: 0,
            cadence_from: 0,
            speech_since_read: 0,
            speech_run: 0,
            last_cost_s: 0.0,
            told: (String::new(), String::new()),
            stats: Stats::default(),
        }
    }

    /// THE PERSON'S DICTATION LANGUAGES (the app's setting, the names as the model's config lists them). None: the
    /// model names the language on its first read and the recording keeps it (as before the setting). One: forced, the
    /// prompt carries it from the first read. Several: the decoder cannot be restricted to a set (the language is the
    /// first words it writes, greedily), so the model guesses freely; a guess that is one of them is kept, as an
    /// automatic one is, and a guess that is none of them is replaced by the FIRST of them, that read decoded again forced
    /// (one extra read, counted in `stats.language_forced`), and every later read forced to it.
    pub fn set_languages(&mut self, languages: &[String]) {
        self.language = match languages {
            [one] => Some(one.clone()),
            _ => None,
        };
        self.languages = if languages.len() > 1 { languages.to_vec() } else { Vec::new() };
    }

    /// A read's guessed language falls outside the person's several languages.
    fn outside_languages(&self, said: &str) -> bool {
        self.language.is_none()
            && !self.languages.is_empty()
            && !said.is_empty()
            && !self.languages.iter().any(|l| l.eq_ignore_ascii_case(said))
    }

    pub fn committed(&self) -> &str {
        &self.committed_text
    }

    pub fn tail_text(&self) -> String {
        let mut s = self.held.clone();
        for w in &self.tail {
            policy::join(&mut s, &w.text);
        }
        s
    }

    /// committed + tail, as shown.
    pub fn text(&self) -> String {
        let mut s = self.committed_text.clone();
        s.push_str(&self.held);
        for w in &self.tail {
            policy::join(&mut s, &w.text);
        }
        s
    }

    fn secs(n: usize) -> f32 {
        n as f32 / RATE
    }

    /// Feeds samples; returns what changed.
    pub fn push(&mut self, rec: &mut dyn Recognizer, samples: &[f32]) -> Result<Vec<Said>> {
        self.pending.extend_from_slice(samples);
        let whole = self.pending.len() / FRAME * FRAME;
        let frames: Vec<f32> = self.pending.drain(..whole).collect();
        for fr in frames.chunks_exact(FRAME) {
            self.audio.extend_from_slice(fr);
            self.samples += FRAME;
            let p = self.detector.speech_prob(fr);
            self.speech_run = if p > 0.5 { self.speech_run + 1 } else { 0 };
            // Speech counts from a run of SPEECH_FRAMES_TO_READ frames on (a click or a key is no run).
            if self.speech_run == SPEECH_FRAMES_TO_READ {
                // Speech after a quiet stretch: the first read comes `first_update_s` after its onset, not after the
                // last read.
                if self.tail.is_empty() && self.speech_since_read == 0 {
                    self.cadence_from = self
                        .cadence_from
                        .max(self.samples - SPEECH_FRAMES_TO_READ * FRAME);
                }
                self.speech_since_read += SPEECH_FRAMES_TO_READ;
            } else if self.speech_run > SPEECH_FRAMES_TO_READ {
                self.speech_since_read += 1;
            }
            for w in &mut self.tail {
                if w.seen < self.samples {
                    w.progress += self.policy.progress(FRAME_S, 1.0 - p);
                }
            }
        }
        // Idle and quiet: the window follows the audio (nothing in it is needed but the pre-roll and what is behind).
        if self.tail.is_empty() && self.speech_since_read == 0 {
            self.follow_idle();
        }
        let cadence = if self.tail.is_empty() {
            self.policy.first_update_s
        } else {
            self.policy.update_s
        } as f64;
        let every = cadence.max(self.last_cost_s / PARTIAL_DUTY);
        let due = self.speech_since_read > 0
            && (self.samples - self.cadence_from) as f64 >= every * RATE as f64;
        if due {
            self.read(rec)?;
        }
        self.commit_ready();
        Ok(self.tell())
    }

    /// The stream ended (the person's stop): what is undecided is read once more if new speech came, then all committed.
    pub fn finish(&mut self, rec: &mut dyn Recognizer) -> Result<Vec<Said>> {
        let rest = std::mem::take(&mut self.pending);
        self.audio.extend_from_slice(&rest);
        self.samples += rest.len();
        if self.speech_since_read > 0 && self.samples > self.read_end {
            self.read(rec)?;
        }
        self.commit(self.tail.len(), false);
        self.release_held();
        let mut out = self.tell();
        out.push(Said::Final {
            language: self
                .language
                .clone()
                .unwrap_or_else(|| self.language_said.clone()),
            text: self.committed_text.clone(),
        });
        Ok(out)
    }

    fn tell(&mut self) -> Vec<Said> {
        let now = (self.committed_text.clone(), self.tail_text());
        if now == self.told {
            return vec![];
        }
        self.told = now.clone();
        vec![Said::Update {
            committed: now.0,
            tail: now.1,
        }]
    }

    /// Nothing undecided and no speech: the window's start follows the audio, keeping what is behind it.
    fn follow_idle(&mut self) {
        let keep = ((self.policy.behind_audio_s.max(0.0) + 0.3) * RATE) as usize;
        if self.samples.saturating_sub(self.anchor)
            > ((self.policy.window_max_s * RATE) as usize).max(keep)
        {
            let mut target = self.samples.saturating_sub(keep);
            // A thinking pause (policy settle_punct): the newest word's punctuation is still undecided, so the window
            // keeps that word (and the pause) for the read that hears what comes next. Moving past it would settle the
            // guess the model wrote into the silence. Reads bound it (WINDOW_HARD_MAX_S settles everything).
            if self.policy.settle_punct
                && self.open
                && let Some(w) = self.committed.last()
            {
                // As a read moves it: `behind_audio_s` of audio before the point the word was first heard.
                let behind = (self.policy.behind_audio_s.max(0.0) * RATE) as usize;
                target = target.min(w.seen.saturating_sub(behind.max(1)));
            }
            let target = self.snap(target, None);
            self.move_window(target);
        }
    }

    /// A window start `target` on the encoder's block grid (Policy window_block_s; off: `target`): whole blocks from
    /// the current start, rounded up to cover `target` when that stays at or before `limit` (the undecided words), else
    /// rounded down (no move short of a whole block).
    fn snap(&self, target: usize, limit: Option<usize>) -> usize {
        let block = (self.policy.window_block_s.max(0.0) * RATE) as usize;
        if block == 0 || target <= self.anchor {
            return target;
        }
        let d = target - self.anchor;
        let up = self.anchor + d.div_ceil(block) * block;
        match limit {
            Some(l) if up <= l && up <= self.samples => up,
            _ => self.anchor + d / block * block,
        }
    }

    /// The window's start moves forward to `target`. A committed word first heard after it (its end is in the window)
    /// stays as the forced prefix; one first heard at or before it ended before the window and leaves it (it may go in
    /// as context text, `behind_text_words`).
    fn move_window(&mut self, target: usize) {
        let anchor = target.max(self.anchor).min(self.samples);
        let first_after = self
            .committed
            .iter()
            .position(|w| w.seen > anchor)
            .unwrap_or(self.committed.len());
        if anchor == self.anchor {
            return;
        }
        self.anchor = anchor;
        self.in_window = first_after.max(self.in_window);
        if self.in_window >= self.committed.len() {
            self.release_held();
        }
        if self.anchor > self.base {
            self.audio.drain(..self.anchor - self.base);
            self.base = self.anchor;
        }
        self.stats.edges.push(self.anchor);
    }

    /// committed[in_window..forced_end()] are forced; the rest of the window's committed words are read again.
    fn forced_end(&self) -> usize {
        let in_window = self.committed.len().saturating_sub(self.in_window);
        self.committed.len() - self.policy.reread_units.min(in_window)
    }

    fn prefix(&self) -> String {
        if self.in_window >= self.committed.len() {
            return String::new();
        }
        let mut s = String::new();
        for w in &self.committed[self.in_window..self.forced_end()] {
            policy::join(&mut s, &w.text);
        }
        match (&self.language, &self.header) {
            // A forced language puts its own header in the prompt.
            (Some(_), _) => s,
            (None, Some(h)) => format!("{h}{s}"),
            (None, None) => String::new(),
        }
    }

    fn behind_text(&self) -> String {
        let n = self.policy.behind_text_words;
        let mut s = self.context.clone();
        if n > 0 {
            let end = if self.prefix().is_empty() {
                self.committed.len()
            } else {
                self.in_window
            };
            let start = end.saturating_sub(n);
            let mut t = String::new();
            for w in &self.committed[start..end] {
                policy::join(&mut t, &w.text);
            }
            if !s.is_empty() && !t.is_empty() {
                s.push('\n');
            }
            s.push_str(&t);
        }
        s
    }

    fn read(&mut self, rec: &mut dyn Recognizer) -> Result<()> {
        // The window moves once it is long: `behind_audio_s` of committed speech stays behind the undecided words.
        let undecided_from = self
            .committed
            .last()
            .map_or(self.anchor, |w| w.seen)
            .max(self.anchor);
        if Self::secs(self.samples - self.anchor) > self.policy.window_max_s {
            let behind = (self.policy.behind_audio_s.max(0.0) * RATE) as usize;
            let target = self.snap(undecided_from.saturating_sub(behind), Some(undecided_from));
            self.move_window(target);
        }
        if Self::secs(self.samples - self.anchor) > WINDOW_HARD_MAX_S {
            self.commit(self.tail.len(), false);
            let end = self.read_end.max(self.anchor);
            self.move_window(end);
        }
        let wav = self.audio[self.anchor - self.base..self.samples - self.base].to_vec();
        if wav.len() <= crate::mel::N_FFT {
            return Ok(());
        }
        let prefix = self.prefix();
        let reread = self.committed.len() - self.forced_end();
        self.last_cost_s = 0.0;
        let mut t = self.transcribe(rec, &wav, prefix.clone())?;
        // A guess outside the person's languages (set_languages): their first, this read decoded again under it.
        if prefix.is_empty() && self.outside_languages(&t.parsed.language) {
            self.language = self.languages.first().cloned();
            self.stats.language_forced += 1;
            t = self.transcribe(rec, &wav, String::new())?;
        }
        self.after_read();
        let mut glued = false;
        let new = if prefix.is_empty() {
            if self.language.is_none() && !t.parsed.language.is_empty() {
                self.header = Some(format!("language {}<asr_text>", t.parsed.language));
                self.language_said = t.parsed.language.clone();
            }
            t.parsed.text.clone()
        } else {
            // The continuation after the forced prefix; a header said again is not text.
            let raw = t
                .raw
                .rsplit_once("<asr_text>")
                .map_or(t.raw.as_str(), |(_, r)| r);
            glued = raw.starts_with(|c: char| !c.is_whitespace());
            fix_repetitions(raw.trim(), 20)
        };
        let (new, echoed) = self.without_context_echo(&new);
        let glued = glued && !echoed;
        // A prefix forced through the last committed word stops at the bare word: a read that goes on after it decides
        // its punctuation (the continuation starts with it, or with none).
        if reread == 0 && !prefix.is_empty() && !new.is_empty() {
            self.held.clear();
        }
        let forced_last = reread == 0 && self.in_window < self.committed.len();
        let new = if glued && forced_last && self.open {
            self.glue(&new)
        } else {
            new
        };
        // The continuation opens with punctuation only (". Were", or "." alone at a pause): it is the last committed
        // word's, undecided (policy settle_punct), never a unit of its own the commit rule could finalise.
        let new = if self.policy.settle_punct && forced_last && self.open {
            self.take_leading_punct(&new)
        } else {
            new
        };
        self.take_reading(&new, reread, prefix.is_empty());
        Ok(())
    }

    fn transcribe(&mut self, rec: &mut dyn Recognizer, wav: &[f32], prefix: String) -> Result<Transcript> {
        let request = Request {
            language: self.language.clone(),
            context: self.behind_text(),
            prefix,
            max_new_tokens: None,
        };
        let t: Transcript = rec.transcribe(wav, &request)?;
        let cost = t.timing.mel_s + t.timing.encoder_s + t.timing.prefill_s + t.timing.decode_s;
        self.last_cost_s += cost;
        self.stats.reads += 1;
        self.stats.read_audio_s += wav.len() as f64 / RATE as f64;
        self.stats.read_cost_s += cost;
        Ok(t)
    }

    fn after_read(&mut self) {
        self.read_end = self.samples;
        self.cadence_from = self.samples;
        self.speech_since_read = 0;
    }

    /// The read less a run of the context's words it opens with (CONTEXT_ECHO_WORDS or more in a row, by key, in the
    /// context's order); true when one was dropped.
    fn without_context_echo(&mut self, new: &str) -> (String, bool) {
        let ctx: Vec<String> = policy::units(&self.context)
            .iter()
            .filter(|u| u.chars().any(char::is_alphanumeric))
            .map(|u| policy::key(u))
            .collect();
        let units = policy::units(new);
        let words: Vec<(usize, String)> = units
            .iter()
            .enumerate()
            .filter(|(_, u)| u.chars().any(char::is_alphanumeric))
            .map(|(i, u)| (i, policy::key(u)))
            .collect();
        let mut run = 0;
        for start in 0..ctx.len() {
            let n = ctx[start..]
                .iter()
                .zip(&words)
                .take_while(|(c, (_, w))| *c == w)
                .count();
            run = run.max(n);
        }
        if run < CONTEXT_ECHO_WORDS {
            return (new.to_string(), false);
        }
        self.stats.context_echoes += 1;
        // Everything up to the run's last word, and the punctuation units right after it.
        let mut cut = words[run - 1].0 + 1;
        while cut < units.len() && !units[cut].chars().any(char::is_alphanumeric) {
            cut += 1;
        }
        (units[cut..].join(" "), true)
    }

    /// The read's leading punctuation-only units become the last committed word's undecided punctuation (`held`);
    /// returns the rest.
    fn take_leading_punct(&mut self, new: &str) -> String {
        let units = policy::units(new);
        let lead = units
            .iter()
            .take_while(|u| !u.chars().any(char::is_alphanumeric))
            .count();
        if lead == 0 {
            return new.to_string();
        }
        let mut p = std::mem::take(&mut self.held);
        for u in &units[..lead] {
            p.push_str(u);
        }
        self.held = p;
        units[lead..].join(" ")
    }

    /// A continuation that goes on INSIDE the last committed word, a word committed in a pause that was not its end (no
    /// space first: "ly, I" after "gradual", measured at a 1 s mid-sentence pause; or punctuation first: ",s there" after
    /// "contribution"): its letters extend that word (the committed text only grows), its punctuation is held as the
    /// word's, undecided. Returns the rest.
    fn glue(&mut self, new: &str) -> String {
        let Some(first) = policy::units(new).first().copied() else {
            return new.to_string();
        };
        let lead_len = first
            .find(|c: char| c.is_alphanumeric())
            .unwrap_or(first.len());
        let after = &first[lead_len..];
        if after.is_empty() || after.chars().next().is_some_and(policy::is_unspaced) {
            return new.to_string();
        }
        let ext_len = after
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(after.len());
        let (ext, tail_punct) = after.split_at(ext_len);
        if let Some(w) = self.committed.last_mut() {
            w.text.push_str(ext);
            w.key = policy::key(&w.text);
        }
        self.committed_text.push_str(ext);
        self.held = format!("{}{}", &first[..lead_len], tail_punct);
        self.stats.glued += 1;
        new[first.len()..].trim_start().to_string()
    }

    /// A read's undecided words against the last: the same words (by key, from the first) keep their place and progress.
    /// It begins with committed words said again: the `reread` ones left out of the prefix, or (no prefix) the end of the
    /// last committed words at the window's moved start. They are dropped; the last committed word's punctuation, while
    /// undecided, is taken from this reading of it.
    fn take_reading(&mut self, new: &str, reread: usize, no_prefix: bool) {
        let mut units: Vec<&str> = policy::units(new);
        let n = self.committed.len();
        if reread > 0 {
            // Punctuation before the word said again belongs to a forced (decided) word: measured ", windy grass" after
            // the forced "... the rank", which kept "windy" twice.
            let lead = units
                .iter()
                .take_while(|u| !u.chars().any(char::is_alphanumeric))
                .count();
            units.drain(..lead);
        }
        let most = if no_prefix {
            DEDUPE_UNITS.max(reread)
        } else {
            reread
        };
        let mut again = 0;
        for k in (1..=most.min(n).min(units.len())).rev() {
            if self.committed[n - k..]
                .iter()
                .zip(&units[..k])
                .all(|(w, u)| w.key == policy::key(u))
            {
                again = k;
                break;
            }
        }
        if again == 0
            && reread > 0
            && !units.is_empty()
            && policy::same_word(&self.committed[n - 1].key, &policy::key(units[0]))
        {
            // The word said again, heard a little differently. Committed text never changes; a reading that only adds to
            // the word ("contribution" -> "contributions") grows it.
            let (core, _) = policy::split_trailing(units[0]);
            let last = &mut self.committed[n - 1];
            let have = policy::split_trailing(&last.text).0.chars().count();
            if core
                .to_lowercase()
                .starts_with(&policy::split_trailing(&last.text).0.to_lowercase())
                && core.chars().count() > have
                && self.open
            {
                let ext: String = core.chars().skip(have).collect();
                last.text.push_str(&ext);
                last.key = policy::key(&last.text);
                self.committed_text.push_str(&ext);
            }
            self.stats.reread_changed += 1;
            again = 1;
        }
        if again > 0 && self.open {
            self.held = policy::split_trailing(units[again - 1]).1.to_string();
        }
        units.drain(..again);
        let mut same = 0;
        while same < units.len()
            && same < self.tail.len()
            && self.tail[same].key == policy::key(units[same])
        {
            same += 1;
        }
        let mut tail: Vec<Word> = Vec::with_capacity(units.len());
        for (i, u) in units.iter().enumerate() {
            if i < same {
                let mut w = self.tail[i].clone();
                w.text = (*u).to_string();
                w.reads += 1;
                tail.push(w);
            } else {
                tail.push(Word {
                    text: (*u).to_string(),
                    key: policy::key(u),
                    seen: self.samples,
                    progress: 0.0,
                    reads: 1,
                });
            }
        }
        self.tail = tail;
    }

    /// Commits the undecided words whose lookahead in the latest read meets their requirement (and all before them).
    fn commit_ready(&mut self) {
        let ready: Vec<bool> = self
            .tail
            .iter()
            .map(|w| {
                let ahead = Self::secs(self.read_end.saturating_sub(w.seen));
                ahead + 1e-6 >= self.policy.required(w.progress)
            })
            .collect();
        let mut n = 0;
        while n < ready.len() && ready[n] {
            // THE BOUNDARY: the word after it was read once only and is not ready itself: the split between them may
            // still be the model's guess ("work" | "trees" before "worktrees").
            if let Some(next) = self.tail.get(n + 1)
                && next.reads < self.policy.boundary_reads
                && !ready[n + 1]
            {
                self.stats.boundary_waits += 1;
                break;
            }
            n += 1;
        }
        self.commit(n, true);
    }

    /// Commits the first `n` undecided words. `hold`: the newest word read (nothing after it in the read) keeps its
    /// trailing punctuation undecided (`held`).
    fn commit(&mut self, n: usize, hold: bool) {
        let all = self.tail.len();
        // Punctuation-only units at the end of what was read (nothing after them) go with the word before them, held
        // undecided like its own trailing punctuation (policy settle_punct).
        let punct_only = |w: &Word| !w.text.chars().any(char::is_alphanumeric);
        let trailing = self.tail.iter().rev().take_while(|w| punct_only(w)).count();
        if self.policy.settle_punct && hold && n == all && trailing > 0 {
            let marks: String = self.tail.drain(all - trailing..).map(|w| w.text).collect();
            let words = all - trailing;
            if words > 0 {
                self.commit(words, true);
            }
            if self.open || words > 0 {
                self.held.push_str(&marks);
            } else {
                // Nothing undecided to hang them on (the last word's punctuation was settled): kept as read.
                self.tail.push(Word {
                    key: policy::key(&marks),
                    text: marks,
                    seen: self.samples,
                    progress: 0.0,
                    reads: 1,
                });
                self.commit(1, false);
            }
            return;
        }
        for (i, mut w) in self
            .tail
            .drain(..n)
            .collect::<Vec<_>>()
            .into_iter()
            .enumerate()
        {
            self.release_held();
            self.open = hold && i + 1 == all;
            if self.open {
                let (core, punct) = policy::split_trailing(&w.text);
                let (core, punct) = (core.to_string(), punct.to_string());
                w.text = core;
                self.held = punct;
            }
            policy::join(&mut self.committed_text, &w.text);
            self.committed.push(w);
        }
    }

    fn release_held(&mut self) {
        let h = std::mem::take(&mut self.held);
        self.open = false;
        if let Some(w) = self.committed.last_mut() {
            w.text.push_str(&h);
        }
        self.committed_text.push_str(&h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AsrTokenizer, Parsed, Stop, Timing};

    /// A recognizer that "hears" one word a second of the audio it is given after the forced prefix's words, the words
    /// of a fixed script, and remembers every request.
    struct Script {
        tok: AsrTokenizer,
        words: Vec<&'static str>,
        /// The window's start in the stream (the test moves it with the engine) is not known here, so the script's
        /// position is the prefix's word count plus the window's whole seconds after... kept simple: the n-th second
        /// of the stream is words[n], the stream position given by `at`.
        at: std::rc::Rc<std::cell::Cell<usize>>,
        requests: Vec<Request>,
        /// Each read's last word comes out wrong (a guess at a word still being said) when true.
        guess_last: bool,
        /// Each read ends its text with a period (the audio's end read as a sentence's end).
        end_period: bool,
        /// A read forced through the newest word, with a pause after it, writes "." alone (the GPU model's habit).
        bare_period: bool,
        /// The language an unforced read names ("English" unless a test says otherwise).
        says: &'static str,
    }

    impl Recognizer for Script {
        fn transcribe(&mut self, wav: &[f32], r: &Request) -> Result<Transcript> {
            self.requests.push(r.clone());
            let end_s = self.at.get() as f32 / 16_000.0;
            let start_s = end_s - wav.len() as f32 / 16_000.0;
            // Word i is said over [i + 1, i + 2) s (after 1 s of quiet) and heard once it has ended; a word mostly cut
            // off by the window's start is not heard, one cut a little is (the edge's duplicate).
            let heard: Vec<&str> = self
                .words
                .iter()
                .enumerate()
                .filter(|(i, _)| {
                    (*i as f32 + 1.0) >= start_s - 0.3 && (*i as f32 + 2.0) <= end_s + 0.01
                })
                .map(|(_, w)| *w)
                .filter(|w| !w.is_empty())
                .collect();
            let forced = policy::units(
                r.prefix
                    .rsplit_once("<asr_text>")
                    .map_or(r.prefix.as_str(), |(_, p)| p),
            );
            // The decoder reads on after the forced words.
            let after = forced
                .last()
                .and_then(|l| heard.iter().rposition(|h| h == l))
                .map_or(if forced.is_empty() { 0 } else { forced.len() }, |p| p + 1);
            let mut out: Vec<String> = heard.iter().skip(after).map(|s| s.to_string()).collect();
            // A guess at a word that just ended (under half a second of audio after it): the next read, 0.5 s on, hears it
            // right.
            let last_end = self
                .words
                .iter()
                .enumerate()
                .filter(|(i, w)| !w.is_empty() && (*i as f32 + 2.0) <= end_s + 0.01)
                .map(|(i, _)| i as f32 + 2.0)
                .next_back();
            if self.guess_last
                && last_end.is_some_and(|e| end_s - e < 0.49)
                && let Some(l) = out.last_mut()
            {
                l.push_str("qq");
            }
            if self.end_period
                && let Some(l) = out.last_mut()
            {
                l.push('.');
            }
            // Measured on the GPU (midpause_3.0-16, "a daughter. were"): a read forced through the newest word whose
            // audio after it is a pause writes the sentence's end alone, ".".
            let pause_after = last_end.is_some_and(|e| end_s - e > 0.4);
            if self.bare_period && out.is_empty() && !forced.is_empty() && pause_after {
                out.push(".".into());
            }
            let text = out.join(" ");
            // A forced language: the prompt carries the header, the output is text only (text.rs parse_output).
            let language = r.language.clone().unwrap_or_else(|| self.says.to_string());
            let raw = if r.prefix.is_empty() && r.language.is_none() {
                format!("language {language}<asr_text>{text}")
            } else if r.prefix.is_empty() || text.starts_with(policy::is_closing) {
                text.clone()
            } else {
                format!(" {text}")
            };
            Ok(Transcript {
                raw,
                parsed: Parsed { language, text },
                tokens: vec![],
                stop: Stop::Eos,
                audio_tokens: 0,
                prompt_tokens: 0,
                timing: Timing::default(),
            })
        }
        fn tokenizer(&self) -> &AsrTokenizer {
            &self.tok
        }
    }

    fn tokenizer() -> Option<AsrTokenizer> {
        let path = std::path::PathBuf::from(r"E:\ml-tools\batch42\stt\tokenizer\tokenizer.json");
        path.exists()
            .then(|| AsrTokenizer::load(&path, 151_676).unwrap())
    }

    /// `speech_s` of a loud tone after 1 s of quiet, then `quiet_s` of quiet.
    fn signal(speech_s: f32, quiet_s: f32) -> Vec<f32> {
        let n = |s: f32| (s * 16_000.0) as usize;
        let mut v = vec![0.0003f32; n(1.0)];
        v.extend((0..n(speech_s)).map(|i| 0.2 * (i as f32 * 0.09).sin()));
        v.extend(vec![0.0003f32; n(quiet_s)]);
        v
    }

    /// Feeds `x` in 100 ms pieces; returns every Update with the stream time it came at.
    fn run(d: &mut Dictation, rec: &mut Script, x: &[f32]) -> Vec<(f32, String, String)> {
        let mut out = Vec::new();
        for c in x.chunks(1600) {
            rec.at.set(d.samples + c.len());
            for s in d.push(rec, c).unwrap() {
                if let Said::Update { committed, tail } = s {
                    out.push((d.samples as f32 / 16_000.0, committed, tail));
                }
            }
        }
        out
    }

    fn script(words: Vec<&'static str>) -> Option<Script> {
        Some(Script {
            tok: tokenizer()?,
            words,
            at: Default::default(),
            requests: vec![],
            guess_last: false,
            end_period: false,
            bare_period: false,
            says: "English",
        })
    }

    /// A dictation whose last committed word is `last` (its punctuation undecided, guessed as `held`), after "other".
    fn with_last(last: &str, held: &str) -> Dictation {
        let mut d = Dictation::new(Policy::default());
        d.committed = vec![
            Word {
                text: "other".into(),
                key: "other".into(),
                seen: 0,
                progress: 0.0,
                reads: 1,
            },
            Word {
                text: last.into(),
                key: policy::key(last),
                seen: 0,
                progress: 0.0,
                reads: 1,
            },
        ];
        d.committed_text = format!("other {last}");
        d.held = held.into();
        d.open = true;
        d
    }

    #[test]
    fn the_word_said_again_decides_its_punctuation() {
        // Measured on the GPU: a prefix forced through the bare "prairie" read on as ", champ" (the sentence's end lost);
        // the word left out of the prefix is said again with the punctuation the audio after it calls for.
        let mut d = with_last("prairie", ",");
        d.take_reading("prairie. Champ was", 1, false);
        assert_eq!(
            (d.held.as_str(), d.tail_text().as_str()),
            (".", ". Champ was")
        );
        let mut d = with_last("procession", ".");
        d.take_reading("procession were the", 1, false);
        assert_eq!((d.held.as_str(), d.tail_text().as_str()), ("", "were the"));
        // Once decided (a later word committed after it), it is not decided again.
        let mut d = with_last("procession", "");
        d.open = false;
        d.take_reading("procession. Were", 1, false);
        assert_eq!((d.held.as_str(), d.tail_text().as_str()), ("", "Were"));
    }

    #[test]
    fn a_continuation_inside_the_last_committed_word_extends_it() {
        let glued = |cont: &str| {
            let mut d = with_last("gradual", "");
            let rest = d.glue(cont);
            (
                d.committed().to_string(),
                d.held.clone(),
                rest,
                d.committed[1].key.clone(),
            )
        };
        assert_eq!(
            glued("ly, I"),
            (
                "other gradually".into(),
                ",".into(),
                "I".into(),
                "gradually".into()
            )
        );
        assert_eq!(
            glued(",ly I"),
            (
                "other gradually".into(),
                ",".into(),
                "I".into(),
                "gradually".into()
            )
        );
        // Punctuation alone, or a CJK character, is no extension.
        assert_eq!(glued(", I").2, ", I");
        assert_eq!(glued("東京").2, "東京");
    }

    #[test]
    fn a_word_said_again_differently_is_dropped_and_only_grows_the_committed_one() {
        // Measured: "contribution" forced, the audio said "contributions,".
        let mut d = with_last("contribution", "");
        d.take_reading("contributions, there were", 1, false);
        assert_eq!(
            (d.committed(), d.held.as_str(), d.tail_text().as_str()),
            ("other contributions", ",", ", there were")
        );
        assert_eq!(d.stats.reread_changed, 1);
        // A near spelling never changes the committed text.
        let mut d = with_last("Boland", "");
        d.take_reading("Bolan, said", 1, false);
        assert_eq!(
            (d.committed(), d.tail_text().as_str()),
            ("other Boland", ", said")
        );
        // Punctuation before the word said again goes with the forced words before it.
        let mut d = with_last("windy", "");
        d.take_reading(", windy grass", 1, false);
        assert_eq!(d.tail_text(), "grass");
        // A read that skipped the word keeps every word it has.
        let mut d = with_last("contribution", "");
        d.take_reading("there were", 1, false);
        assert_eq!(d.tail_text(), "there were");
    }

    #[test]
    fn committed_text_only_grows_and_the_stop_commits_the_rest() {
        let Some(mut rec) = script(vec!["one", "two", "three", "four", "five", "six"]) else {
            return;
        };
        let mut d = Dictation::new(Policy::default());
        let ups = run(&mut d, &mut rec, &signal(6.0, 0.0));
        let mut last = String::new();
        for (_, c, _) in &ups {
            assert!(
                c.starts_with(&last),
                "committed text changed: {last:?} -> {c:?}"
            );
            last = c.clone();
        }
        assert!(
            !last.is_empty(),
            "words commit while the person talks: {ups:?}"
        );
        let fin = d.finish(&mut rec).unwrap();
        assert!(
            matches!(fin.last(), Some(Said::Final { text, .. }) if text == "one two three four five six"),
            "{fin:?}"
        );
    }

    #[test]
    fn silence_commits_the_last_word_quickly_and_speech_holds_it() {
        let Some(mut rec) = script(vec!["one", "two", "three"]) else {
            return;
        };
        let mut d = Dictation::new(Policy::default());
        let ups = run(&mut d, &mut rec, &signal(3.0, 2.0));
        let done = ups
            .iter()
            .find(|(_, c, _)| c == "one two three")
            .map(|(t, _, _)| *t)
            .expect("all committed in the pause");
        // The last word ends at 4.0 s: committed within a second of silence (one read after it, then the fast decay).
        assert!(done <= 5.0, "committed at {done} s: {ups:?}");
        // While speech goes on, a word waits for audio after it: word i ends at i + 2 s and is committed no sooner than
        // half a second later (the requirement starts at L_MAX = 1 s and falls at the base rate while speech goes on).
        let Some(mut rec) = script(vec!["one", "two", "three", "four", "five", "six"]) else {
            return;
        };
        let mut d = Dictation::new(Policy::default());
        for (t, c, _) in run(&mut d, &mut rec, &signal(6.0, 0.0)) {
            let n = policy::units(&c).len();
            if n > 0 {
                assert!(t >= (n - 1) as f32 + 2.5, "{t}: {c:?}");
            }
        }
    }

    #[test]
    fn a_changed_word_waits_again_and_a_wrong_guess_is_never_committed_while_speech_goes_on() {
        let Some(mut rec) = script(vec![
            "one", "two", "three", "four", "five", "six", "seven", "eight",
        ]) else {
            return;
        };
        rec.guess_last = true;
        let mut d = Dictation::new(Policy::default());
        let ups = run(&mut d, &mut rec, &signal(8.0, 0.0));
        for (_, c, _) in &ups {
            // The last word of each read is "wrong" (qq appended) and the next read changes it: never committed.
            assert!(!c.contains("qq"), "a guess was committed: {c:?}");
        }
    }

    #[test]
    fn the_window_moves_keeping_the_audio_behind_and_its_words_as_the_prefix() {
        let words: Vec<&'static str> = vec![
            "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n",
        ];
        let Some(mut rec) = script(words.clone()) else {
            return;
        };
        let mut d = Dictation::new(Policy {
            window_max_s: 4.0,
            behind_audio_s: 1.0,
            ..Policy::default()
        });
        run(&mut d, &mut rec, &signal(14.0, 0.0));
        assert!(!d.stats.edges.is_empty(), "the window moved");
        assert!(
            rec.requests.iter().any(|r| !r.prefix.is_empty()),
            "committed words behind went in as the forced prefix"
        );
        let fin = d.finish(&mut rec).unwrap();
        assert!(
            matches!(fin.last(), Some(Said::Final { text, .. }) if *text == words.join(" ")),
            "{fin:?}"
        );
    }

    #[test]
    fn a_pause_commits_the_word_but_not_the_sentence_end_the_pause_suggested() {
        let Some(mut rec) = script(vec!["one", "two", "three", "four", "five"]) else {
            return;
        };
        rec.end_period = true;
        let mut d = Dictation::new(Policy::default());
        // "one two" then a 2 s pause (everything committed in it), then "three four five".
        let mut x = signal(2.0, 2.0);
        // Words 2..5 come after the pause: the script places word i at [i + 1, i + 2) s, so the pause is cut out of
        // the script's timeline by speaking words 2-4 at 5-8 s instead (said here as silence then tone).
        x.truncate((5.0 * 16_000.0) as usize);
        x.extend((0..(3 * 16_000)).map(|i| 0.2 * (i as f32 * 0.09).sin()));
        rec.words = vec!["one", "two", "", "", "three", "four", "five"];
        let ups = run(&mut d, &mut rec, &x);
        let paused = ups
            .iter()
            .find(|(t, c, _)| *t < 5.0 && c == "one two")
            .map(|(_, c, u)| (c.clone(), u.clone()));
        assert_eq!(
            paused,
            Some(("one two".to_string(), ".".to_string())),
            "the period waits, shown undecided: {ups:?}"
        );
        for (_, c, _) in &ups {
            assert!(
                !c.contains("two."),
                "a guessed sentence end was committed: {c:?}"
            );
        }
        let fin = d.finish(&mut rec).unwrap();
        // At the stop the last read's own punctuation is kept.
        assert!(
            matches!(fin.last(), Some(Said::Final { text, .. }) if text.starts_with("one two") && text.ends_with("five.")),
            "{fin:?}"
        );
    }

    /// "one two", a 2 s thinking pause, "three four five"; the recognizer writes "." alone after "two" while the audio
    /// after it is the pause. Returns every Update and the final text.
    type Shown = Vec<(f32, String, String)>;

    fn thinking_pause(settle: bool) -> Option<(Shown, String)> {
        let mut rec = script(vec!["one", "two", "", "", "", "three", "four", "five"])?;
        rec.bare_period = true;
        let mut d = Dictation::new(Policy {
            settle_punct: settle,
            ..Policy::default()
        });
        // The voice rings on 1.6 s past "two" (a breath, the room): the engine reads into the pause, as on the GPU;
        // then 1.4 s of quiet and "three four five" from 6 s.
        let mut x = signal(3.6, 1.4);
        x.extend((0..(3 * 16_000)).map(|i| 0.2 * (i as f32 * 0.09).sin()));
        x.extend(vec![0.0003f32; 16_000]);
        let ups = run(&mut d, &mut rec, &x);
        let fin = d.finish(&mut rec).unwrap();
        let Some(Said::Final { text, .. }) = fin.last() else {
            panic!("{fin:?}")
        };
        Some((ups, text.clone()))
    }

    #[test]
    fn a_thinking_pause_never_commits_the_sentence_end_the_model_wrote_into_it() {
        // The earlier engine (settle off): the "." read into the pause was a unit of its own and the silence committed it.
        let Some((ups, fin)) = thinking_pause(false) else {
            return;
        };
        assert!(
            ups.iter().any(|(t, c, _)| *t < 5.0 && c.trim_end().ends_with('.')),
            "the control reproduces the measured fault: {ups:?}"
        );
        assert!(fin.starts_with("one two."), "{fin}");
        // Settled: shown undecided through the pause, never committed; the read that hears "three" decides it.
        let (ups, fin) = thinking_pause(true).unwrap();
        let paused: Vec<_> = ups.iter().filter(|(t, _, _)| *t > 3.5 && *t < 5.0).collect();
        assert!(
            paused.iter().any(|(_, c, u)| c == "one two" && u == "."),
            "the mark is shown undecided: {ups:?}"
        );
        for (_, c, _) in &ups {
            assert!(!c.contains('.'), "a mark the pause suggested was committed: {c:?}");
        }
        assert_eq!(fin, "one two three four five");
    }

    #[test]
    fn a_long_thinking_pause_keeps_the_undecided_word_in_the_window() {
        // Six words, then 8.4 s of quiet (longer than the window: the idle window used to move past "six" and settle
        // the "." read into the pause), then "seven eight".
        let Some(mut rec) = script(vec![
            "one", "two", "three", "four", "five", "six", "", "", "", "", "", "", "", "", "", "seven", "eight",
        ]) else {
            return;
        };
        rec.bare_period = true;
        let mut d = Dictation::new(Policy::default());
        let mut x = signal(7.6, 8.4);
        x.extend((0..(3 * 16_000)).map(|i| 0.2 * (i as f32 * 0.09).sin()));
        x.extend(vec![0.0003f32; 16_000]);
        let ups = run(&mut d, &mut rec, &x);
        // Updates come on a change: the last one before the speech resumes is what is shown through the pause.
        assert!(
            matches!(ups.iter().rev().find(|(t, _, _)| *t < 16.0), Some((_, c, u)) if c.ends_with("six") && u == "."),
            "through the pause the mark is still shown undecided: {ups:?}"
        );
        for (_, c, _) in &ups {
            assert!(!c.contains('.'), "a mark the pause suggested was committed: {c:?}");
        }
        let fin = d.finish(&mut rec).unwrap();
        assert!(
            // At the person's stop the mark read into the final silence is kept.
            matches!(fin.last(), Some(Said::Final { text, .. }) if text == "one two three four five six seven eight."),
            "{fin:?}"
        );
    }

    fn word(text: &str, seen: usize, progress: f32, reads: usize) -> Word {
        Word {
            text: text.into(),
            key: policy::key(text),
            seen,
            progress,
            reads,
        }
    }

    #[test]
    fn a_word_waits_while_the_word_after_it_was_read_once() {
        // Measured: "in work" committed at the read that first said "trees", a split the model made once; the whole
        // reading writes "worktrees".
        let tail = || vec![word("work", 0, 10.0, 2), word("trees", 16_000, 0.0, 1)];
        let mut d = Dictation::new(Policy {
            boundary_reads: 2,
            ..Policy::default()
        });
        d.tail = tail();
        d.read_end = 16_000;
        d.commit_ready();
        assert_eq!((d.committed(), d.stats.boundary_waits), ("", 1));
        // Read again at its place, the split stands: committed.
        d.tail[1].reads = 2;
        d.commit_ready();
        assert_eq!(d.committed(), "work");
        // The next word ready itself (a pause after it): no wait.
        let mut d = Dictation::new(Policy {
            boundary_reads: 2,
            ..Policy::default()
        });
        d.tail = tail();
        d.tail[1].progress = 10.0;
        d.read_end = 16_000;
        d.commit_ready();
        assert_eq!(d.committed(), "work trees");
        // Off (1): today's rule.
        let mut d = Dictation::new(Policy::default());
        d.tail = tail();
        d.read_end = 16_000;
        d.commit_ready();
        assert_eq!(d.committed(), "work");
    }

    #[test]
    fn a_read_that_opens_with_the_context_has_it_dropped() {
        let mut d = Dictation::new(Policy::default());
        d.context = "NeuraWeave, worktree, worktrees, pnpm, npm, e2e, GPU".into();
        // Measured: the glossary came out whole at a speech onset.
        assert_eq!(
            d.without_context_echo("NeuraWeave, worktree, worktrees, pnpm, npm. Today the men"),
            ("Today the men".to_string(), true)
        );
        // A run from inside the context counts too.
        assert_eq!(
            d.without_context_echo("pnpm, npm, e2e. Run it").0,
            "Run it"
        );
        // Two of its words in a row are speech; so are its words later in the read.
        assert_eq!(
            d.without_context_echo("worktree, pnpm install").0,
            "worktree, pnpm install"
        );
        assert_eq!(
            d.without_context_echo("in the worktree worktrees pnpm").0,
            "in the worktree worktrees pnpm"
        );
        assert_eq!(d.stats.context_echoes, 2);
        // No context: nothing to drop.
        let mut d = Dictation::new(Policy::default());
        assert_eq!(d.without_context_echo("a b c").0, "a b c");
    }

    #[test]
    fn a_read_repeating_the_last_committed_words_at_a_moved_window_has_them_dropped() {
        let Some(tok) = tokenizer() else { return };
        let mut d = Dictation::new(Policy::default());
        d.committed = vec![
            Word {
                text: "open".into(),
                key: "open".into(),
                seen: 0,
                progress: 0.0,
                reads: 1,
            },
            Word {
                text: "the".into(),
                key: "the".into(),
                seen: 0,
                progress: 0.0,
                reads: 1,
            },
        ];
        d.take_reading("The file now", 0, true);
        assert_eq!(d.tail_text(), "file now");
        d.tail.clear();
        // Inside the window (a forced prefix, nothing said again) nothing is dropped: "the the" is what was said.
        d.take_reading("the file", 0, false);
        assert_eq!(d.tail_text(), "the file");
        drop(tok);
    }

    /// Dictates "one two three" with the model guessing `says` and the person's `languages`; the requests it made and
    /// the final language.
    fn dictate_in(says: &'static str, languages: &[&str]) -> Option<(Vec<Request>, String, usize)> {
        let mut rec = script(vec!["one", "two", "three"])?;
        rec.says = says;
        let mut d = Dictation::new(Policy::default());
        d.set_languages(&languages.iter().map(|l| l.to_string()).collect::<Vec<_>>());
        let x = signal(3.0, 1.5);
        run(&mut d, &mut rec, &x);
        let fin = d.finish(&mut rec).unwrap();
        let language = fin
            .iter()
            .find_map(|s| match s {
                Said::Final { language, .. } => Some(language.clone()),
                _ => None,
            })
            .unwrap();
        Some((rec.requests, language, d.stats.language_forced))
    }

    #[test]
    fn no_language_chosen_keeps_the_models_guess() {
        let Some((requests, language, forced)) = dictate_in("Danish", &[]) else { return };
        assert!(requests.iter().all(|r| r.language.is_none()), "never forced");
        assert_eq!((language.as_str(), forced), ("Danish", 0));
    }

    #[test]
    fn one_language_chosen_is_forced_from_the_first_read() {
        let Some((requests, language, forced)) = dictate_in("Danish", &["English"]) else { return };
        assert!(!requests.is_empty());
        assert!(requests.iter().all(|r| r.language.as_deref() == Some("English")), "every read forced");
        assert_eq!((language.as_str(), forced), ("English", 0));
    }

    #[test]
    fn several_languages_keep_a_guess_among_them() {
        let Some((requests, language, forced)) = dictate_in("French", &["English", "French"]) else { return };
        assert!(requests.iter().all(|r| r.language.is_none()), "the guess was one of them: nothing forced");
        assert_eq!((language.as_str(), forced), ("French", 0));
    }

    #[test]
    fn several_languages_replace_a_guess_outside_them_by_the_first() {
        let Some((requests, language, forced)) = dictate_in("Danish", &["English", "French"]) else { return };
        // The first read guessed Danish: read again forced to English, and every read after it forced.
        assert_eq!(requests[0].language, None);
        assert!(requests[1..].iter().all(|r| r.language.as_deref() == Some("English")), "{requests:?}");
        assert_eq!((language.as_str(), forced), ("English", 1));
    }
}
