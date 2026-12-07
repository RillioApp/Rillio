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
// before the first send), and a bridge that never comes is an error naming
// what was not sent, not a silent drop.
//
// Outside the shell (the legacy WebView host) sends still post the old
// INVOKE_METHOD message.

const INVOKE_METHOD = 6;

// `inShell()`: running inside the Tauri shell (its internals are injected
// before any page script). `getApi()`: the Tauri JS API once attached.
const createShellSend = ({ inShell, getApi, postMessage, onError, waitMs = 10000, pollMs = 10 }) => {
    let bridge = null;
    const tauriBridge = () => {
        if (bridge === null) {
            bridge = new Promise((resolve, reject) => {
                const started = Date.now();
                const poll = () => {
                    const api = getApi();
                    if (api && api.core && typeof api.core.invoke === 'function') {
                        resolve(api);
                        return;
                    }
                    if (Date.now() - started >= waitMs) {
                        reject(new Error(`the Tauri API did not attach within ${waitMs} ms`));
                        return;
                    }
                    setTimeout(poll, pollMs);
                };
                poll();
            });
        }
        return bridge;
    };
    return (method, ...args) => {
        if (inShell()) {
            tauriBridge()
                .then((api) => api.core.invoke('shell_send', { method, args }))
                .catch((error) => onError('Shell', 'shell_send failed', method, error));
            return;
        }
        try {
            postMessage(JSON.stringify({ id: 0, type: INVOKE_METHOD, args: [method, ...args] }));
        } catch (error) {
            onError('Shell', 'Failed to send event', error);
        }
    };
};

module.exports = { createShellSend };
