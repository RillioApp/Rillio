//! The Whisper log-mel front end exactly as the reference feeds the model
//! (transformers `WhisperFeatureExtractor._torch_extract_fbank_features`, preprocessor_config.json):
//! 16 kHz mono, a periodic Hann window of 400, hop 160, centred frames with reflect padding, the
//! power spectrum through 128 Slaney mel filters (0-8 kHz), log10 clamped at 1e-10, the last frame
//! dropped, every value floored at (the clip's maximum - 8), then (x + 4) / 4.
//!
//! The floor depends on the whole clip's maximum, so a clip's features are a function of the clip:
//! a stream that grows re-derives them (see `stream.rs`).

pub const SAMPLE_RATE: usize = 16_000;
pub const N_FFT: usize = 400;
pub const HOP: usize = 160;
pub const N_MELS: usize = 128;
pub const BINS: usize = N_FFT / 2 + 1;

pub struct MelFrontEnd {
    window: Vec<f64>,
    /// DFT tables [bin][n] (cos, -sin) of the 400-point transform.
    cos: Vec<f64>,
    sin: Vec<f64>,
    /// Mel filters [mel][bin], Slaney scale and Slaney area normalisation.
    filters: Vec<f64>,
}

impl Default for MelFrontEnd {
    fn default() -> Self {
        Self::new()
    }
}

/// The Slaney mel scale (librosa / transformers `hertz_to_mel(mel_scale="slaney")`).
fn hz_to_mel(f: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let (min_log_hz, min_log_mel) = (1000.0, 15.0);
    let logstep = 27.0 / 6.4f64.ln();
    if f >= min_log_hz {
        min_log_mel + (f / min_log_hz).ln() * logstep
    } else {
        f / f_sp
    }
}

fn mel_to_hz(m: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let (min_log_hz, min_log_mel) = (1000.0, 15.0);
    let logstep = 6.4f64.ln() / 27.0;
    if m >= min_log_mel {
        min_log_hz * ((m - min_log_mel) * logstep).exp()
    } else {
        m * f_sp
    }
}

/// transformers.audio_utils.mel_filter_bank(201, 128, 0, 8000, 16000, norm="slaney", mel_scale="slaney"),
/// as [mel][bin].
pub fn mel_filters() -> Vec<f64> {
    let fft_freqs: Vec<f64> = (0..BINS)
        .map(|i| i as f64 * (SAMPLE_RATE as f64 / 2.0) / (BINS - 1) as f64)
        .collect();
    let (mmin, mmax) = (hz_to_mel(0.0), hz_to_mel(8000.0));
    let filter_freqs: Vec<f64> = (0..N_MELS + 2)
        .map(|i| mel_to_hz(mmin + (mmax - mmin) * i as f64 / (N_MELS + 1) as f64))
        .collect();
    let diff: Vec<f64> = filter_freqs.windows(2).map(|w| w[1] - w[0]).collect();
    let mut out = vec![0.0; N_MELS * BINS];
    for m in 0..N_MELS {
        let enorm = 2.0 / (filter_freqs[m + 2] - filter_freqs[m]);
        for (b, &f) in fft_freqs.iter().enumerate() {
            let down = -(filter_freqs[m] - f) / diff[m];
            let up = (filter_freqs[m + 2] - f) / diff[m + 1];
            out[m * BINS + b] = down.min(up).max(0.0) * enorm;
        }
    }
    out
}

