// Copyright (C) 2017-2026 Smart code 203358507

// Incoming peer connections ("Let other peers connect to you"): what the
// server's GET/POST /torrent-settings says, in one place for the Settings
// page and the player's slow-download screen. Off by default (owner
// 2026-12-06); the user turns it on in either place, through the same write.
// Jest-covered in tests/incoming.spec.js; useFasterDownloads wires it.

// A /torrent-settings answer: { listenEnabled, incoming: { state, port, ... } }.
const isTorrentSettingsView = (body) =>
    typeof body === 'object' && body !== null &&
    typeof body.listenEnabled === 'boolean' &&
    typeof body.incoming === 'object' && body.incoming !== null &&
    typeof body.incoming.state === 'string';

// One plain sentence for what incoming connections are doing right now.
const incomingStatusText = (t, incoming) => {
    switch (incoming.state) {
        case 'open': {
            const open = t('SETTINGS_INCOMING_OPEN', { port: incoming.port, peers: incoming.peersConnected });
            switch (incoming.upnp) {
                case 'mapped': return `${open} ${t('SETTINGS_INCOMING_UPNP_MAPPED')}`;
                case 'searching': return `${open} ${t('SETTINGS_INCOMING_UPNP_SEARCHING')}`;
                case 'no-router': return `${open} ${t('SETTINGS_INCOMING_UPNP_NO_ROUTER')}`;
                case 'refused': return `${open} ${t('SETTINGS_INCOMING_UPNP_REFUSED')}`;
                default: return open;
            }
        }
        case 'waiting': return t('SETTINGS_INCOMING_WAITING');
        case 'off': return t('SETTINGS_INCOMING_OFF');
        case 'proxy': return t('SETTINGS_INCOMING_PROXY');
        case 'failed': return t('SETTINGS_INCOMING_FAILED', { error: incoming.error ?? '' });
        default: return '';
    }
};

// Whether turning incoming on could change anything for a slow download: it
// is off because the user never chose or chose off. Not while a proxy keeps
// it off (turning it on would change nothing), and not when it is already on.
const offersIncoming = (view) =>
    isTorrentSettingsView(view) && view.listenEnabled === false && view.incoming.state !== 'proxy';

// The one write of the choice (Settings and the player both use it): resolves
// with the server's new view, which carries the real state.
const postListenChoice = (fetchFn, base, enabled) =>
    fetchFn(`${base}/torrent-settings`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ listenEnabled: enabled }),
    })
        .then((res) => (res.ok ? res.json() : Promise.reject(new Error(String(res.status)))))
        .then((body) => {
            if (!isTorrentSettingsView(body)) throw new Error('unexpected /torrent-settings answer');
            return body;
        });

module.exports = { isTorrentSettingsView, incomingStatusText, offersIncoming, postListenChoice };
