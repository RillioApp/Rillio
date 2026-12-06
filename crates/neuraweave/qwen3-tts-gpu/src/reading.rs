//! READING A REPLY IN ONE TAKE: one dual-track generation over a paragraph (engine.rs `streaming_text`), and the
//! sentence being spoken read off the generation itself.
//!
//! The text track runs ahead of the speech (one token every 80 ms frame; a reply is spoken at ~3.9 frames a token, so
//! the text is ~20-35 tokens ahead mid-paragraph), so the token being FED is not the word being SPOKEN. But the talker
//! knows where it is reading: on every dual-track take of the one-take probe, the key position its alignment head
//! (talker ALIGN_LAYER / ALIGN_HEAD) attends to most walks the text in step with the speech, a few tokens ahead of the
//! word being said (E:\ml-tools\batch49\int49-voice-stream\align: the most monotone of 448 heads, 95% of frames).
//! [`Splitter`] cuts the take's samples into its sentences with it: sentence k has been read once the head reaches the
//! next sentence's first token, and it ends in the longest pause from just before that frame to CUT_AFTER frames
//! after it (the head is early). Measured: every sentence clip of 14 takes held its own words, by our ASR.
//!
//! Samples are handed out as soon as they cannot belong to the next sentence: everything before the head's crossing
//! (less CUT_BEFORE frames) is the current sentence's at once; the frames after it wait until the cut is decided
//! (CUT_AFTER frames later: 2 s of speech, made in ~0.3 s on a discrete GPU). Every sample is handed out exactly once,
//! in order, under one sentence: the pieces put back together are the take.

use std::collections::VecDeque;

/// Samples of one codec frame (80 ms at 24 kHz).
pub const FRAME: usize = 1920;
/// A frame quieter than this (RMS, full scale 1) is pause.
pub const SILENCE_RMS: f32 = 0.01;
/// The cut's window around the head's crossing, in frames: CUT_BEFORE before it, CUT_AFTER after it (the probe's
/// aligncut.py: 15 before cut 2-5 words early, 2 before / 25 after put every word in its sentence).
pub const CUT_BEFORE: usize = 2;
pub const CUT_AFTER: usize = 25;
/// The head's reading is the median of its last MEDIAN_OF valid frames, never going back (a running maximum).
pub const MEDIAN_OF: usize = 5;

/// A run of samples of one sentence, in the take's order.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub sentence: usize,
    pub samples: Vec<f32>,
}

/// The take cut into its sentences as it streams, by the alignment head.
pub struct Splitter {
    /// Each sentence's end in the text's tokens (exclusive): sentence k is tokens [ends[k-1], ends[k]).
    ends: Vec<usize>,
    quiet: Vec<bool>,
    /// The head's reading per frame (a token index of the text).
    read: Vec<f32>,
    recent: VecDeque<f32>,
    now: f32,
    held: Vec<f32>,
    /// Samples handed out, and made.
    released: usize,
    total: usize,
    sentence: usize,
    /// The frame the current sentence starts at.
    start: usize,
    /// THE CUTS: the sample each sentence after the first starts at.
    pub cuts: Vec<usize>,
    tail: Vec<f32>,
}

impl Splitter {
    /// `ends`: each sentence's end in the take's text tokens (cumulative, the last = the text's tokens).
    pub fn new(ends: Vec<usize>) -> Self {
        Self { ends, quiet: Vec::new(), read: Vec::new(), recent: VecDeque::new(), now: 0.0, held: Vec::new(), released: 0, total: 0, sentence: 0, start: 0, cuts: Vec::new(), tail: Vec::new() }
    }

    /// The sentence the next sample handed out belongs to.
    pub fn sentence(&self) -> usize {
        self.sentence
    }

    /// Frames of the take since the current sentence began.
    pub fn frames_in_sentence(&self) -> usize {
        self.quiet.len().saturating_sub(self.start)
    }

