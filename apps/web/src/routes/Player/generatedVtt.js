// Copyright (C) 2017-2026 Smart code 203358507

// The AI subtitle track as one WebVTT document (the renderer re-parses the
// whole thing per batch; a film is a few thousand cues, well inside what
// that costs). Serialization only: the cues and their timing are
// subtitleLayout.js's (layoutTrack), already in order and never
// overlapping; a cue's line break is a newline in its text.

const vttTime = (ms) => {
    const total = Math.max(0, Math.round(ms));
    const h = Math.floor(total / 3600000);
    const m = Math.floor((total % 3600000) / 60000);
    const s = Math.floor((total % 60000) / 1000);
    const f = total % 1000;
    return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}.${String(f).padStart(3, '0')}`;
};

// Recognized text is text, never markup: "<" would open a tag and "-->" or
// "&" would be read as WebVTT syntax.
const escapeText = (text) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');

/**
 * @param {Iterable<{ startMs: number, endMs: number, text: string }>} cues in order
 * @returns {string}
 */
const toVtt = (cues) => {
    const lines = ['WEBVTT', ''];
    for (const cue of cues) {
        lines.push(`${vttTime(cue.startMs)} --> ${vttTime(cue.endMs)}`, escapeText(cue.text), '');
    }
    return lines.join('\n');
};

module.exports = { toVtt };
