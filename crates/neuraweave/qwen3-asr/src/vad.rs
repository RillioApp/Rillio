//! Voice activity for a live microphone: a per-frame speech decision and the segmenter that turns
//! those decisions into speech regions (what the recognizer is run on).
//!
//! Why regions: Qwen3-ASR has no timestamps and invents short words on silence and noise when it is
//! fed them (Rillio's recognizer gate, 2026-09-24: its remaining invented lines were "はい", "鍵"),
//! and its cost grows with the audio it re-reads. A region starts at speech (with a pre-roll so the
//! first phoneme is kept), ends after a pause, and is cut at its quietest point when it runs long.
//!
//! The detector here is energy against an adaptive noise floor: no model, no download, ~1 µs a
//! frame. It is the [`Detector`] trait's first implementation; a learned detector (Silero, as
//! Rillio ships) goes behind the same trait when a noisy room needs it (architecture.md, open).

/// 20 ms at 16 kHz.
pub const FRAME: usize = 320;

/// Speech or not, one FRAME at a time.
pub trait Detector {
    fn is_speech(&mut self, frame: &[f32]) -> bool;
}

/// Speech = a frame at least `margin_db` over the noise floor and over an absolute gate. The floor
/// follows the quietest recent frames: it drops at once to a quieter frame and rises slowly
/// (`rise_db_per_s`), so a long stretch of speech does not lift it into the speech level.
#[derive(Debug, Clone)]
pub struct EnergyDetector {
    pub margin_db: f32,
    pub gate_dbfs: f32,
    pub rise_db_per_s: f32,
    floor_db: f32,
}

impl Default for EnergyDetector {
    fn default() -> Self {
        Self {
            margin_db: 10.0,
            gate_dbfs: -50.0,
            rise_db_per_s: 3.0,
            floor_db: -70.0,
        }
    }
}

pub fn frame_dbfs(frame: &[f32]) -> f32 {
    let ms = frame.iter().map(|v| v * v).sum::<f32>() / frame.len().max(1) as f32;
    10.0 * (ms + 1e-12).log10()
}

/// The width, in dB, of the soft edge of [`EnergyDetector::speech_prob`]: a frame at the threshold is 0.5, one
/// SOFT_DB over it ~0.73, 3·SOFT_DB over ~0.95. Wide enough that breathing, a trailing-off word or room noise near the
/// threshold read as UNSURE (0.2 to 0.8) rather than flipping between 0 and 1.
pub const SOFT_DB: f32 = 3.0;

impl EnergyDetector {
    /// How sure the frame is speech, 0 to 1: the hard decision's own threshold (the floor + margin, and the absolute
    /// gate) with a logistic edge SOFT_DB wide. Moves the floor as [`Detector::is_speech`] does (call one or the other
    /// per frame, never both).
    pub fn speech_prob(&mut self, frame: &[f32]) -> f32 {
        let db = frame_dbfs(frame);
        let over = (db - (self.floor_db + self.margin_db)).min(db - self.gate_dbfs);
        self.follow(db);
        1.0 / (1.0 + (-over / SOFT_DB).exp())
    }

    fn follow(&mut self, db: f32) {
        let rise = self.rise_db_per_s * FRAME as f32 / 16_000.0;
        self.floor_db = if db < self.floor_db {
            db
        } else {
            (self.floor_db + rise).min(db)
        };
    }
}

impl Detector for EnergyDetector {
    fn is_speech(&mut self, frame: &[f32]) -> bool {
        let db = frame_dbfs(frame);
        let speech = db > self.gate_dbfs && db > self.floor_db + self.margin_db;
        self.follow(db);
        speech
    }
}

/// How regions are cut, in frames of 20 ms.
#[derive(Debug, Clone, Copy)]
pub struct SegmentConfig {
    /// Speech frames in a row that open a region (filters clicks).
    pub start_frames: usize,
    /// Non-speech frames in a row that close it (a dictation pause).
    pub end_frames: usize,
    /// Frames kept before the opening frames.
    pub pre_roll: usize,
    /// A region with fewer speech frames is dropped (a cough, a key).
    pub min_speech: usize,
    /// A region this long is cut at its quietest 100 ms in the last `cut_search` frames.
    pub max_frames: usize,
    pub cut_search: usize,
}

impl Default for SegmentConfig {
    fn default() -> Self {
        Self {
            start_frames: 3,  // 60 ms
            end_frames: 35,   // 700 ms
            pre_roll: 15,     // 300 ms
            min_speech: 12,   // 240 ms (Rillio: regions under 250 ms dropped)
            max_frames: 1000, // 20 s
            cut_search: 250,  // the last 5 s
        }
    }
}

/// What the segmenter says after a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// Nothing changed.
    Idle,
    /// A region opened; it starts `pre` frames before this one (pre-roll + the opening frames).
    Open { start_frame: usize },
    /// The region closed (a pause, or the stream's end): frames [start, end).
    Close {
        start_frame: usize,
        end_frame: usize,
        speech_frames: usize,
    },
    /// The region was cut where it was quietest: [start, cut) is done, a new region runs from cut.
    Cut {
        start_frame: usize,
        cut_frame: usize,
        speech_frames: usize,
    },
    /// The region held too little speech and was dropped.
    Drop { start_frame: usize },
}

pub struct Segmenter {
    pub cfg: SegmentConfig,
    frame: usize,
    run_speech: usize,
    run_silence: usize,
    open: Option<usize>,
    speech_in_region: usize,
    /// dBFS of every frame of the open region (for the cut), from `open`.
    levels: Vec<f32>,
}

