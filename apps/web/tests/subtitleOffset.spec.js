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
        // Measured from the top of the controls: below the lift, max() would
        // swallow the steps and the control would seem dead.
        const at = (base) => appliedSubtitlesOffset(base, LIFT, 'editing');
        expect(at(1) - at(0)).toBe(1);
        expect(at(6) - at(5)).toBe(1);
        expect(at(5)).toBe(5 + LIFT);
    });

    it('never goes past the top of the picture', () => {
        expect(appliedSubtitlesOffset(95, LIFT, 'editing')).toBe(100);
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