    /// The next block of the take and the head's token for each of its frames (Engine::speak_aligned); the pieces that
    /// can be handed out now.
    pub fn push(&mut self, block: &[f32], aligned: &[i32]) -> Vec<Piece> {
        self.held.extend_from_slice(block);
        self.total += block.len();
        self.tail.extend_from_slice(block);
        let whole = self.tail.len() / FRAME;
        let last = *self.ends.last().unwrap_or(&0) as f32;
        for f in 0..whole {
            let w = &self.tail[f * FRAME..(f + 1) * FRAME];
            self.quiet.push((w.iter().map(|x| x * x).sum::<f32>() / FRAME as f32).sqrt() < SILENCE_RMS);
            // A reading counts only on the text fed so far (the head also rests on the prefill, the attention sink,
            // and on its own row): 0 <= token <= frames + 1, and within the text.
            let i = self.read.len();
            if let Some(&a) = aligned.get(f).or(aligned.last()) {
                let a = a as f32;
                if a >= 0.0 && a <= (i + 1) as f32 && a <= last {
                    self.recent.push_back(a);
                    if self.recent.len() > MEDIAN_OF {
                        self.recent.pop_front();
                    }
                    let mut v: Vec<f32> = self.recent.iter().copied().collect();
                    v.sort_by(f32::total_cmp);
                    self.now = self.now.max(v[v.len() / 2]);
                }
            }
            self.read.push(self.now);
        }
        self.tail.drain(..whole * FRAME);
        self.advance(false)
    }

    /// The end of the take: the cuts left decided on what exists, the rest handed out.
    pub fn finish(&mut self) -> Vec<Piece> {
        if !self.tail.is_empty() {
            let w = std::mem::take(&mut self.tail);
            self.quiet.push((w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32).sqrt() < SILENCE_RMS);
            self.read.push(self.now);
        }
        let mut out = self.advance(true);
        if self.total > self.released {
            out.push(self.release(self.total - self.released));
        }
        out
    }

    fn release(&mut self, n: usize) -> Piece {
        let samples: Vec<f32> = self.held.drain(..n).collect();
        self.released += n;
        Piece { sentence: self.sentence, samples }
    }

    fn advance(&mut self, finished: bool) -> Vec<Piece> {
        let mut out = Vec::new();
        while self.sentence + 1 < self.ends.len() {
            let made = self.quiet.len();
            let next = self.ends[self.sentence] as f32;
            let cross = (self.start..made).find(|&f| self.read[f] >= next);
            // What is surely this sentence's goes out now.
            let sure = match cross {
                Some(c) => c.saturating_sub(CUT_BEFORE).max(self.start),
                None => made.saturating_sub(CUT_BEFORE).max(self.start),
            };
            let sure = (sure * FRAME).min(self.total);
            if sure > self.released {
                out.push(self.release(sure - self.released));
            }
            let at = match cross {
                Some(c) if finished || made > c + CUT_AFTER => self.cut_at(c, made),
                // The take ended before the head reached the next sentence: what is left is this sentence's.
                None if finished => made,
                _ => break,
            };
            let cut = (at * FRAME).max(self.released).min(self.total);
            if cut > self.released {
                out.push(self.release(cut - self.released));
            }
            self.cuts.push(cut);
            self.sentence += 1;
            self.start = at.max(self.start);
        }
        // The last sentence: everything made is its.
        if self.sentence + 1 >= self.ends.len() && self.total > self.released {
            let n = self.total - self.released;
            out.push(self.release(n));
        }
        out
    }

    /// The frame to cut at for a crossing at `cross`: the middle of the longest pause in [cross - CUT_BEFORE, cross +
    /// CUT_AFTER] (the earliest of equal ones), else the crossing itself.
    fn cut_at(&self, cross: usize, made: usize) -> usize {
        let lo = cross.saturating_sub(CUT_BEFORE).max(self.start + 1);
        let hi = (cross + CUT_AFTER).min(made.saturating_sub(1));
        let (mut best, mut len) = (None, 0);
        let mut i = lo;
        while i <= hi {
            if self.quiet[i] {
                let a = i;
                while i < made && self.quiet[i] {
                    i += 1;
                }
                if i - a > len {
                    best = Some((a + i) / 2);
                    len = i - a;
                }
            } else {
                i += 1;
            }
        }
        best.unwrap_or(cross)
    }
}

/// One sentence of a take as it came out: its samples handed out, its frames (from the frame its cut falls in), and
/// whether it is WHOLE (the take went past it: not stopped, capped or rambling inside it): only a whole sentence is ever
/// context again (the feedback guard).
#[derive(Debug, Clone, Default)]
pub struct SentenceOut {
    pub samples: usize,
    pub codes: crate::context::Codes,
    pub whole: bool,
}

