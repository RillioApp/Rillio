// Copyright (C) 2017-2026 Smart code 203358507

// The shell transport's `send` (useShell.ts).
//
// IN THE DESKTOP SHELL EVERY SEND GOES OVER TAURI'S INVOKE, IN ORDER.
// `chrome.webview.postMessage` exists in every WebView2 page, Tauri's
// included, but Tauri's IPC handler drops a message it cannot read as an
// invoke without a word (tauri 2.11 ipc/protocol.rs: a trace-level log only).
// A send made before the Tauri API had attached used to go there, and the
// player channel sends its mpv observes ONCE: that player then waited for
// mpv's version for good. So a send waits for the API (it is normally there
// before the first send), and a send the bridge never comes for is an error
// naming what was not sent, not a silent drop.
//
// EACH SEND WAITS ON ITS OWN TERMS: its window runs from when it was made, and
// a send that missed its window fails alone. The bridge is looked for again on
// every send, so a bridge that attaches late carries the next action; one
// missed window is not a verdict on the app's life (it used to be: the first
// failed wait was kept, and every send after it failed until a restart).
//
// Outside the shell (the legacy WebView host) sends still post the old
// INVOKE_METHOD message.
//
// A SEND ANSWERS WHETHER IT ARRIVED: a promise of true once the shell took the
// method, of false when it refused it or the send never got there. It never
// rejects, and every failure is logged through `onError` here, so a caller that
// has nothing to undo may ignore it.

const INVOKE_METHOD = 6;

// `inShell()`: running inside the Tauri shell (its internals are injected
// before any page script). `getApi()`: the Tauri JS API once attached.
const createShellSend = ({ inShell, getApi, postMessage, onError, waitMs = 10000, pollMs = 10 }) => {
    // Sends waiting for the bridge, oldest first: { method, args, deadline,
    // answer }.
    // FIFO keeps them in the order they were made, and since every send gets
    // the same window, the deadlines grow along the queue too.
    const waiting = [];
    let poll = null;
    const readyApi = () => {
        const api = getApi();
        return api && api.core && typeof api.core.invoke === 'function' ? api : null;
    };
    const invoke = (api, { method, args, answer }) => {
        const failed = (error) => {
            onError('Shell', 'shell_send failed', method, error);
            answer(false);
        };
        try {
            Promise.resolve(api.core.invoke('shell_send', { method, args }))
                .then(() => answer(true), failed);
        } catch (error) {
            failed(error);
        }
    };
    const pump = () => {
        poll = null;
        const api = readyApi();
        while (waiting.length > 0) {
            if (api !== null) {
                invoke(api, waiting.shift());
            } else if (Date.now() >= waiting[0].deadline) {
                const { method, answer } = waiting.shift();
                onError('Shell', 'shell_send failed', method, new Error(`the Tauri API did not attach within ${waitMs} ms of this send`));
                answer(false);
            } else {
                break;
            }
        }
        if (waiting.length > 0 && poll === null) {
            poll = setTimeout(pump, pollMs);
        }
    };
    return (method, ...args) => {
        if (inShell()) {
            return new Promise((answer) => {
                waiting.push({ method, args, deadline: Date.now() + waitMs, answer });
                if (poll === null) {
                    pump();
                }
            });
        }
        try {
            postMessage(JSON.stringify({ id: 0, type: INVOKE_METHOD, args: [method, ...args] }));
            return Promise.resolve(true);
        } catch (error) {
            onError('Shell', 'Failed to send event', error);
            return Promise.resolve(false);
        }
    };
};

module.exports = { createShellSend };
