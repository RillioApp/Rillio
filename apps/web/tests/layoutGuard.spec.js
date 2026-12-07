// Copyright (C) 2017-2026 Smart code 203358507

// The AI track is laid out inside React effects (useSubtitles), and the
// layout and its canvas measure throw on purpose on what they cannot handle.
// Review round 3: one such error unmounted the whole Player route. The guard
// (routes/Player/layoutGuard.js) keeps the error loud but contained: the
// caller reports it, and the last good layout of that track stays shown (or
// none).

const { createLayoutGuard } = require('../src/routes/Player/layoutGuard');

describe('layout guard', () => {
    it('passes a good layout through and remembers it', () => {
        const guard = createLayoutGuard();
        expect(guard.lay(1, () => 'first')).toEqual({ shown: 'first', error: null, firstReport: false });
    });

    it('keeps the last good layout of the track when one fails, and hands the error over', () => {
        const guard = createLayoutGuard();
        guard.lay(1, () => 'good');
        const failure = new Error('textMeasure: the canvas did not take the font');
        const result = guard.lay(1, () => { throw failure; });
        expect(result).toEqual({ shown: 'good', error: failure, firstReport: true });
    });

    it('shows none for a track never laid out well', () => {
        const guard = createLayoutGuard();
        guard.lay(1, () => 'other track');
        const result = guard.lay(2, () => { throw new Error('broken'); });
        expect(result.shown).toBeNull();
    });

    it('asks for a toast once per error, not on every batch, until it starts over', () => {
        const guard = createLayoutGuard();
        const fail = () => { throw new Error('same'); };
        expect(guard.lay(1, fail).firstReport).toBe(true);
        expect(guard.lay(1, fail).firstReport).toBe(false);
        expect(guard.lay(1, () => { throw new Error('another'); }).firstReport).toBe(true);
        guard.reset();
        expect(guard.lay(1, fail)).toEqual({ shown: null, error: expect.any(Error), firstReport: true });
    });
});