impl MelFrontEnd {
    pub fn new() -> Self {
        let window = (0..N_FFT)
            .map(|n| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / N_FFT as f64).cos())
            .collect();
        let mut cos = vec![0.0; BINS * N_FFT];
        let mut sin = vec![0.0; BINS * N_FFT];
        for k in 0..BINS {
            for n in 0..N_FFT {
                // Index reduced mod N first: the angle stays small and exact.
                let a = 2.0 * std::f64::consts::PI * ((k * n) % N_FFT) as f64 / N_FFT as f64;
                cos[k * N_FFT + n] = a.cos();
                sin[k * N_FFT + n] = a.sin();
            }
        }
        Self {
            window,
            cos,
            sin,
            filters: mel_filters(),
        }
    }

    /// Frames the reference produces for `samples` input samples (the stft's 1 + n/hop, less the last).
    pub fn frames(samples: usize) -> usize {
        samples / HOP
    }

    /// log10 mel power [mel][frame] BEFORE the clip floor and the (x + 4) / 4 scaling, and its maximum.
    /// Needs more than N_FFT / 2 samples (the reflect pad).
    pub fn log_mel_raw(&self, wav: &[f32]) -> (Vec<f32>, usize, f32) {
        let n = wav.len();
        assert!(
            n > N_FFT / 2,
            "{n} samples: the reflect pad needs more than {}",
            N_FFT / 2
        );
        let frames = Self::frames(n);
        let (tm, _, max) = self.log_mel_range(wav, 0, frames);
        let mut out = vec![0f32; N_MELS * frames];
        for t in 0..frames {
            for m in 0..N_MELS {
                out[m * frames + t] = tm[t * N_MELS + m];
            }
        }
        (out, frames, max)
    }

    /// The model's input features [128][frames] for a whole clip.
    pub fn features(&self, wav: &[f32]) -> (Vec<f32>, usize) {
        let (mut v, frames, max) = self.log_mel_raw(wav);
        finish(&mut v, max);
        (v, frames)
    }
}

/// The raw log-mel of the last clip, so a clip that GROWS (a stream re-reading its region) computes
/// only its new frames. A frame depends on the 400 samples around it; it is reused when those lie in
/// the part of the new clip equal to the old one (and away from the old clip's reflected end).
/// Exact: a reused frame is the same arithmetic on the same samples.
#[derive(Default)]
pub struct MelCache {
    wav: Vec<f32>,
    /// Raw log-mel, time-major [frame][mel].
    raw: Vec<f32>,
    /// Frames reused by the last call (instrumentation).
    pub reused: usize,
}

impl MelFrontEnd {
    /// The model's features [128][frames] for `wav`, reusing `cache`'s frames where they hold.
    pub fn features_cached(&self, cache: &mut MelCache, wav: &[f32]) -> (Vec<f32>, usize) {
        let n = wav.len();
        assert!(
            n > N_FFT / 2,
            "{n} samples: the reflect pad needs more than {}",
            N_FFT / 2
        );
        let common = cache
            .wav
            .iter()
            .zip(wav)
            .take_while(|(a, b)| a.to_bits() == b.to_bits())
            .count();
        let frames = Self::frames(n);
        let old_frames = cache.raw.len() / N_MELS;
        // Frame t reads samples [t*HOP - 200, t*HOP + 200): reusable when that window ends inside the
        // common part (which is inside the old clip, so no reflection at its end was involved).
        let reuse = (0..old_frames.min(frames))
            .take_while(|&t| t * HOP + N_FFT / 2 <= common)
            .count();
        cache.raw.truncate(reuse * N_MELS);
        if reuse < frames {
            // Compute the missing frames from a slice that keeps their reflect context.
            let (fresh, _, _) = self.log_mel_range(wav, reuse, frames);
            cache.raw.extend(fresh);
        }
        cache.wav.clear();
        cache.wav.extend_from_slice(wav);
        cache.reused = reuse;
        let max = cache.raw.iter().copied().fold(f32::MIN, f32::max);
        let mut out = vec![0f32; N_MELS * frames];
        for t in 0..frames {
            for m in 0..N_MELS {
                out[m * frames + t] = cache.raw[t * N_MELS + m];
            }
        }
        finish(&mut out, max);
        (out, frames)
    }

    /// Raw log-mel of frames [from, to) of `wav`, time-major, and their maximum.
    fn log_mel_range(&self, wav: &[f32], from: usize, to: usize) -> (Vec<f32>, usize, f32) {
        let n = wav.len();
        let pad = N_FFT / 2;
        // Reflect padding (torch "reflect": the edge sample is not repeated).
        let at = |i: isize| -> f64 {
            let j = if i < 0 {
                -i
            } else if i as usize >= n {
                2 * (n as isize - 1) - i
            } else {
                i
            };
            wav[j as usize] as f64
        };
        let mut out = Vec::with_capacity((to - from) * N_MELS);
        let mut max = f32::MIN;
        let mut seg = vec![0.0f64; N_FFT];
        let mut power = vec![0.0f64; BINS];
        for t in from..to {
            let start = (t * HOP) as isize - pad as isize;
            for (i, s) in seg.iter_mut().enumerate() {
                *s = at(start + i as isize) * self.window[i];
            }
            self.frame_power(&seg, &mut power);
            for m in 0..N_MELS {
                let v = self.mel_of(&power, m);
                out.push(v);
                max = max.max(v);
            }
        }
        (out, to - from, max)
    }

