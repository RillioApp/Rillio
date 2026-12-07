// Copyright (C) 2017-2026 Smart code 203358507

// The line lengths Settings offers for AI subtitles, and the one it shows
// for a stored length that is not among them (any length 32 to 50 is valid
// to the layout; an older build or a hand edit may have stored one). Review:
// the select showed no choice at all for such a value.

const { AI_SUBTITLES_LINE_LENGTHS, shownLineLength } = require('../src/routes/Settings/Player/aiSubtitlesLineLengths');
const { LINE_LENGTH, DEFAULT_LAYOUT } = require('../src/routes/Player/subtitleLayout');

describe('AI subtitle line lengths in Settings', () => {
    it('offers lengths inside the layout\'s range, the default among them', () => {
        for (const length of AI_SUBTITLES_LINE_LENGTHS) {
            expect(length).toBeGreaterThanOrEqual(LINE_LENGTH.min);
            expect(length).toBeLessThanOrEqual(LINE_LENGTH.max);
        }
        expect(AI_SUBTITLES_LINE_LENGTHS).toContain(DEFAULT_LAYOUT.lineLength);
    });

    it('shows an offered length as it is', () => {
        for (const length of AI_SUBTITLES_LINE_LENGTHS) expect(shownLineLength(length)).toBe(length);
    });

    it('shows the nearest offered length for one that is not offered', () => {
        expect(shownLineLength(40)).toBe(42);
        expect(shownLineLength(33)).toBe(32);
        expect(shownLineLength(49)).toBe(50);
    });

    it('shows the shorter of two equally near', () => {
        // 44 is 2 from 42 and from 46: the shorter line is the safer one.
        expect(shownLineLength(44)).toBe(42);
    });
});
