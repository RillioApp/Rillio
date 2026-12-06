//! Any input rate to the model's 16 kHz: a windowed-sinc (Kaiser) band-limited resampler. The
//! microphone runs at 44.1 / 48 kHz and the test clips at 24 kHz; the reference resamples with
//! librosa (soxr), so outputs differ from it at the 1e-3 level: parity runs from the golden's own
//! 16 kHz samples, this is for live input and the WER set.

use std::f64::consts::PI;

/// Zero crossings of the sinc on each side, and the Kaiser beta (stopband ~ -80 dB).
const HALF_TAPS: usize = 32;
const BETA: f64 = 8.6;

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let y = x * x / 4.0;
    for k in 1..50 {
        term *= y / (k * k) as f64;
        sum += term;
        if term < 1e-12 * sum {
            break;
        }
    }
    sum
}

/// Resamples `x` from `from` Hz to `to` Hz (mono): a [`Resampler`] fed the whole clip.
pub fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    let mut r = Resampler::new(from, to);
    let mut out = r.push(x);
    out.extend(r.finish());
    out
}

/// The kernel tabulated over |d| <= half at this many points per input sample, read with linear
/// interpolation (exact evaluation costs a Bessel series per tap).
const RES: usize = 256;

/// The same resampler over a stream (the microphone's chunks): an output sample is made once every
/// input it reads has arrived, from exactly the inputs and weights the whole-clip call uses, so the
/// chunks' outputs joined equal [`resample`] of the chunks joined, sample for sample.
pub struct Resampler {
    ratio: f64,
    half: f64,
    table: Vec<f64>,
    /// The input not yet behind every future output's window, from absolute input index `base`.
    buf: Vec<f32>,
    base: usize,
    /// Input samples received, outputs made.
    received: usize,
    made: usize,
    /// The rates are equal: samples pass through.
    same: bool,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let ratio = to as f64 / from as f64;
        // Cut-off at the lower Nyquist, a little inside it.
        let cutoff = ratio.min(1.0) * 0.97;
        let half = HALF_TAPS as f64 / cutoff;
        let i0b = bessel_i0(BETA);
        let len = (half * RES as f64).ceil() as usize + 2;
        let table: Vec<f64> = if from == to {
            Vec::new()
        } else {
            (0..len)
                .map(|i| {
                    let d = i as f64 / RES as f64;
                    let u = (d / half).min(1.0);
                    let w = bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) / i0b;
                    let a = PI * d * cutoff;
                    let s = if a.abs() < 1e-12 { 1.0 } else { a.sin() / a };
                    cutoff * s * w
                })
                .collect()
        };
        Self {
            ratio,
            half,
            table,
            buf: Vec::new(),
            base: 0,
            received: 0,
            made: 0,
            same: from == to,
        }
    }

    fn kernel(&self, d: f64) -> f64 {
        let p = d.abs() * RES as f64;
        let i = p as usize;
        if i + 1 >= self.table.len() {
            return 0.0;
        }
        let f = p - i as f64;
        self.table[i] * (1.0 - f) + self.table[i + 1] * f
    }

    /// Output `j` over the inputs up to `last` (inclusive, absolute).
    fn sample(&self, j: usize, last: usize) -> f32 {
        let t = j as f64 / self.ratio;
        let lo = ((t - self.half).ceil().max(0.0)) as usize;
        let hi = ((t + self.half).floor() as usize).min(last);
        let (mut acc, mut norm) = (0.0, 0.0);
        for i in lo..=hi {
            let h = self.kernel(i as f64 - t);
            acc += h * self.buf[i - self.base] as f64;
            norm += h;
        }
        // Normalising by the kernel's own sum keeps the DC gain exactly 1, at the edges too.
        if norm.abs() > 1e-12 {
            (acc / norm) as f32
        } else {
            0.0
        }
    }

    /// Takes `x`; answers every output whose window is now whole.
    pub fn push(&mut self, x: &[f32]) -> Vec<f32> {
        if self.same {
            return x.to_vec();
        }
        self.buf.extend_from_slice(x);
        self.received += x.len();
        let mut out = Vec::new();
        if self.received == 0 {
            return out;
        }
        let last = self.received - 1;
        loop {
            let t = self.made as f64 / self.ratio;
            if (t + self.half).floor() as usize > last {
                break;
            }
            out.push(self.sample(self.made, last));
            self.made += 1;
        }
        // Inputs before the next output's window are never read again.
        let keep_from = ((self.made as f64 / self.ratio - self.half).ceil().max(0.0)) as usize;
        if keep_from > self.base {
            self.buf
                .drain(..(keep_from - self.base).min(self.buf.len()));
            self.base = keep_from;
        }
        out
    }

    /// The stream ended: the outputs the whole clip has left (their windows cut at its end).
    pub fn finish(&mut self) -> Vec<f32> {
        if self.same || self.received == 0 {
            return Vec::new();
        }
        let n_out = ((self.received as f64) * self.ratio).floor() as usize;
        let last = self.received - 1;
        let out = (self.made..n_out).map(|j| self.sample(j, last)).collect();
        self.made = n_out;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_survives_48k_to_16k() {
        let f = 440.0f32;
        let x: Vec<f32> = (0..48_000)
            .map(|i| (2.0 * std::f32::consts::PI * f * i as f32 / 48_000.0).sin())
            .collect();
        let y = resample(&x, 48_000, 16_000);
        assert_eq!(y.len(), 16_000);
        let err = (100..15_900)
            .map(|i| (y[i] - (2.0 * std::f32::consts::PI * f * i as f32 / 16_000.0).sin()).abs())
            .fold(0f32, f32::max);
        assert!(err < 2e-3, "{err}");
    }

    /// A stream cut into uneven chunks gives the whole clip's samples exactly (the microphone's path).
    #[test]
    fn the_stream_equals_the_whole_clip() {
        let x: Vec<f32> = (0..20_000)
            .map(|i| ((i as f32) * 0.013).sin() * 0.5 + ((i * 7919) % 97) as f32 * 1e-3)
            .collect();
        for (from, to) in [
            (48_000, 16_000),
            (44_100, 16_000),
            (16_000, 16_000),
            (24_000, 16_000),
        ] {
            let whole = resample(&x, from, to);
            let mut r = Resampler::new(from, to);
            let mut streamed = Vec::new();
            let mut at = 0;
            for (k, n) in [1usize, 441, 480, 7, 2048, 960].iter().cycle().enumerate() {
                if at >= x.len() {
                    break;
                }
                let end = (at + n + k % 3).min(x.len());
                streamed.extend(r.push(&x[at..end]));
                at = end;
            }
            streamed.extend(r.finish());
            assert_eq!(streamed, whole, "{from} -> {to}");
        }
    }

    #[test]
    fn content_above_the_new_nyquist_is_removed() {
        // 10 kHz at 48 kHz is above 16 kHz's 8 kHz Nyquist: it must not alias into the output.
        let x: Vec<f32> = (0..48_000)
            .map(|i| (2.0 * std::f32::consts::PI * 10_000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let y = resample(&x, 48_000, 16_000);
        let rms = (y[200..15_800].iter().map(|v| v * v).sum::<f32>() / 15_600.0).sqrt();
        assert!(rms < 1e-3, "{rms}");
    }
}
