// Copyright (C) 2017-2026 Smart code 203358507

// The AI subtitle track as one WebVTT document (the renderer re-parses the
// whole thing per batch; a film is a few thousand lines, well inside what
// that costs). The shell times each chunk's lines readably (transcribe.rs
// `readable`); across chunk edges a held line may still reach into the next
// chunk's first line, so the shell's rule is applied again here over the
// whole track. SHORTEST_CUE_MS and CUE_GAP_MS mean what the constants of the
// same names in transcribe.rs mean.

/** The least a line is shown, when the next one starts right after it. */
const SHORTEST_CUE_MS = 300;
/** The gap left before the next line when a line is held into it. */
const CUE_GAP_MS = 80;

const vttTime = (ms) => {
    const total = Math.max(0, Math.round(ms));
    const h = Math.floor(total / 3600000);
    const m = Math.floor((total % 3600000) / 60000);
    const s = Math.floor((total % 60000) / 1000);
    const f = total % 1000;
    return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}.${String(f).padStart(3, '0')}`;
};

/**
 * Where a line ends on screen: at least SHORTEST_CUE_MS after its start,
 * CUE_GAP_MS short of the next line when held into it, and never past the
 * next line's start (two lines on screen at once read as one).
 * @param {{ startMs: number, endMs: number }} segment
 * @param {{ startMs: number } | undefined} next the line after it, if any
 * @returns {number}
 */
const cueEnd = (segment, next) => {
    const end = Math.max(segment.endMs, segment.startMs + SHORTEST_CUE_MS);
    if (!next || end <= next.startMs - CUE_GAP_MS) return end;
    return Math.min(next.startMs, Math.max(segment.startMs + SHORTEST_CUE_MS, next.startMs - CUE_GAP_MS));
};

/**
 * @param {Iterable<{ startMs: number, endMs: number, text: string }>} segments
 * @returns {string}
 */
const toVtt = (segments) => {
    const lines = ['WEBVTT', ''];
    const sorted = [...segments].sort((a, b) => a.startMs - b.startMs);
    sorted.forEach((segment, index) => {
        const end = cueEnd(segment, sorted[index + 1]);
        lines.push(`${vttTime(segment.startMs)} --> ${vttTime(end)}`, segment.text, '');
    });
    return lines.join('\n');
};

module.exports = { toVtt, SHORTEST_CUE_MS, CUE_GAP_MS };
