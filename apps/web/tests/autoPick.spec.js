// When an episode pick stops waiting for addons and plays the recommendation
// (routes/MetaDetails/StreamsList/autoPick). The clock is an argument: every
// case states its own `now`, nothing here reads real time.

const { observe, decide, step, pickRequestKey, IDLE, SESSION, AUTO_PICK_SETTLE_MS, AUTO_PICK_MAX_WAIT_MS } = require('../src/routes/MetaDetails/StreamsList/autoPick');

describe('autoPick', () => {
    test('every addon answered: play the best, or open the list when there is none', () => {
        const withBest = observe(IDLE, { now: 0, bestKey: 'a' });
        expect(decide(withBest, { now: 0, loadingAddons: 0 })).toEqual({ verdict: 'pick' });
        expect(decide(IDLE, { now: 0, loadingAddons: 0 })).toEqual({ verdict: 'fallback' });
    });

    test('still loading with no candidate: wait for an answer, no timer', () => {
        expect(decide(IDLE, { now: 99999, loadingAddons: 2 })).toEqual({ verdict: 'wait', recheckAt: null });
    });

    test('a stable best plays once it has held for the settle window', () => {
        const state = observe(IDLE, { now: 1000, bestKey: 'a' });
        expect(decide(state, { now: 1000, loadingAddons: 1 })).toEqual({ verdict: 'wait', recheckAt: 1000 + AUTO_PICK_SETTLE_MS });
        expect(decide(state, { now: 1000 + AUTO_PICK_SETTLE_MS, loadingAddons: 1 })).toEqual({ verdict: 'pick' });
    });

    test('a change of best restarts the settle window', () => {
        let state = observe(IDLE, { now: 0, bestKey: 'a' });
        state = observe(state, { now: AUTO_PICK_SETTLE_MS - 1, bestKey: 'b' });
        expect(decide(state, { now: AUTO_PICK_SETTLE_MS, loadingAddons: 1 }).verdict).toBe('wait');
        // Re-observing the same best does not restart it.
        state = observe(state, { now: AUTO_PICK_SETTLE_MS, bestKey: 'b' });
        expect(decide(state, { now: 2 * AUTO_PICK_SETTLE_MS - 1, loadingAddons: 1 }).verdict).toBe('pick');
    });

    test('a best that keeps moving still plays at the bounded wait', () => {
        let state = observe(IDLE, { now: 0, bestKey: 'a' });
        let now = 0;
        let key = 0;
        while (now < AUTO_PICK_MAX_WAIT_MS) {
            now += AUTO_PICK_SETTLE_MS / 2;
            key += 1;
            state = observe(state, { now, bestKey: `k${key}` });
            const { verdict } = decide(state, { now, loadingAddons: 3 });
            expect(verdict).toBe(now >= AUTO_PICK_MAX_WAIT_MS ? 'pick' : 'wait');
        }
    });

    test('the bounded wait counts from the FIRST candidate', () => {
        let state = observe(IDLE, { now: 500, bestKey: 'a' });
        state = observe(state, { now: 600, bestKey: null });
        state = observe(state, { now: 700, bestKey: 'b' });
        expect(state.firstSeenAt).toBe(500);
        expect(decide(state, { now: 700, loadingAddons: 1 }).recheckAt).toBe(Math.min(700 + AUTO_PICK_SETTLE_MS, 500 + AUTO_PICK_MAX_WAIT_MS));
    });
});

// The wiring around the rules: StreamsList asks pickRequestKey, CuratedStreams
// runs step on every change. The wrong-episode guard lives here.
describe('auto-pick session (wrong-episode guard)', () => {
    // Drives a session through changes, collecting what it decided.
    const run = (changes) => {
        let session = SESSION;
        const actions = [];
        for (const change of changes) {
            const requestKey = pickRequestKey(change.route);
            const result = step(session, {
                request: requestKey !== null ? { requestKey, loadingAddons: change.loadingAddons } : null,
                bestKey: change.bestKey,
                now: change.now,
            });
            session = result.session;
            actions.push(result.action === 'pick' ? `pick ${change.bestKey}` : result.action);
        }
        return actions;
    };
    const route = (routeVideoId, modelVideoId, locationKey) => ({ autoPlay: true, routeVideoId, modelVideoId, locationKey });

    test('picking B while A waits plays B, never A', () => {
        const actions = run([
            // A asked for, its model loaded, one addon still out: waiting.
            { route: route('A', 'A', 'k1'), loadingAddons: 1, bestKey: 'A-stream', now: 0 },
            // B picked: the route says B, the model still holds A's streams.
            { route: route('B', 'A', 'k2'), loadingAddons: 1, bestKey: 'A-stream', now: 100 },
            // Long past A's settle window and deadline, model still on A.
            { route: route('B', 'A', 'k2'), loadingAddons: 0, bestKey: 'A-stream', now: AUTO_PICK_MAX_WAIT_MS * 2 },
            // The model takes B and B's addons answered.
            { route: route('B', 'B', 'k2'), loadingAddons: 0, bestKey: 'B-stream', now: AUTO_PICK_MAX_WAIT_MS * 2 + 50 },
        ]);
        expect(actions).toEqual(['wait', 'none', 'none', 'pick B-stream']);
        expect(actions.some((action) => action === 'pick A-stream')).toBe(false);
    });

    test('a finished pick does not fire again; the same episode picked again is a new request', () => {
        expect(run([
            { route: route('A', 'A', 'k1'), loadingAddons: 0, bestKey: 'A-stream', now: 0 },
            { route: route('A', 'A', 'k1'), loadingAddons: 0, bestKey: 'A-stream', now: 10 },
            { route: route('A', 'A', 'k3'), loadingAddons: 0, bestKey: 'A-stream', now: 20 },
        ])).toEqual(['pick A-stream', 'none', 'pick A-stream']);
    });

    test('no auto-play flag, or no route video: no request at all', () => {
        expect(pickRequestKey({ autoPlay: false, routeVideoId: 'A', modelVideoId: 'A', locationKey: 'k' })).toBe(null);
        expect(pickRequestKey({ autoPlay: true, routeVideoId: null, modelVideoId: null, locationKey: 'k' })).toBe(null);
        expect(pickRequestKey(route('A', 'A', 'k'))).toBe('A@k');
    });
});

describe('the auto-pick preference', () => {
    const { presetForPreference, DEFAULT_AUTO_PICK_PREFERENCE } = require('../src/routes/MetaDetails/StreamsList/autoPick');
    test('Best quality is the default and ranks as Auto (what auto-pick always did)', () => {
        expect(DEFAULT_AUTO_PICK_PREFERENCE).toBe('quality');
        expect(presetForPreference('quality')).toBe('auto');
    });
    test('Fastest start ranks as Speed', () => {
        expect(presetForPreference('speed')).toBe('speed');
    });
    test('anything else fails loud', () => {
        expect(() => presetForPreference('fast')).toThrow(/unknown preference/);
        expect(() => presetForPreference(undefined)).toThrow(/unknown preference/);
        expect(() => presetForPreference('toString')).toThrow(/unknown preference/);
    });
});
