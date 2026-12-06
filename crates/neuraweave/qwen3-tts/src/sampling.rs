//! Token choice for the talker and the code predictor: the reference's logits processors, in its
//! order (repetition penalty, suppressed tokens, minimum length; then temperature, top-k, top-p).

use crate::nn::argmax;

/// How one network samples its next token (an `Option<Sampling>` of None is greedy).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    pub temperature: f32,
    pub top_k: usize,
    pub top_p: f32,
}

/// The shipped generation_config.json values (talker and predictor share them).
pub const SHIPPED: Sampling = Sampling {
    temperature: 0.9,
    top_k: 50,
    top_p: 1.0,
};
/// The talker's shipped repetition penalty (the predictor has none).
pub const SHIPPED_REPETITION_PENALTY: f32 = 1.05;
/// Talker steps during which end-of-speech is refused (the reference's min_new_tokens).
pub const MIN_TALKER_TOKENS: usize = 2;

/// A small deterministic generator (SplitMix64): a seed gives the same draws on every device, so a
/// run repeats exactly on one device; across devices the logits differ by float noise, which can flip
/// a draw (measured 2026-11-18: ja identical on CPU and CUDA, en diverging mid-utterance).
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Repetition penalty over the distinct tokens seen so far (HF RepetitionPenaltyLogitsProcessor).
pub fn penalize_repeats(logits: &mut [f32], seen: &[u32], penalty: f32) {
    if penalty == 1.0 {
        return;
    }
    let mut done = vec![false; logits.len()];
    for &t in seen {
        let i = t as usize;
        if done[i] {
            continue;
        }
        done[i] = true;
        logits[i] = if logits[i] < 0.0 {
            logits[i] * penalty
        } else {
            logits[i] / penalty
        };
    }
}

/// Picks a token: greedy without `sampling`, else temperature, top-k, top-p and one draw.
pub fn choose(logits: &[f32], sampling: Option<Sampling>, rng: &mut Rng) -> u32 {
    let Some(s) = sampling else {
        return argmax(logits);
    };
    let mut order: Vec<usize> = (0..logits.len())
        .filter(|&i| logits[i].is_finite())
        .collect();
    order.sort_by(|&a, &b| logits[b].total_cmp(&logits[a]));
    order.truncate(s.top_k.max(1));
    let top = logits[order[0]] / s.temperature;
    let mut probs: Vec<f32> = order
        .iter()
        .map(|&i| (logits[i] / s.temperature - top).exp())
        .collect();
    let total: f32 = probs.iter().sum();
    probs.iter_mut().for_each(|p| *p /= total);
    if s.top_p < 1.0 {
        let mut mass = 0.0;
        let keep = probs.iter().position(|p| {
            mass += p;
            mass >= s.top_p
        });
        let keep = keep.map_or(probs.len(), |k| k + 1);
        probs.truncate(keep);
        order.truncate(keep);
        let total: f32 = probs.iter().sum();
        probs.iter_mut().for_each(|p| *p /= total);
    }
    let mut draw = rng.next_f32();
    for (p, &i) in probs.iter().zip(&order) {
        draw -= p;
        if draw <= 0.0 {
            return i as u32;
        }
    }
    order[order.len() - 1] as u32
}
