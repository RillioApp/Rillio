// The notice the player shows when the shell skips a hole in a torrent
// (routes/Player/holeSkip.js, shown by HoleNotice): what the viewer reads,
// and that a malformed signal is refused instead of shown.

const { skippedLabel, skippedSeconds } = require('../src/routes/Player/holeSkip');
const en = require('../../../packages/translations/en-US.json');

describe('skippedLabel: the skipped span on the player clock', () => {
    it('reads like the player time: m:ss, h:mm:ss past an hour', () => {
        expect(skippedLabel(4)).toBe('0:04');
        expect(skippedLabel(75)).toBe('1:15');
        expect(skippedLabel(3725)).toBe('1:02:05');
    });

    it('rounds to the nearest second and never reads 0:00', () => {
        expect(skippedLabel(4.4)).toBe('0:04');
        expect(skippedLabel(4.6)).toBe('0:05');
        expect(skippedLabel(0.2)).toBe('0:01');
    });
});

describe('skippedSeconds: what the shell signal carries', () => {
    it('takes a positive number of seconds', () => {
        expect(skippedSeconds({ skippedSeconds: 4.2 })).toBe(4.2);
    });

    it('throws on anything else', () => {
        for (const bad of [undefined, null, {}, { skippedSeconds: '4' }, { skippedSeconds: 0 }, { skippedSeconds: -3 }, { skippedSeconds: NaN }]) {
            expect(() => skippedSeconds(bad)).toThrow(/skippedSeconds/);
        }
    });
});

describe('the sentence', () => {
    it('says what was skipped and why, in plain words', () => {
        const line = en.PLAYER_HOLE_SKIPPED.replace('{{duration}}', skippedLabel(4));
        expect(line).toBe('Skipped 0:04, no peer has this part');
    });
});
