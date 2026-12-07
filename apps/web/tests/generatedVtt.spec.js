// Copyright (C) 2017-2026 Smart code 203358507

// The AI subtitle track the renderer shows. Review 0.1.55 round 2 P3-1: the
// web re-floored every cue to 300 ms without the shell's cap at the next
// line's start, so lines under 300 ms apart overlapped again.

const { toVtt, SHORTEST_CUE_MS, CUE_GAP_MS } = require('../src/routes/Player/generatedVtt');

const cues = (vtt) => [...vtt.matchAll(/(\d+):(\d+):(\d+)\.(\d+) --> (\d+):(\d+):(\d+)\.(\d+)/g)].map((m) => {
    const ms = (h, mi, s, f) => ((Number(h) * 60 + Number(mi)) * 60 + Number(s)) * 1000 + Number(f);
    return [ms(m[1], m[2], m[3], m[4]), ms(m[5], m[6], m[7], m[8])];
});

describe('toVtt', () => {
    it('never shows a line past the next one\'s start', () => {
        // A 1 s region with four short sentences, as the shell sends them
        // (its readable() already capped each at the next start).
        const segments = [
            { startMs: 0, endMs: 250, text: 'Eh.' },
            { startMs: 250, endMs: 500, text: 'Oh.' },
            { startMs: 500, endMs: 750, text: 'Ah.' },
            { startMs: 750, endMs: 1950, text: 'Fine.' },
        ];
        const out = cues(toVtt(segments));
        expect(out.map(([start]) => start)).toEqual([0, 250, 500, 750]);
        for (let i = 0; i + 1 < out.length; i += 1) {
            expect(out[i][1]).toBeLessThanOrEqual(out[i + 1][0]);
            expect(out[i][1]).toBeGreaterThan(out[i][0]);
        }
        expect(out[3]).toEqual([750, 1950]);
    });

    it('holds a short line for the floor and stops a held line short of the next', () => {
        const out = cues(toVtt([
            { startMs: 5000, endMs: 5100, text: 'Next chunk.' },
            { startMs: 1000, endMs: 9000, text: 'Held into the next chunk.' },
            { startMs: 20000, endMs: 20050, text: 'Alone.' },
            { startMs: 30000, endMs: 30100, text: 'Close.' },
            { startMs: 30330, endMs: 31000, text: 'After.' },
        ]));
        expect(out[0]).toEqual([1000, 5000 - CUE_GAP_MS]);
        expect(out[1]).toEqual([5000, 5000 + SHORTEST_CUE_MS]);
        expect(out[2]).toEqual([20000, 20000 + SHORTEST_CUE_MS]);
        // The floor wins over the gap, never over the next start.
        expect(out[3]).toEqual([30000, 30000 + SHORTEST_CUE_MS]);
    });

    it('is an empty track with nothing heard', () => {
        expect(toVtt([])).toBe('WEBVTT\n');
    });
});