/// What a take made: its sentences IN ORDER, as many as it reached (a stopped or capped take reaches fewer than asked).
#[derive(Debug, Clone, Default)]
pub struct TakeReport {
    pub sentences: Vec<SentenceOut>,
    pub stopped: bool,
    /// The engine's guard or the talker's positions ended it, or one sentence ran past its own length guard (a ramble:
    /// the take is stopped there).
    pub capped: bool,
    pub first_audio_s: f64,
    pub total_s: f64,
    pub audio_s: f64,
    pub frames: usize,
}

/// THE TAKE: `sentences` (reading order, one language) read as ONE dual-track generation of their texts joined by
/// `join`, each piece handed to `on_piece(sentence index, samples)` as the Splitter releases it; `on_piece` answers
/// whether to go on (false stops at once). `context`: the reading context before it (the sentence read just before,
/// in-context: engine.rs gpu_prefill's dual-track form). GPU only (the dual-track text is).
#[allow(clippy::too_many_arguments)]
pub fn read_take(
    engine: &mut crate::engine::Engine,
    sentences: &[&str],
    join: &str,
    speaker: crate::engine::Speaker,
    language: &str,
    options: qwen3_tts::Options,
    first_frames: usize,
    chunk_frames: usize,
    context: Option<&crate::context::ReadingContext>,
    on_piece: &mut dyn FnMut(usize, &[f32]) -> bool,
) -> anyhow::Result<TakeReport> {
    // Each sentence's end in the take's tokens: the tokens of the text through it.
    let mut ends = Vec::with_capacity(sentences.len());
    for k in 1..=sentences.len() {
        ends.push(engine.text_tokens(&sentences[..k].join(join))?);
    }
    let own: Vec<usize> = std::iter::once(0).chain(ends.iter().copied()).collect::<Vec<_>>().windows(2).map(|w| w[1].saturating_sub(w[0])).collect();
    let text = sentences.join(join);
    let mut split = Splitter::new(ends);
    let mut outs = vec![SentenceOut::default(); sentences.len()];
    let mut reached = 0usize;
    let mut go = true;
    let mut rambled = false;
    let req = crate::engine::Request { text: &text, speaker, language, options, first_frames, chunk_frames, context, streaming_text: true };
    let mut hand = |pieces: Vec<Piece>, outs: &mut Vec<SentenceOut>, reached: &mut usize, go: &mut bool| {
        for p in pieces {
            if !*go {
                return;
            }
            outs[p.sentence].samples += p.samples.len();
            *reached = (*reached).max(p.sentence + 1);
            *go = on_piece(p.sentence, &p.samples);
        }
    };
    let r = engine.speak_aligned(&req, &mut |block, aligned| {
        let pieces = split.push(block, aligned);
        hand(pieces, &mut outs, &mut reached, &mut go);
        // THE LENGTH GUARD PER SENTENCE: one sentence past its own cap (engine frame_cap) is a ramble: stopped here.
        if go && split.frames_in_sentence() > crate::engine::frame_cap(own[split.sentence()]) {
            eprintln!("length guard: sentence {} of the take past {} frames", split.sentence(), crate::engine::frame_cap(own[split.sentence()]));
            rambled = true;
            go = false;
        }
        go
    })?;
    if go && !r.stopped {
        let pieces = split.finish();
        hand(pieces, &mut outs, &mut reached, &mut go);
    }
    let capped = r.capped || rambled;
    let stopped = (r.stopped || !go) && !rambled;
    let starts: Vec<usize> = std::iter::once(0).chain(split.cuts.iter().map(|c| c / FRAME)).collect();
    for (k, out) in outs.iter_mut().enumerate().take(reached) {
        let a = starts.get(k).copied().unwrap_or(r.codes.len()).min(r.codes.len());
        let b = starts.get(k + 1).copied().unwrap_or(r.codes.len()).min(r.codes.len());
        out.codes = r.codes[a..b.max(a)].to_vec();
        // Whole: the take went on past it (a later sentence began), or ended at its natural end with it the last.
        out.whole = !out.codes.is_empty() && if k + 1 < reached { true } else { !stopped && !capped && k + 1 == sentences.len() };
    }
    if capped && reached > 0 {
        outs[reached - 1].whole = false;
    }
    outs.truncate(reached);
    Ok(TakeReport { sentences: outs, stopped, capped, first_audio_s: r.first_audio_s, total_s: r.total_s, audio_s: r.audio_s, frames: r.frames })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A take of `parts` (speech frames, pause frames) at 0.1 speech / 0.001 pause, and a head reading `read` per frame.
    fn take(parts: &[(usize, usize)]) -> Vec<f32> {
        let mut v = Vec::new();
        for &(speech, pause) in parts {
            v.extend(std::iter::repeat_n(0.1f32, speech * FRAME));
            v.extend(std::iter::repeat_n(0.001f32, pause * FRAME));
        }
        v
    }

    /// A head that reads `tokens` evenly over `frames` frames, `ahead` frames early.
    fn head(frames: usize, tokens: usize, ahead: usize) -> Vec<i32> {
        (0..frames).map(|f| (((f + ahead) * tokens) / frames).min(tokens) as i32).collect()
    }

    fn run(ends: Vec<usize>, x: &[f32], a: &[i32], block_frames: usize) -> (Vec<Piece>, Vec<usize>) {
        let mut s = Splitter::new(ends);
        let mut out = Vec::new();
        for (b, al) in x.chunks(block_frames * FRAME).zip(a.chunks(block_frames)) {
            out.extend(s.push(b, al));
        }
        out.extend(s.finish());
        (out, s.cuts)
    }

    #[test]
    fn every_sample_goes_out_once_in_order_and_each_cut_is_in_the_sentences_pause() {
        // Three sentences of 10 tokens: speech with a comma inside, a long pause at each end; 100 frames in all.
        let x = take(&[(10, 2), (18, 6), (12, 2), (14, 6), (30, 0)]);
        let frames = x.len() / FRAME;
        // The head reads 30 tokens over the take, 3 frames early: it reaches token 10 at frame 30, 20 at frame 63.
        let a = head(frames, 30, 3);
        let (pieces, cuts) = run(vec![10, 20, 30], &x, &a, 12);
        let joined: Vec<f32> = pieces.iter().flat_map(|p| p.samples.iter().copied()).collect();
        assert_eq!(joined, x);
        assert!(pieces.windows(2).all(|w| w[0].sentence <= w[1].sentence));
        // Frames: speech 0-10, comma 10-12, 12-30, pause 30-36 | 36-48, comma 48-50, 50-64, pause 64-70 | 70-100.
        assert_eq!(cuts, vec![33 * FRAME, 67 * FRAME]);
    }

    #[test]
    fn the_head_on_the_prefill_or_ahead_of_the_text_fed_is_not_a_reading() {
        let x = take(&[(30, 6), (30, 0)]);
        let frames = x.len() / FRAME;
        let mut a = head(frames, 20, 2);
        // The attention sink (before the text) and a look at its own row past the text fed: ignored.
        a[3] = -7;
        a[4] = 60;
        a[5] = 19;
        let (_, cuts) = run(vec![10, 20], &x, &a, 4);
        assert_eq!(cuts, vec![33 * FRAME]);
    }

    #[test]
    fn the_first_sentence_goes_out_before_its_end_is_known() {
        let x = take(&[(60, 8), (60, 8)]);
        let mut s = Splitter::new(vec![8, 16]);
        let first = s.push(&x[..4 * FRAME], &[0, 0, 1, 1]);
        // The first four frames less the CUT_BEFORE held back: out at once, the first sentence's.
        assert_eq!(first.iter().map(|p| p.samples.len()).sum::<usize>(), (4 - CUT_BEFORE) * FRAME);
        assert!(first.iter().all(|p| p.sentence == 0));
    }

    #[test]
    fn no_pause_cuts_at_the_crossing_and_a_take_that_ends_early_gives_the_rest_to_its_sentence() {
        let x = take(&[(80, 0)]);
        let a = head(80, 10, 0);
        let (_, cuts) = run(vec![5, 10], &x, &a, 8);
        // The head reaches token 5 at frame 40; its median of 5 reads it two frames later.
        assert_eq!(cuts, vec![42 * FRAME]);
        // The head never reaches the second sentence: the first gets the take, the second nothing.
        let (pieces, cuts) = run(vec![5, 10], &x, &vec![2; 80], 8);
        assert_eq!(cuts, vec![x.len()]);
        assert!(pieces.iter().all(|p| p.sentence == 0));
    }
}
