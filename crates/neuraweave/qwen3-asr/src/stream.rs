//! Streaming transcription of microphone-sized chunks: the VAD cuts speech regions; inside an open
//! region the recognizer re-reads the region so far every `update_s` and the newest guess is a
//! PARTIAL; when the region closes it is decoded once more, whole and with no prefix (exactly what an
//! offline transcription of that region gives) and becomes FINAL.
//!
//! The partials follow the reference's own streaming (qwen_asr streaming_transcribe): the audio so
//! far is re-fed from the region's start, and after the first `unfixed_updates` updates the previous
//! output less its last `unfixed_tokens` tokens is handed in as the prefix, so a partial only decodes
//! its new tail. Regions are short (a pause ends them, 20 s at most), so re-reading stays cheap and
//! the mel's clip floor (mel.rs) is always the region's own.
//!
//! Input: 16 kHz mono f32 in any chunk size (the recorder slice resamples the device rate).

use anyhow::Result;

use crate::text::{AsrTokenizer, Parsed};
use crate::vad::{Detector, EnergyDetector, FRAME, Segment, SegmentConfig, Segmenter, frame_dbfs};
use crate::{Recognizer, Request, Stop, Transcript};

#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub segment: SegmentConfig,
    /// Seconds of new region audio between partial updates.
    pub update_s: f32,
    /// Seconds after a region opens before its first partial (the first words' latency).
    pub first_update_s: f32,
    /// Updates that start from scratch before the previous output is used as the prefix.
    pub unfixed_updates: usize,
    /// Tokens of the previous output re-decoded at every update (the boundary may change them).
    pub unfixed_tokens: usize,
    pub language: Option<String>,
    pub context: String,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            segment: SegmentConfig::default(),
            update_s: 1.0,
            first_update_s: 0.5,
            unfixed_updates: 2,
            unfixed_tokens: 5,
            language: None,
            context: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The open region's newest guess (replaces the previous partial of this region).
    Partial { region: usize, text: String },
    /// The region is done; its text never changes again.
    Final {
        region: usize,
        language: String,
        text: String,
        start_s: f32,
        end_s: f32,
        stop: Stop,
    },
}

pub struct Stream<D: Detector = EnergyDetector> {
    pub cfg: StreamConfig,
    detector: D,
    seg: Segmenter,
    /// Every sample since the stream began that a region may still need (from `base` on).
    audio: Vec<f32>,
    base: usize,
    /// Samples not yet a whole VAD frame.
    pending: Vec<f32>,
    region: Option<Open>,
    regions: usize,
    /// Samples seen.
    pub samples: usize,
    /// Wall seconds the last partial took (the cadence follows it).
    last_partial_s: f64,
}

struct Open {
    id: usize,
    start: usize,
    last_update: usize,
    updates: usize,
    raw: String,
}

/// Seconds a partial is allowed to cost per second of new audio before the cadence stretches: a
/// device slower than real time on partials (an integrated GPU on a long region) gets fewer of them
/// instead of a growing backlog, and the final is never queued behind stale partials.
pub const PARTIAL_DUTY: f64 = 0.8;

impl Stream<EnergyDetector> {
    pub fn new(cfg: StreamConfig) -> Self {
        Self::with_detector(cfg, EnergyDetector::default())
    }
}

impl<D: Detector> Stream<D> {
    pub fn with_detector(cfg: StreamConfig, detector: D) -> Self {
        Self {
            seg: Segmenter::new(cfg.segment),
            cfg,
            detector,
            audio: Vec::new(),
            base: 0,
            pending: Vec::new(),
            region: None,
            regions: 0,
            samples: 0,
            last_partial_s: 0.0,
        }
    }

    fn slice(&self, start: usize, end: usize) -> &[f32] {
        &self.audio[start - self.base..end - self.base]
    }

    /// Drops audio no region can need any more (before the pre-roll of a region not yet open).
    fn trim(&mut self) {
        let keep_from = match &self.region {
            Some(o) => o.start,
            None => self.samples.saturating_sub(
                (self.cfg.segment.pre_roll + self.cfg.segment.start_frames) * FRAME,
            ),
        };
        if keep_from > self.base {
            self.audio.drain(..keep_from - self.base);
            self.base = keep_from;
        }
    }

    fn request(&self, prefix: String) -> Request {
        Request {
            language: self.cfg.language.clone(),
            context: self.cfg.context.clone(),
            prefix,
            max_new_tokens: None,
        }
    }

    fn final_of(
        &mut self,
        rec: &mut dyn Recognizer,
        id: usize,
        start: usize,
        end: usize,
    ) -> Result<Option<Event>> {
        let wav = self.slice(start, end).to_vec();
        if wav.len() <= crate::mel::N_FFT {
            return Ok(None);
        }
        let t = rec.transcribe(&wav, &self.request(String::new()))?;
        Ok(Some(Event::Final {
            region: id,
            language: t.parsed.language,
            text: t.parsed.text,
            start_s: start as f32 / 16_000.0,
            end_s: end as f32 / 16_000.0,
            stop: t.stop,
        }))
    }

