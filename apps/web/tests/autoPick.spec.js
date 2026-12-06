// When an episode pick stops waiting for addons and plays the recommendation
// (routes/MetaDetails/StreamsList/autoPick). The clock is an argument: every
// case states its own `now`, nothing here reads real time.

const { observe, decide, IDLE, AUTO_PICK_SETTLE_MS, AUTO_PICK_MAX_WAIT_MS } = require('../src/routes/MetaDetails/StreamsList/autoPick');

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
