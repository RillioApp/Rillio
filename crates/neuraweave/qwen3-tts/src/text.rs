//! Text to talker input ids: the Qwen2 BPE tokenizer over the reference's chat template.

use std::path::Path;

use anyhow::{Result, anyhow};
use tokenizers::Tokenizer;

pub struct TextTokenizer(Tokenizer);

impl TextTokenizer {
    pub fn load(path: &Path) -> Result<Self> {
        Tokenizer::from_file(path)
            .map(Self)
            .map_err(|e| anyhow!("loading {}: {e}", path.display()))
    }

    /// Ids of `<|im_start|>assistant\n{text}<|im_end|>\n<|im_start|>assistant\n`
    /// (Qwen3TTSModel._build_assistant_text).
    pub fn encode(&self, text: &str) -> Result<Vec<u32>> {
        let prompt = format!("<|im_start|>assistant\n{text}<|im_end|>\n<|im_start|>assistant\n");
        let encoding = self
            .0
            .encode(prompt, false)
            .map_err(|e| anyhow!("tokenizing: {e}"))?;
        Ok(encoding.get_ids().to_vec())
    }

    /// Ids of `<|im_start|>user\n{context}<|im_end|>\n`: the reading context's text as one chat turn, where the
    /// reference takes its instruction (Qwen3TTSModel._build_instruct_text), embedded with no codec row added
    /// (qwen3-tts-gpu context.rs). `context` is the turns' text alone: no instruction is written around it.
    pub fn encode_context(&self, context: &str) -> Result<Vec<u32>> {
        let prompt = format!("<|im_start|>user\n{context}<|im_end|>\n");
        let encoding = self
            .0
            .encode(prompt, false)
            .map_err(|e| anyhow!("tokenizing: {e}"))?;
        Ok(encoding.get_ids().to_vec())
    }
}

/// `text` with every chat-template token form (`<|...|>`, Qwen's special tokens: <|im_start|>, <|im_end|>, ...)
/// taken out: the tokenizer reads them as template tokens even inside a reply's words, which would let a reply's text
/// (or a context turn's) end the prompt the engine is given.
pub fn without_template_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("<|") {
        out.push_str(&rest[..at]);
        match rest[at + 2..].find("|>") {
            Some(end) => rest = &rest[at + 2 + end + 2..],
            None => {
                out.push_str(&rest[at..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}