    /// The prefix of the next partial: the previous raw output less its last `unfixed_tokens`
    /// tokens, backing off further while the cut splits a character (the reference's U+FFFD check).
    fn prefix_of(tok: &AsrTokenizer, raw: &str, unfixed: usize) -> Result<String> {
        let ids = tok.encode(raw)?;
        let mut k = unfixed;
        loop {
            let end = ids.len().saturating_sub(k);
            if end == 0 {
                return Ok(String::new());
            }
            let p = tok.decode(&ids[..end])?;
            if !p.contains('\u{FFFD}') {
                return Ok(p);
            }
            k += 1;
        }
    }

    fn partial(&mut self, rec: &mut dyn Recognizer) -> Result<Option<Event>> {
        let Some(o) = &self.region else {
            return Ok(None);
        };
        let (start, updates, raw, id) = (o.start, o.updates, o.raw.clone(), o.id);
        let wav = self.slice(start, self.samples).to_vec();
        if wav.len() <= crate::mel::N_FFT {
            return Ok(None);
        }
        let prefix = if updates < self.cfg.unfixed_updates {
            String::new()
        } else {
            Self::prefix_of(rec.tokenizer(), &raw, self.cfg.unfixed_tokens)?
        };
        let started = std::time::Instant::now();
        let t: Transcript = rec.transcribe(&wav, &self.request(prefix.clone()))?;
        self.last_partial_s = started.elapsed().as_secs_f64();
        let o = self.region.as_mut().unwrap();
        o.raw = prefix + &t.raw;
        o.updates += 1;
        o.last_update = self.samples;
        let text = t.parsed.text;
        Ok(Some(Event::Partial { region: id, text }))
    }

    /// Feeds samples; returns what changed. A partial costs one recognizer call per `update_s` of
    /// region audio, a final one more.
    pub fn push(&mut self, rec: &mut dyn Recognizer, samples: &[f32]) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        self.pending.extend_from_slice(samples);
        let whole = self.pending.len() / FRAME * FRAME;
        let frames: Vec<f32> = self.pending.drain(..whole).collect();
        for fr in frames.chunks_exact(FRAME) {
            self.audio.extend_from_slice(fr);
            self.samples += FRAME;
            let speech = self.detector.is_speech(fr);
            match self.seg.push(speech, frame_dbfs(fr)) {
                Segment::Idle => {}
                Segment::Open { start_frame } => {
                    self.region = Some(Open {
                        id: self.regions,
                        start: start_frame * FRAME,
                        last_update: self.samples,
                        updates: 0,
                        raw: String::new(),
                    });
                    self.regions += 1;
                }
                Segment::Close {
                    start_frame,
                    end_frame,
                    ..
                } => {
                    let id = self.region.take().map_or(self.regions, |o| o.id);
                    events.extend(self.final_of(
                        rec,
                        id,
                        start_frame * FRAME,
                        end_frame * FRAME,
                    )?);
                }
                Segment::Cut {
                    start_frame,
                    cut_frame,
                    ..
                } => {
                    let id = self.region.as_ref().map_or(self.regions, |o| o.id);
                    events.extend(self.final_of(
                        rec,
                        id,
                        start_frame * FRAME,
                        cut_frame * FRAME,
                    )?);
                    self.region = Some(Open {
                        id: self.regions,
                        start: cut_frame * FRAME,
                        last_update: self.samples,
                        updates: 0,
                        raw: String::new(),
                    });
                    self.regions += 1;
                }
                Segment::Drop { .. } => {
                    self.region = None;
                }
            }
            self.trim();
        }
        let due = self.region.as_ref().is_some_and(|o| {
            let base = if o.updates == 0 {
                self.cfg.first_update_s
            } else {
                self.cfg.update_s
            };
            let every = (base as f64).max(self.last_partial_s / PARTIAL_DUTY);
            (self.samples - o.last_update) as f64 >= every * 16_000.0
        });
        if due {
            events.extend(self.partial(rec)?);
        }
        Ok(events)
    }

    /// The stream ended (the person pressed stop): the open region becomes final.
    pub fn finish(&mut self, rec: &mut dyn Recognizer) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        if let Segment::Close {
            start_frame,
            end_frame,
            ..
        } = self.seg.flush()
        {
            let id = self.region.take().map_or(self.regions, |o| o.id);
            events.extend(self.final_of(rec, id, start_frame * FRAME, end_frame * FRAME)?);
        }
        self.region = None;
        Ok(events)
    }
}

/// The text of a stream's finals, joined as the reference joins chunks (no separator: the model's
/// own spacing and punctuation), with a space between English-style regions.
pub fn join_finals(events: &[Event]) -> Parsed {
    let mut text = String::new();
    let mut language = String::new();
    for e in events {
        if let Event::Final {
            text: t,
            language: l,
            ..
        } = e
        {
            if t.is_empty() {
                continue;
            }
            let needs_space = text
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_punctuation() || c.is_ascii_alphanumeric())
                && t.chars().next().is_some_and(|c| c.is_ascii());
            if needs_space {
                text.push(' ');
            }
            text.push_str(t);
            if language.is_empty() {
                language = l.clone();
            }
        }
    }
    Parsed { language, text }
}
