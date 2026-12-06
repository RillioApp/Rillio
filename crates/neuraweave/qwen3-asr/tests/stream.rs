//! The streaming layer against a scripted recognizer (no model): regions, partials, finals.
//! Needs the exported tokenizer (E:\ml-tools\batch42\stt\tokenizer); skipped when absent.

use std::path::Path;

use anyhow::Result;
use qwen3_asr::stream::{Event, Stream, StreamConfig};
use qwen3_asr::text::{AsrTokenizer, parse_output};
use qwen3_asr::{Recognizer, Request, Stop, Timing, Transcript};

const TOKENIZER: &str = r"E:\ml-tools\batch42\stt\tokenizer\tokenizer.json";

/// Hears one word per 0.25 s of audio; records every call.
struct Scripted {
    tok: AsrTokenizer,
    calls: Vec<(usize, String)>,
}

impl Recognizer for Scripted {
    fn transcribe(&mut self, wav: &[f32], r: &Request) -> Result<Transcript> {
        self.calls.push((wav.len(), r.prefix.clone()));
        let words = wav.len() / 4000;
        let full = format!(
            "language English<asr_text>{}",
            (0..words)
                .map(|i| format!("w{i}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        // The continuation after the prefix, as a real decode returns it.
        let raw = full.strip_prefix(&r.prefix).unwrap_or(&full).to_string();
        let parsed = parse_output(&format!("{}{raw}", r.prefix), None);
        Ok(Transcript {
            raw,
            parsed,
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

fn tone(seconds: f32, amp: f32) -> Vec<f32> {
    (0..(seconds * 16_000.0) as usize)
        .map(|i| amp * (i as f32 * 0.21).sin())
        .collect()
}

#[test]
fn a_burst_gives_partials_then_one_whole_final() {
    if !Path::new(TOKENIZER).exists() {
        eprintln!("SKIPPED: no tokenizer");
        return;
    }
    let mut rec = Scripted {
        tok: AsrTokenizer::load(Path::new(TOKENIZER), 151676).unwrap(),
        calls: vec![],
    };
    let mut audio = tone(1.0, 0.0005);
    audio.extend(tone(3.0, 0.2));
    audio.extend(tone(1.5, 0.0005));
    let mut s = Stream::new(StreamConfig::default());
    let mut events = vec![];
    for chunk in audio.chunks(1600) {
        events.extend(s.push(&mut rec, chunk).unwrap());
    }
    events.extend(s.finish(&mut rec).unwrap());
    let partials = events
        .iter()
        .filter(|e| matches!(e, Event::Partial { .. }))
        .count();
    let finals: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Final {
                start_s,
                end_s,
                text,
                ..
            } => Some((*start_s, *end_s, text.clone())),
            _ => None,
        })
        .collect();
    assert!(partials >= 2, "{events:?}");
    assert_eq!(finals.len(), 1, "{events:?}");
    let (start, end, text) = &finals[0];
    // The region covers the burst: opened with its pre-roll before 1.0 s, closed after its end.
    assert!(*start < 1.0 && *start > 0.5, "start {start}");
    assert!(*end > 4.0 && *end < 5.0, "end {end}");
    // The final is decoded whole, with no prefix, over exactly the region.
    let (len, prefix) = rec.calls.last().unwrap();
    assert!(prefix.is_empty());
    assert_eq!(*len, ((end - start) * 16_000.0).round() as usize);
    assert!(text.starts_with("w0 w1"), "{text}");
    // Partials after the first `unfixed_updates` carry a prefix (the previous output less 5 tokens).
    assert!(
        rec.calls.iter().any(|(_, p)| !p.is_empty()),
        "{:?}",
        rec.calls
    );
}

#[test]
fn silence_calls_nothing() {
    if !Path::new(TOKENIZER).exists() {
        eprintln!("SKIPPED: no tokenizer");
        return;
    }
    let mut rec = Scripted {
        tok: AsrTokenizer::load(Path::new(TOKENIZER), 151676).unwrap(),
        calls: vec![],
    };
    let mut s = Stream::new(StreamConfig::default());
    for chunk in tone(5.0, 0.0005).chunks(1600) {
        assert!(s.push(&mut rec, chunk).unwrap().is_empty());
    }
    assert!(s.finish(&mut rec).unwrap().is_empty());
    assert!(rec.calls.is_empty());
}
