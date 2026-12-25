// The player's notice for a part of the torrent no peer has
// (routes/Player/holeSkip.js, shown by HoleNotice): offered with a button
// while the shell's offer stands, one command for one click, the outcome in a
// short line, and a malformed signal that changes nothing. The signals are the
// shapes shell.rs sends (its test the_hole_notice_hears_the_offer_its_end_and_
// the_outcome).

const { HOLE_NOTICE_EVENT, HOLE_OUTCOME_MS, createHoleNotice, skippedLabel } = require('../src/routes/Player/holeSkip');
const { orderPrompts } = require('../src/routes/Player/PromptStack/promptOrder');
const en = require('../../../packages/translations/en-US.json');

beforeEach(() => jest.useFakeTimers());
afterEach(() => jest.useRealTimers());

// `answer`: the shell bridge's, whether the shell took the click.
const setup = ({ answer = () => Promise.resolve(true) } = {}) => {
    const sent = [];
    const errors = [];
    const states = [];
    const notice = createHoleNotice({
        send: (...args) => {
            sent.push(args);
            return answer();
        },
        onChange: (state) => states.push(state),
        onError: (...args) => errors.push(args),
    });
    const shown = () => states.length > 0 ? states[states.length - 1] : null;
    return { notice, sent, errors, states, shown };
};

const flush = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
};

const OFFER = { kind: 'offer', id: 7 };
const SKIPPING = { kind: 'skipping' };

describe('the offer', () => {
    it('is shown for as long as it stands, and nothing is sent without a click', () => {
        const { notice, sent, shown } = setup();
        notice.onSignal(OFFER);
        expect(shown()).toEqual(OFFER);
        jest.advanceTimersByTime(60 * 60 * 1000);
        expect(shown()).toEqual(OFFER);
        expect(sent).toEqual([]);
    });

    it('goes when the shell withdraws it, and a click after that sends nothing', () => {
        const { notice, sent, shown } = setup();
        notice.onSignal(OFFER);
        notice.onSignal({ kind: 'withdrawn' });
        expect(shown()).toBe(null);
        notice.onClick();
        expect(sent).toEqual([]);
    });

    it('sends one command with its id for a click, a double click too', () => {
        const { notice, sent } = setup();
        notice.onSignal(OFFER);
        notice.onClick();
        notice.onClick();
        expect(sent).toEqual([['rillio-hole-skip', 7]]);
    });

    it('is the newest one when a click comes after another offer', () => {
        const { notice, sent } = setup();
        notice.onSignal(OFFER);
        notice.onSignal({ kind: 'withdrawn' });
        notice.onSignal({ kind: 'offer', id: 8 });
        notice.onClick();
        expect(sent).toEqual([['rillio-hole-skip', 8]]);
    });
});

describe('the skip under way', () => {
    it('is shown from the click to the outcome, with no empty moment, however long it takes', async () => {
        const { notice, states, shown } = setup();
        notice.onSignal(OFFER);
        notice.onClick();
        expect(shown()).toEqual(SKIPPING);
        await flush();
        notice.onSignal({ kind: 'skipping' });
        jest.advanceTimersByTime(10 * 60 * 1000);
        expect(shown()).toEqual(SKIPPING);
        notice.onSignal({ kind: 'skipped', skippedSeconds: 4 });
        expect(states).toEqual([OFFER, SKIPPING, { kind: 'skipped', skippedSeconds: 4 }]);
    });

    it('ends when the shell withdraws it, and a new offer takes its place', () => {
        const { notice, sent, shown } = setup();
        notice.onSignal(OFFER);
        notice.onClick();
        notice.onSignal({ kind: 'withdrawn' });
        expect(shown()).toBe(null);
        notice.onSignal({ kind: 'offer', id: 8 });
        expect(shown()).toEqual({ kind: 'offer', id: 8 });
        notice.onClick();
        expect(sent).toEqual([['rillio-hole-skip', 7], ['rillio-hole-skip', 8]]);
    });

    const lostClicks = [
        ['was refused', () => Promise.resolve(false)],
        ['failed', () => Promise.reject(new Error('gone'))],
        ['threw', () => { throw new Error('broken'); }],
    ];

    it.each(lostClicks)('gives the button back when the send %s, and logs it', async (_, answer) => {
        const { notice, sent, errors, shown } = setup({ answer });
        notice.onSignal(OFFER);
        notice.onClick();
        expect(shown()).toEqual(SKIPPING);
        await flush();
        expect(shown()).toEqual(OFFER);
        expect(errors).toHaveLength(1);
        expect(errors[0][0]).toContain('rillio-hole-skip');
        notice.onClick();
        expect(sent).toHaveLength(2);
    });

    it.each(lostClicks)('gives no button back when the shell spoke before the send %s', async (_, answer) => {
        for (const [signal, after] of [[{ kind: 'withdrawn' }, null], [{ kind: 'offer', id: 8 }, { kind: 'offer', id: 8 }]]) {
            const { notice, shown } = setup({ answer });
            notice.onSignal(OFFER);
            notice.onClick();
            notice.onSignal(signal);
            await flush();
            expect(shown()).toEqual(after);
        }
        const { notice, states } = setup({ answer });
        notice.onSignal(OFFER);
        notice.onClick();
        notice.dispose();
        await flush();
        expect(states).toEqual([OFFER, SKIPPING]);
    });
});