    fn frame_power(&self, seg: &[f64], power: &mut [f64]) {
        for (k, p) in power.iter_mut().enumerate() {
            let (c, s) = (
                &self.cos[k * N_FFT..][..N_FFT],
                &self.sin[k * N_FFT..][..N_FFT],
            );
            let (mut re, mut im) = (0.0, 0.0);
            for i in 0..N_FFT {
                re += seg[i] * c[i];
                im += seg[i] * s[i];
            }
            // torch computes |stft|^2 in f32: round the power there so the log sees the same value.
            *p = ((re * re + im * im) as f32) as f64;
        }
    }

    fn mel_of(&self, power: &[f64], m: usize) -> f32 {
        let f = &self.filters[m * BINS..][..BINS];
        let e: f64 = f.iter().zip(power).map(|(a, b)| a * b).sum();
        (e as f32).max(1e-10).log10()
    }
}

/// The clip floor and scaling: max(x, max - 8), then (x + 4) / 4, in place.
pub fn finish(v: &mut [f32], max: f32) {
    let floor = max - 8.0;
    for x in v.iter_mut() {
        *x = (x.max(floor) + 4.0) / 4.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slaney_scale_round_trips() {
        for f in [0.0, 300.0, 999.0, 1000.0, 4000.0, 8000.0] {
            assert!((mel_to_hz(hz_to_mel(f)) - f).abs() < 1e-9, "{f}");
        }
    }

    #[test]
    fn filters_cover_the_band() {
        let f = mel_filters();
        // Every filter has weight somewhere, none below 0, the DC bin in none but the first.
        for m in 0..N_MELS {
            let row = &f[m * BINS..][..BINS];
            assert!(row.iter().all(|&v| v >= 0.0));
            assert!(row.iter().any(|&v| v > 0.0), "filter {m} empty");
        }
        assert_eq!(MelFrontEnd::frames(16_000), 100);
    }

    #[test]
    fn a_growing_clip_reuses_frames_and_equals_the_whole_computation() {
        let fe = MelFrontEnd::new();
        let wav: Vec<f32> = (0..40_000)
            .map(|i| ((i as f32 * 0.013).sin() * (i as f32 * 0.0007).cos()) * 0.3)
            .collect();
        let mut cache = MelCache::default();
        for end in [8_000, 8_001, 16_000, 24_321, 40_000] {
            let (a, fa) = fe.features_cached(&mut cache, &wav[..end]);
            let (b, fb) = fe.features(&wav[..end]);
            assert_eq!(fa, fb);
            assert!(
                a.iter().zip(&b).all(|(x, y)| x.to_bits() == y.to_bits()),
                "{end}"
            );
        }
        assert!(cache.reused > 100, "reused {}", cache.reused);
        // A different clip shares nothing.
        let other: Vec<f32> = wav.iter().map(|v| -v).collect();
        let (a, _) = fe.features_cached(&mut cache, &other[..16_000]);
        assert_eq!(cache.reused, 0);
        assert_eq!(a, fe.features(&other[..16_000]).0);
    }

    #[test]
    fn a_tone_peaks_in_its_band() {
        let fe = MelFrontEnd::new();
        let wav: Vec<f32> = (0..8000)
            .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 16_000.0).sin() * 0.5)
            .collect();
        let (v, frames) = fe.features(&wav);
        let t = frames / 2;
        let best = (0..N_MELS)
            .max_by(|&a, &b| v[a * frames + t].total_cmp(&v[b * frames + t]))
            .unwrap();
        // Filter m is centred on mel point m + 1 of 129 steps up to mel(8 kHz).
        let centre = hz_to_mel(1000.0) / (hz_to_mel(8000.0) / (N_MELS + 1) as f64);
        let expect = centre.round() as isize - 1;
        assert!((best as isize - expect).abs() <= 1, "{best} vs {expect}");
    }
}
