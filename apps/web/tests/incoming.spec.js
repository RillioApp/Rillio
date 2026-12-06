// The slow-download screen offers "Let other peers connect to you" only when
// turning it on could change something: incoming is off because the user
// never chose (off by default) or chose off. Not while a proxy keeps it off,
// not when it is already on. A click posts the choice through the one write
// path Settings uses, and the screen then shows the server's real state.

const { offersIncoming, postListenChoice, incomingStatusText } = require('../src/common/incoming');

const view = (listenEnabled, state, extra = {}) => ({
    listenEnabled,
    incoming: { state, port: null, upnp: 'off', upnpDetail: null, peersConnected: 0, error: null, ...extra },
});

describe('offersIncoming', () => {
    it('offers it to a user who never chose (the server reports off by default)', () => {
        expect(offersIncoming(view(false, 'off'))).toBe(true);
    });

    it('offers it to a user who chose off', () => {
        // The server reports a choice and a default the same way: listenEnabled false, state off.
        expect(offersIncoming(view(false, 'off'))).toBe(true);
    });

    it('does not offer it while a proxy keeps it off, whatever the choice', () => {
        expect(offersIncoming(view(false, 'proxy'))).toBe(false);
        expect(offersIncoming(view(true, 'proxy'))).toBe(false);
    });

    it('does not offer it when it is already on', () => {
        for (const state of ['open', 'waiting', 'failed']) {
            expect(offersIncoming(view(true, state))).toBe(false);
        }
    });

    it('does not offer it before the server answered', () => {
        expect(offersIncoming({ listenEnabled: null, incoming: null })).toBe(false);
        expect(offersIncoming(null)).toBe(false);
    });
});

describe('postListenChoice', () => {
    it('posts listenEnabled:true to /torrent-settings and resolves with the server state', async () => {
        const calls = [];
        const answer = view(true, 'open', { port: 6881 });
        const fetchFn = (url, init) => {
            calls.push({ url, init });
            return Promise.resolve({ ok: true, json: () => Promise.resolve(answer) });
        };
        const got = await postListenChoice(fetchFn, 'http://127.0.0.1:11470', true);
        expect(calls).toHaveLength(1);
        expect(calls[0].url).toBe('http://127.0.0.1:11470/torrent-settings');
        expect(calls[0].init.method).toBe('POST');
        expect(JSON.parse(calls[0].init.body)).toEqual({ listenEnabled: true });
        expect(got).toEqual(answer);
    });

    it('fails when the server refuses or answers something else', async () => {
        const refused = () => Promise.resolve({ ok: false, status: 500, json: () => Promise.resolve({}) });
        await expect(postListenChoice(refused, 'http://x', true)).rejects.toThrow('500');
        const odd = () => Promise.resolve({ ok: true, json: () => Promise.resolve({ listenEnabled: 'yes' }) });
        await expect(postListenChoice(odd, 'http://x', true)).rejects.toThrow('unexpected');
    });
});

describe('incomingStatusText', () => {
    const t = (key, options) => (options ? `${key} ${JSON.stringify(options)}` : key);

    it('says the real state the server answered with', () => {
        expect(incomingStatusText(t, view(true, 'open', { port: 6881 }).incoming))
            .toBe('SETTINGS_INCOMING_OPEN {"port":6881,"peers":0}');
        expect(incomingStatusText(t, view(true, 'waiting').incoming)).toBe('SETTINGS_INCOMING_WAITING');
        expect(incomingStatusText(t, view(true, 'failed', { error: 'no free port' }).incoming))
            .toBe('SETTINGS_INCOMING_FAILED {"error":"no free port"}');
    });
});
