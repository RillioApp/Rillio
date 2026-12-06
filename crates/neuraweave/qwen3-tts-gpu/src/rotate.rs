//! A rotation of the residual stream folded into the weights before quantising (QuaRot /
//! SpinQuant's R1, here a randomised Hadamard Q = D H / sqrt(n), D random signs).
//!
//! The function is unchanged in exact arithmetic: with x' = x Q every RMSNorm without its gain
//! commutes (|xQ| = |x|), so each norm's gain is folded into the linears it feeds (W <- W diag(g),
//! the norm's gain set to 1); a linear reading the stream takes W <- W Q (each row rotated), one
//! writing it W <- Q^T W (each column rotated, its bias b <- b Q), embeddings E <- E Q. The q/k head
//! norms act on q and k, which do not change. One place does not fold: the talker's NORMED last
//! hidden h = rmsnorm(x) * g is both the codec head's input (g folds into the head) and the code
//! predictor's first input row, which enters the predictor's residual stream WITH g. The
//! talker and the predictor must share Q (they share the codec embedding and the 15 predictor
//! embeddings, which both streams add), so the predictor gets h through one extra 1024 x 1024
//! matrix, M = Q^T diag(g) Q, applied once per frame (`handoff`).

use anyhow::Result;
use safetensors::SafeTensors;

use crate::gpu::tensor_f32;

pub const N: usize = 1024;

#[derive(Clone)]
pub struct Rot {
    signs: Vec<f32>,
}

impl Rot {
    pub fn new(seed: u64) -> Self {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let signs = (0..N)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                if x & 1 == 0 { 1.0 } else { -1.0 }
            })
            .collect();
        Self { signs }
    }

    /// v <- v Q for a row vector of length N.
    pub fn row(&self, v: &mut [f32]) {
        let mut a: Vec<f64> = v
            .iter()
            .zip(&self.signs)
            .map(|(&x, &s)| (x * s) as f64)
            .collect();
        let mut h = 1;
        while h < N {
            for i in (0..N).step_by(2 * h) {
                for j in i..i + h {
                    let (p, q) = (a[j], a[j + h]);
                    a[j] = p + q;
                    a[j + h] = p - q;
                }
            }
            h *= 2;
        }
        let s = 1.0 / (N as f64).sqrt();
        for (o, x) in v.iter_mut().zip(a) {
            *o = (x * s) as f32;
        }
    }

    /// Every row of [n][N] rotated: a linear reading the stream.
    pub fn rows(&self, w: &mut [f32]) {
        for r in w.chunks_mut(N) {
            self.row(r);
        }
    }

    /// Every column of [N][k] rotated: a linear writing the stream.
    pub fn cols(&self, w: &mut [f32], k: usize) {
        let mut col = vec![0f32; N];
        for c in 0..k {
            for r in 0..N {
                col[r] = w[r * k + c];
            }
            self.row(&mut col);
            for r in 0..N {
                w[r * k + c] = col[r];
            }
        }
    }

    /// M = Q^T diag(g) Q as a linear [N][N] (symmetric).
    pub fn handoff(&self, g: &[f32]) -> Vec<f32> {
        // A = diag(g) Q: row i = g_i * (e_i Q); M = Q^T A, and M = M^T = A^T Q: rows of A^T rotated.
        let mut a = vec![0f32; N * N];
        for i in 0..N {
            let mut e = vec![0f32; N];
            e[i] = 1.0;
            self.row(&mut e);
            for j in 0..N {
                a[j * N + i] = g[i] * e[j]; // a stored transposed: a[j][i] = A[i][j]
            }
        }
        self.rows(&mut a);
        a
    }
}

/// The rotated values of checkpoint matrix `name` ([n][k] f32 from `st`), None for a tensor the
/// rotation does not touch.
pub fn rotated(st: &SafeTensors, name: &str, rot: &Rot) -> Result<Option<Vec<f32>>> {
    let t = st.tensor(name)?;
    let (n, k) = (t.shape()[0], t.shape().get(1).copied().unwrap_or(1));
    let mut v = tensor_f32(st, name)?;
    let gain = |g: &str| tensor_f32(st, g);
    let scale_rows = |v: &mut [f32], g: &[f32]| {
        for r in v.chunks_mut(k) {
            for (x, s) in r.iter_mut().zip(g) {
                *x *= s;
            }
        }
    };
    let layer = name.strip_suffix(".weight").and_then(|s| {
        s.rsplit_once(".self_attn.")
            .or_else(|| s.rsplit_once(".mlp."))
    });
    if let Some((prefix, part)) = layer {
        match part {
            "q_proj" | "k_proj" | "v_proj" => {
                scale_rows(&mut v, &gain(&format!("{prefix}.input_layernorm.weight"))?);
                rot.rows(&mut v);
            }
            "gate_proj" | "up_proj" => {
                scale_rows(
                    &mut v,
                    &gain(&format!("{prefix}.post_attention_layernorm.weight"))?,
                );
                rot.rows(&mut v);
            }
            "o_proj" | "down_proj" => rot.cols(&mut v, k),
            _ => return Ok(None),
        }
        return Ok(Some(v));
    }
    match name {
        "talker.codec_head.weight" => {
            scale_rows(&mut v, &gain("talker.model.norm.weight")?);
            rot.rows(&mut v);
        }
        n2 if n2.starts_with("talker.code_predictor.lm_head.") => {
            scale_rows(&mut v, &gain("talker.code_predictor.model.norm.weight")?);
            rot.rows(&mut v);
        }
        "talker.model.codec_embedding.weight" => rot.rows(&mut v),
        n2 if n2.starts_with("talker.code_predictor.model.codec_embedding.") => rot.rows(&mut v),
        "talker.text_projection.linear_fc2.weight" => rot.cols(&mut v, k),
        "talker.text_projection.linear_fc2.bias" => rot.row(&mut v),
        _ => return Ok(None),
    }
    let _ = n;
    Ok(Some(v))
}

/// A norm gain the rotation folds away (set to ones).
pub fn folded_norm(name: &str) -> bool {
    name.ends_with("input_layernorm.weight")
        || name.ends_with("post_attention_layernorm.weight")
        || name == "talker.model.norm.weight"
        || name == "talker.code_predictor.model.norm.weight"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q_is_orthogonal_and_handoff_is_q_t_g_q() {
        let r = Rot::new(7);
        let mut v: Vec<f32> = (0..N).map(|i| (i as f32 * 0.37).sin()).collect();
        let n0: f32 = v.iter().map(|x| x * x).sum();
        let orig = v.clone();
        r.row(&mut v);
        let n1: f32 = v.iter().map(|x| x * x).sum();
        assert!((n0 - n1).abs() / n0 < 1e-5);
        // (v Q) M == (v diag(g)) Q
        let g: Vec<f32> = (0..N).map(|i| 0.5 + (i % 7) as f32 * 0.1).collect();
        let m = r.handoff(&g);
        let lhs: Vec<f32> = (0..N)
            .map(|j| (0..N).map(|i| v[i] * m[j * N + i]).sum())
            .collect();
        let mut rhs: Vec<f32> = orig.iter().zip(&g).map(|(a, b)| a * b).collect();
        r.row(&mut rhs);
        let err = lhs
            .iter()
            .zip(&rhs)
            .fold(0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(err < 1e-4, "{err}");
    }
}