describe('a new stream', () => {
    it.each([
        ['an offer', OFFER],
        ['a skip under way', SKIPPING],
        ['an outcome', { kind: 'skipped', skippedSeconds: 4 }],
        ['a failure', { kind: 'failed' }],
    ])('ends %s of the last one', (_, signal) => {
        const { notice, states, shown } = setup();
        notice.onNewStream();
        expect(states).toEqual([]);
        notice.onSignal(signal);
        notice.onNewStream();
        expect(shown()).toBe(null);
        jest.advanceTimersByTime(HOLE_OUTCOME_MS * 2);
        expect(states).toEqual([signal, null]);
    });
});

describe('the outcome', () => {
    it.each([
        ['skipped', { kind: 'skipped', skippedSeconds: 4.2 }],
        ['failed', { kind: 'failed' }],
    ])('%s is shown for a few seconds and leaves by itself', (_, outcome) => {
        const { notice, shown } = setup();
        notice.onSignal(OFFER);
        notice.onClick();
        notice.onSignal(outcome);
        expect(shown()).toEqual(outcome);
        // Its own click does nothing, and there is no offer to withdraw.
        notice.onClick();
        notice.onSignal({ kind: 'withdrawn' });
        jest.advanceTimersByTime(HOLE_OUTCOME_MS - 1);
        expect(shown()).toEqual(outcome);
        jest.advanceTimersByTime(1);
        expect(shown()).toBe(null);
    });

    it('never takes the next offer away with it', () => {
        const { notice, shown } = setup();
        notice.onSignal({ kind: 'skipped', skippedSeconds: 4 });
        notice.onSignal({ kind: 'offer', id: 8 });
        jest.advanceTimersByTime(HOLE_OUTCOME_MS * 2);
        expect(shown()).toEqual({ kind: 'offer', id: 8 });
    });

    it('sets nothing once the player is gone', () => {
        const { notice, states } = setup();
        notice.onSignal({ kind: 'failed' });
        notice.dispose();
        jest.advanceTimersByTime(HOLE_OUTCOME_MS * 2);
        expect(states).toEqual([{ kind: 'failed' }]);
    });
});

describe('a malformed or missing signal', () => {
    it('changes nothing, throws nothing and is logged', () => {
        const bad = [
            undefined, null, 'offer', 7, [], {}, { kind: 'mystery' },
            { kind: 'offer' }, { kind: 'offer', id: '7' }, { kind: 'offer', id: 1.5 },
            { kind: 'skipped' }, { kind: 'skipped', skippedSeconds: '4' }, { kind: 'skipped', skippedSeconds: 0 },
            { kind: 'skipped', skippedSeconds: -3 }, { kind: 'skipped', skippedSeconds: NaN },
        ];
        const { notice, errors, shown } = setup();
        notice.onSignal(OFFER);
        for (const payload of bad) {
            notice.onSignal(payload);
            expect(shown()).toEqual(OFFER);
        }
        expect(errors).toHaveLength(bad.length);
        expect(errors[0][0]).toContain(HOLE_NOTICE_EVENT);
    });
});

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

describe('the words and the place', () => {
    it('are plain', () => {
        expect(en.PLAYER_HOLE_NO_PEER).toBe('No peer has this part');
        expect(en.PLAYER_HOLE_SKIP_AHEAD).toBe('Skip ahead');
        // What a screen reader says starts with what the button shows.
        expect(en.PLAYER_HOLE_SKIP_AHEAD_LABEL.startsWith(en.PLAYER_HOLE_SKIP_AHEAD)).toBe(true);
        expect(en.PLAYER_HOLE_SKIPPED.replace('{{duration}}', skippedLabel(4))).toBe('Skipped 0:04');
        expect(en.PLAYER_HOLE_SKIPPING).toBe('Skipping ahead...');
        expect(en.PLAYER_HOLE_SKIP_FAILED).toBe('Couldn\'t skip this part');
    });

    it('has its place in the player\'s prompt region, and moves no other prompt', () => {
        const keys = orderPrompts([{ key: 'hole' }, { key: 'preload' }, { key: 'skip' }, { key: 'up-next' }]).map((item) => item.key);
        expect(keys).toEqual(['preload', 'hole', 'up-next', 'skip']);
    });
});
