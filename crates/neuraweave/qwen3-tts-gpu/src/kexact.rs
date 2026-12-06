//! NEURAEDIT N2 EXACTNESS (this COPY only): teacher-forced comparison of the process's matvec kernel (NEURAWEAVE_MV)
//! against a reference made with another (qeval's `reference` run under NEURAWEAVE_MV=old), on ANY model directory
//! (the installed, quantised component model is the use site). Per pick qeval's own `pick`: KL(ref || this) of the
//! sampled distribution at temperature 1 (codebook 0 over the sampler's tokens, each predictor group over its 2048),
//! and argmax agreement; plus the largest absolute logit difference.

use std::path::Path;

use anyhow::Result;
use cubecl::Device;
use qwen3_tts::Voice;

use crate::kernels::LOG_VOCAB;
use crate::qeval::{forced_run, load_reference, pick};
use crate::talker::{CODEBOOKS, GpuTalker};

pub fn compare(device: &Device, model_dir: &Path, reference: &Path, out: &Path) -> Result<()> {
    let refs = load_reference(reference)?;
    let mut t = GpuTalker::load(device, model_dir)?;
    let (mut kl_t, mut kl_p, mut ag_t, mut ag_p, mut n_t, mut n_p) = (0f64, 0f64, 0usize, 0usize, 0usize, 0usize);
    let (mut max_t, mut max_p) = (0f64, 0f64);
    let mut cases = Vec::new();
    let mut maxdiff = 0f32;
    for r in &refs {
        let voice = Voice::resolve(&t.cfg, &r.speaker, &r.language)?;
        let (log, _) = forced_run(&mut t, &r.ids, &voice, &r.codes, false)?;
        let (mut ckt, mut ckp, mut cat, mut cap) = (0f64, 0f64, 0usize, 0usize);
        for f in 0..r.codes.len() {
            for g in 0..CODEBOOKS {
                let w = if g == 0 { t.shape.vocab } else { t.shape.pred_vocab };
                let o = (f * CODEBOOKS + g) * LOG_VOCAB;
                let (a, b) = (&r.log[o..o + w], &log[o..o + w]);
                maxdiff = a.iter().zip(b).fold(maxdiff, |m, (x, y)| m.max((x - y).abs()));
                let (kl, same, _, _) = pick(&t.shape, a, b, g == 0);
                if g == 0 {
                    kl_t += kl;
                    ckt += kl;
                    max_t = max_t.max(kl);
                    ag_t += same as usize;
                    cat += same as usize;
                    n_t += 1;
                } else {
                    kl_p += kl;
                    ckp += kl;
                    max_p = max_p.max(kl);
                    ag_p += same as usize;
                    cap += same as usize;
                    n_p += 1;
                }
            }
        }
        let fr = r.codes.len() as f64;
        cases.push(serde_json::json!({"name": r.name, "frames": r.codes.len(), "kl_talker": ckt / fr, "kl_pred": ckp / (fr * 15.0),
            "agree_talker": cat as f64 / fr, "agree_pred": cap as f64 / (fr * 15.0)}));
    }
    let v = serde_json::json!({
        "variant": std::env::var("NEURAWEAVE_MV").unwrap_or_else(|_| "old".into()),
        "model_dir": model_dir.display().to_string(), "reference": reference.display().to_string(),
        "kl_talker": kl_t / n_t as f64, "kl_pred": kl_p / n_p as f64, "kl_talker_max_pick": max_t, "kl_pred_max_pick": max_p,
        "agree_talker": ag_t as f64 / n_t as f64, "agree_pred": ag_p as f64 / n_p as f64,
        "picks_talker": n_t, "picks_pred": n_p, "max_abs_logit_diff": maxdiff, "cases": cases,
    });
    std::fs::write(out, serde_json::to_string_pretty(&v)?)?;
    println!("{v}");
    Ok(())
}