impl Segmenter {
    pub fn new(cfg: SegmentConfig) -> Self {
        Self {
            cfg,
            frame: 0,
            run_speech: 0,
            run_silence: 0,
            open: None,
            speech_in_region: 0,
            levels: Vec::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// One frame's decision and level.
    pub fn push(&mut self, speech: bool, dbfs: f32) -> Segment {
        let f = self.frame;
        self.frame += 1;
        if speech {
            self.run_speech += 1;
            self.run_silence = 0;
        } else {
            self.run_silence += 1;
            self.run_speech = 0;
        }
        let Some(start) = self.open else {
            if self.run_speech >= self.cfg.start_frames {
                let start = (f + 1).saturating_sub(self.cfg.start_frames + self.cfg.pre_roll);
                self.open = Some(start);
                self.speech_in_region = self.run_speech;
                // Levels of the pre-roll are not known here; the cut never looks that far back.
                self.levels = vec![f32::MAX; f + 1 - start];
                self.levels[f - start] = dbfs;
                return Segment::Open { start_frame: start };
            }
            return Segment::Idle;
        };
        self.levels.push(dbfs);
        if speech {
            self.speech_in_region += 1;
        }
        if self.run_silence >= self.cfg.end_frames {
            return self.close(start, f + 1);
        }
        if f + 1 - start >= self.cfg.max_frames {
            let len = self.levels.len();
            let search_from = len.saturating_sub(self.cfg.cut_search).max(1);
            // Quietest 5-frame (100 ms) window; the cut is its middle frame.
            let win = 5;
            let mut best = (f32::MAX, len);
            for i in search_from..len.saturating_sub(win) {
                let s: f32 = self.levels[i..i + win].iter().sum();
                if s < best.0 {
                    best = (s, i + win / 2);
                }
            }
            let cut = start + best.1.min(len - 1);
            let speech = self.speech_in_region;
            self.levels.drain(..cut - start);
            self.open = Some(cut);
            self.speech_in_region = 0;
            return Segment::Cut {
                start_frame: start,
                cut_frame: cut,
                speech_frames: speech,
            };
        }
        Segment::Idle
    }

    fn close(&mut self, start: usize, end: usize) -> Segment {
        self.open = None;
        self.levels.clear();
        let speech = self.speech_in_region;
        if speech < self.cfg.min_speech {
            Segment::Drop { start_frame: start }
        } else {
            Segment::Close {
                start_frame: start,
                end_frame: end,
                speech_frames: speech,
            }
        }
    }

    /// The stream ended: closes an open region at the current frame.
    pub fn flush(&mut self) -> Segment {
        match self.open {
            Some(start) => self.close(start, self.frame),
            None => Segment::Idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, amp: f32) -> Vec<f32> {
        (0..frames * FRAME)
            .map(|i| amp * (i as f32 * 0.2).sin())
            .collect()
    }

    fn run(signal: &[f32], cfg: SegmentConfig) -> Vec<Segment> {
        let mut d = EnergyDetector::default();
        let mut s = Segmenter::new(cfg);
        let mut out = Vec::new();
        for fr in signal.chunks_exact(FRAME) {
            let e = s.push(d.is_speech(fr), frame_dbfs(fr));
            if e != Segment::Idle {
                out.push(e);
            }
        }
        let e = s.flush();
        if e != Segment::Idle {
            out.push(e);
        }
        out
    }

    #[test]
    fn speech_between_silences_is_one_region_with_pre_roll() {
        let mut x = tone(50, 0.0005); // quiet room
        x.extend(tone(100, 0.2)); // 2 s of "speech"
        x.extend(tone(60, 0.0005));
        let ev = run(&x, SegmentConfig::default());
        assert_eq!(ev.len(), 2, "{ev:?}");
        // Opens 3 frames into speech, starting pre_roll + 3 frames back: frame 50 - 15.
        assert_eq!(ev[0], Segment::Open { start_frame: 35 });
        match ev[1] {
            Segment::Close {
                start_frame,
                end_frame,
                ..
            } => {
                assert_eq!(start_frame, 35);
                assert_eq!(end_frame, 150 + 35);
            }
            ref other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_click_is_dropped() {
        let mut x = tone(50, 0.0005);
        x.extend(tone(5, 0.3));
        x.extend(tone(60, 0.0005));
        let ev = run(&x, SegmentConfig::default());
        assert!(matches!(ev.last(), Some(Segment::Drop { .. })), "{ev:?}");
    }

    #[test]
    fn a_long_region_is_cut_at_its_quietest_point() {
        let cfg = SegmentConfig {
            max_frames: 200,
            cut_search: 100,
            ..SegmentConfig::default()
        };
        let mut x = tone(20, 0.0005);
        x.extend(tone(140, 0.2));
        x.extend(tone(8, 0.02)); // a short dip, under the pause length
        x.extend(tone(200, 0.2));
        let ev = run(&x, cfg);
        let cut = ev.iter().find_map(|e| match e {
            Segment::Cut { cut_frame, .. } => Some(*cut_frame),
            _ => None,
        });
        let cut = cut.expect("a cut");
        assert!((160..168).contains(&cut), "cut at {cut}: {ev:?}");
    }

    #[test]
    fn silence_alone_opens_nothing() {
        let x = tone(500, 0.0005);
        assert!(run(&x, SegmentConfig::default()).is_empty());
    }
}
