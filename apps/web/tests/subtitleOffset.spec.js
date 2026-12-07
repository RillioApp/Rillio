// Copyright (C) 2017-2026 Smart code 203358507

// The subtitles' offset against the player's controls. Seen in the dev shell
// (2026-12-07): with the subtitles menu open the lift was suspended so the
// Position control showed the real value, and the line sat on the seek bar.

const fs = require('fs');
const path = require('path');
const { appliedSubtitlesOffset } = require('../src/routes/Player/subtitleOffset');

const LIFT = 12;

describe('appliedSubtitlesOffset', () => {
    it('is the viewer\'s own offset while the controls are faded out', () => {
        expect(appliedSubtitlesOffset(5, LIFT, 'hidden')).toBe(5);
        expect(appliedSubtitlesOffset(30, LIFT, 'hidden')).toBe(30);
    });

    it('clears the controls while they are up, keeping an offset already above them', () => {
        expect(appliedSubtitlesOffset(5, LIFT, 'shown')).toBe(LIFT);
        expect(appliedSubtitlesOffset(30, LIFT, 'shown')).toBe(30);
    });

    it('clears the controls with the subtitles menu open too', () => {
        expect(appliedSubtitlesOffset(0, LIFT, 'editing')).toBeGreaterThanOrEqual(LIFT);
        expect(appliedSubtitlesOffset(5, LIFT, 'editing')).toBeGreaterThanOrEqual(LIFT);
    });

    it('moves the line with every step of the Position control while the menu is open', () => {
        // The range above the controls: below the lift, max() would swallow
        // the steps; capping base + lift at 100 left the top steps dead
        // (review 0.1.55 round 2 P3-6). Every lift chromeLiftPercent gives.
        for (const lift of [0, 5, LIFT, 30]) {
            const at = (base) => appliedSubtitlesOffset(base, lift, 'editing');
            expect(at(0)).toBe(lift);
            expect(at(100)).toBe(100);
            for (let base = 0; base < 100; base += 1) {
                expect(at(base + 1)).toBeGreaterThan(at(base));
            }
        }
        expect(appliedSubtitlesOffset(50, 20, 'editing')).toBe(60);
    });

    it('never goes past the top of the picture', () => {
        expect(appliedSubtitlesOffset(95, LIFT, 'editing')).toBeLessThanOrEqual(100);
        expect(appliedSubtitlesOffset(100, LIFT, 'editing')).toBe(100);
        expect(appliedSubtitlesOffset(100, LIFT, 'shown')).toBe(100);
    });
});

// No DOM test environment or React renderer is installed here, so the menu's
// wiring is pinned at the source: the Position control shows and edits the
// viewer's own offset, never the applied one (lifted, or mid-glide).
describe('the Position control', () => {
    const code = (file) => fs.readFileSync(path.join(__dirname, '../src/routes/Player', file), 'utf8').replace(/\/\/.*$/gm, '');

    it('reads the viewer\'s offset from useSubtitles, not the video\'s applied offset', () => {
        const hook = code('useSubtitles.ts');
        const menuProps = hook.slice(hook.indexOf('const menuProps = useMemo'));
        expect(menuProps).not.toMatch(/video\.state\.(extraS|s)ubtitlesOffset/);
        expect(menuProps).toMatch(/\bsubtitlesPosition\s*[,:]/);
        const menu = code('SubtitlesMenu/SubtitlesMenu.tsx');
        expect(menu).not.toMatch(/props\.(extraS|s)ubtitlesOffset\b/);
    });
});
