// The gate every symbolic streaming-server request passes through in the
// worker (see src/env.rs, WebEnv::fetch).
//
// In the desktop shell the server binds whatever port it can get, so the
// symbolic origin http://127.0.0.1:11470 may belong to ANOTHER process (a
// second Rillio, anything else on that port). A request built before the shell
// has reported the real address must therefore WAIT for it, never go to the
// symbolic port. A wait that outlives `timeoutMs` fails loudly; the next
// request waits again, so a server that comes up late is still reached.
//
// Outside the shell there is no handshake: the setting IS the address, so the
// gate answers null at once and the symbolic url stands (today's behaviour).
//
// Plain CommonJS on purpose: apps/web's jest requires this file directly.

const DEFAULT_TIMEOUT_MS = 30000;

const createServerOrigin = ({ timeoutMs = DEFAULT_TIMEOUT_MS, setTimer = setTimeout, clearTimer = clearTimeout } = {}) => {
    let url = null;
    // Until init says otherwise the gate is CLOSED: no request may guess.
    let awaitShell = true;
    let waiters = [];

    const set = (next) => {
        url = typeof next === 'string' && next.length > 0 ? next : null;
        if (url === null) return;
        const pending = waiters;
        waiters = [];
        pending.forEach((waiter) => waiter(url));
    };

    // Only an explicit false opens the browser path: a missing flag keeps the
    // gate closed, so a caller that forgets it fails loudly instead of guessing.
    const setAwaitShell = (value) => {
        awaitShell = value !== false;
        if (!awaitShell) {
            const pending = waiters;
            waiters = [];
            pending.forEach((waiter) => waiter(url));
        }
    };

    // Resolves with the real origin (or null outside the shell, meaning "the
    // symbolic url stands"); rejects after timeoutMs in the shell.
    const resolve = () => {
        if (url !== null || !awaitShell) return Promise.resolve(url);
        return new Promise((done, fail) => {
            let settled = false;
            const waiter = (value) => {
                if (settled) return;
                settled = true;
                clearTimer(timer);
                done(value);
            };
            const timer = setTimer(() => {
                if (settled) return;
                settled = true;
                waiters = waiters.filter((other) => other !== waiter);
                const message = `the shell has not reported the streaming server's address within ${timeoutMs} ms; the request was not sent`;
                console.error(`core-web: ${message}`);
                fail(new Error(message));
            }, timeoutMs);
            waiters.push(waiter);
        });
    };

    return { get: () => url, set, setAwaitShell, resolve };
};

module.exports = { createServerOrigin, DEFAULT_TIMEOUT_MS };
