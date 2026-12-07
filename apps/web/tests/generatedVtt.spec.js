// Copyright (C) 2017-2026 Smart code 203358507

// The AI subtitle track the renderer shows, serialized. Its timing is the
// layout's (subtitleLayout.spec.js); this is the document only.

const { toVtt } = require('../src/routes/Player/generatedVtt');

describe('toVtt', () => {
    it('writes each cue as laid out, two lines as two lines', () => {
        const vtt = toVtt([
            { startMs: 1000, endMs: 4960, text: 'Captain Waygoleon was a perfect example\nof the kind of person' },
            { startMs: 3600000, endMs: 3602000, text: 'An hour in.' },
        ]);
        expect(vtt).toBe([
            'WEBVTT',
            '',
            '00:00:01.000 --> 00:00:04.960',
            'Captain Waygoleon was a perfect example',
            'of the kind of person',
            '',
            '01:00:00.000 --> 01:00:02.000',
            'An hour in.',
            '',
        ].join('\n'));
    });

    it('keeps recognized text from being read as markup', () => {
        const vtt = toVtt([{ startMs: 0, endMs: 1000, text: 'Tom & Jerry <3 --> go' }]);
        expect(vtt).toContain('Tom &amp; Jerry &lt;3 --&gt; go');
    });

    it('is an empty track with nothing heard', () => {
        expect(toVtt([])).toBe('WEBVTT\n');
    });
});
