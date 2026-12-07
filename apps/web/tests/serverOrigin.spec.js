// The worker's streaming-server gate (crates/core-web/src/serverOrigin.js): in
// the shell no symbolic request may leave before the real address is known.

const { createServerOrigin } = require('../../../crates/core-web/src/serverOrigin.js');

const fakeTimers = () => {
    const timers = new Map();
    let next = 1;
    return {
        setTimer: (fn) => { const id = next++; timers.set(id, fn); return id; },
        clearTimer: (id) => { timers.delete(id); },
        fireAll: () => { const fns = [...timers.values()]; timers.clear(); fns.forEach((fn) => fn()); },
        pending: () => timers.size,
    };
};

const settled = async (promise) => {
    let state = 'pending';
    promise.then((value) => { state = { value }; }, (error) => { state = { error: error.message }; });
    await new Promise((resolve) => setImmediate(resolve));
    return state;
};

describe('the streaming-server origin gate', () => {
    let consoleError;
    beforeEach(() => { consoleError = jest.spyOn(console, 'error').mockImplementation(() => {}); });
    afterEach(() => { consoleError.mockRestore(); });

    test('before init the gate is closed: a request waits', async () => {
        const timers = fakeTimers();
        const gate = createServerOrigin(timers);
        expect(await settled(gate.resolve())).toBe('pending');
    });

    test('in the shell a request waits for the address, then gets it', async () => {
        const timers = fakeTimers();
        const gate = createServerOrigin(timers);
        gate.setAwaitShell(true);
        const early = gate.resolve();
        expect(await settled(early)).toBe('pending');
        gate.set('http://127.0.0.1:57325/');
        expect(await settled(early)).toEqual({ value: 'http://127.0.0.1:57325/' });
        expect(timers.pending()).toBe(0);
        expect(await settled(gate.resolve())).toEqual({ value: 'http://127.0.0.1:57325/' });
    });

    test('an empty push is no address: requests keep waiting', async () => {
        const gate = createServerOrigin(fakeTimers());
        gate.setAwaitShell(true);
        const early = gate.resolve();
        gate.set('');
        gate.set(null);
        expect(await settled(early)).toBe('pending');
    });

    test('a wait past its bound fails loudly and sends nothing', async () => {
        const timers = fakeTimers();
        const gate = createServerOrigin({ ...timers, timeoutMs: 30000 });
        gate.setAwaitShell(true);
        const early = gate.resolve();
        timers.fireAll();
        const state = await settled(early);
        expect(state.error).toMatch(/has not reported the streaming server's address within 30000 ms/);
        expect(consoleError).toHaveBeenCalled();
        // A later request waits again and is reached once the address comes.
        const late = gate.resolve();
        gate.set('http://127.0.0.1:57325/');
        expect(await settled(late)).toEqual({ value: 'http://127.0.0.1:57325/' });
    });

    test('outside the shell the symbolic url stands at once (null)', async () => {
        const gate = createServerOrigin(fakeTimers());
        gate.setAwaitShell(false);
        expect(await settled(gate.resolve())).toEqual({ value: null });
    });

    test('only an explicit false opens the browser path; a missing flag keeps waiting', async () => {
        const gate = createServerOrigin(fakeTimers());
        const early = gate.resolve();
        gate.setAwaitShell(undefined);
        expect(await settled(early)).toBe('pending');
        gate.setAwaitShell(false);
        expect(await settled(early)).toEqual({ value: null });
    });
});
