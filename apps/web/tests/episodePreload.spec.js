// Copyright (C) 2017-2026 Smart code 203358507

// The episode list's Preload: which stream it downloads (the one Watch would
// play), what it says when there is no torrent to preload, and that a row
// already cached, preloading or looking for a source never starts a second
// download.

const {
    streamAddons,
    addonStreamsUrl,
    listedStream,
    watchingFor,
    resolvePreloadSource,
    episodeCacheOffers,
    rowState,
    menuItem,
    canStartPreload,
    detailsFile,
    ADDON_REQUEST_TIMEOUT_MS,
} = require('../src/routes/MetaDetails/VideosList/episodePreload');
const { autoPickStream, presetForPreference } = {
    ...require('../src/routes/MetaDetails/StreamsList/streamQuality'),
    ...require('../src/routes/MetaDetails/StreamsList/autoPick'),
};
const { AUTO_PICK_SETTLE_MS, AUTO_PICK_MAX_WAIT_MS } = require('../src/routes/MetaDetails/StreamsList/autoPick');

const SHOW = 'tt0944947';
const E5 = `${SHOW}:1:5`;
const PACK = 'a'.repeat(40);
const SINGLE = 'b'.repeat(40);
const OTHER = 'c'.repeat(40);
const GB = 1024 ** 3;

const torrentio = {
    transportUrl: 'https://torrentio.example/sort=qualitysize/manifest.json',
    manifest: { id: 'torrentio', types: ['movie', 'series'], idPrefixes: ['tt'], resources: ['stream'] },
};
const debrid = {
    transportUrl: 'https://debrid.example/manifest.json?key=1',
    manifest: { id: 'debrid', types: [], resources: [{ name: 'stream', types: ['series'], idPrefixes: ['tt'] }] },
};
const cinemeta = {
    transportUrl: 'https://cinemeta.example/manifest.json',
    manifest: { id: 'cinemeta', types: ['movie', 'series'], resources: ['catalog', 'meta'] },
};
const kitsuOnly = {
    transportUrl: 'https://kitsu.example/manifest.json',
    manifest: { id: 'kitsu', types: ['series'], idPrefixes: ['kitsu:'], resources: ['stream'] },
};
const legacy = {
    transportUrl: 'https://legacy.example/stremio/v1',
    manifest: { id: 'legacy', types: ['series'], resources: ['stream'] },
};

const episode = (over = {}) => ({ id: E5, season: 1, episode: 5, title: 'The Wolf and the Lion', streams: [], lastStreamInfoHash: null, ...over });

// The streams page's ranking, as CuratedStreams calls it for an episode pick.
const ranker = (video, preference = 'quality') => (streams) => autoPickStream({
    streams,
    lang: 'eng',
    colourOf: undefined,
    watching: watchingFor(video),
    preset: presetForPreference(preference),
    screen: { hdr: false, resolutionHeight: 1080 },
    onDevice: undefined,
});

describe('streamAddons: the addons the core asks for an episode\'s streams', () => {
    it('takes stream addons for the type and id prefix, short or full resources, in profile order', () => {
        const picked = streamAddons([cinemeta, torrentio, kitsuOnly, debrid], 'series', E5);
        expect(picked.map((addon) => addon.transportUrl)).toEqual([torrentio.transportUrl, debrid.transportUrl]);
    });

    it('leaves out legacy transports (not the addon protocol this fetches)', () => {
        expect(streamAddons([legacy], 'series', E5)).toEqual([]);
    });
});

describe('addonStreamsUrl', () => {
    it('swaps manifest.json for the resource path the way the core does, query kept, id encoded', () => {
        expect(addonStreamsUrl(debrid.transportUrl, 'series', E5))
            .toBe('https://debrid.example/stream/series/tt0944947%3A1%3A5.json?key=1');
        expect(addonStreamsUrl(torrentio.transportUrl, 'series', E5))
            .toBe('https://torrentio.example/sort=qualitysize/stream/series/tt0944947%3A1%3A5.json');
    });
});

describe('listedStream', () => {
    it('reads an addon\'s title as the description (the core does) and tags the addon', () => {
        const stream = listedStream({ infoHash: PACK, title: '1080p\n👤 50' }, torrentio.transportUrl);
        expect(stream.description).toBe('1080p\n👤 50');
        expect(stream.addonTransportUrl).toBe(torrentio.transportUrl);
    });
});

// A season pack the viewer is watching from, and a bigger single-episode torrent.
const packStream = { infoHash: PACK, fileIdx: 4, name: 'Torrentio\n1080p', description: 'Show.S01.1080p.BluRay\n👤 40 💾 2 GB', behaviorHints: { filename: 'Show.S01E05.1080p.mkv' } };
const singleStream = { infoHash: SINGLE, fileIdx: 0, name: 'Torrentio\n1080p', description: 'Show.S01E05.1080p.WEB\n👤 900 💾 4 GB' };
const directLink = { url: 'https://debrid.example/file.mkv', name: 'Debrid\n4K', description: 'Show.S01E05.2160p\n💾 20 GB' };

// Runs a resolution with the given answers per addon ({ delay, streams } or
// { delay, fail }), under fake timers.
const resolveWith = async (video, answers, addons, preference) => {
    const fetchStreams = jest.fn((addon) => {
        const answer = answers[addon.transportUrl];
        return new Promise((resolve, reject) => {
            if (answer === undefined) return; // never answers
            setTimeout(() => (answer.fail ? reject(new Error('down')) : resolve(answer.streams.map((s) => listedStream(s, addon.transportUrl)))), answer.delay);
        });
    });
    const result = resolvePreloadSource({ video, type: 'series', addons, fetchStreams, rank: ranker(video, preference) });
    await jest.runAllTimersAsync();
    return { result: await result, fetchStreams };
};

describe('resolvePreloadSource: the stream Watch would play', () => {
    beforeEach(() => jest.useFakeTimers());
    afterEach(() => jest.useRealTimers());

    it('takes the episode\'s own stream when it has exactly one (Watch plays deepLinks.player)', async () => {
        const own = { infoHash: OTHER, fileIdx: 1, name: 'Own' };
        const { result, fetchStreams } = await resolveWith(episode({ streams: [own] }), {}, [torrentio]);
        expect(result.stream).toBe(own);
        expect(result.via).toBe('own');
        expect(fetchStreams).not.toHaveBeenCalled();
    });

    it('plays what the streams page\'s auto-pick plays once every addon answered', async () => {
        const video = episode();
        const { result } = await resolveWith(video, {
            [torrentio.transportUrl]: { delay: 100, streams: [packStream, singleStream] },
            [debrid.transportUrl]: { delay: 300, streams: [] },
        }, [torrentio, debrid]);
        const expected = ranker(video)([packStream, singleStream].map((s) => listedStream(s, torrentio.transportUrl)));
        expect(result.stream.infoHash).toBe(expected.entry.stream.infoHash);
        expect(result.stream.infoHash).toBe(SINGLE);
        expect(result.stream.addonTransportUrl).toBe(torrentio.transportUrl);
    });

    it('keeps the season pack being watched (the remembered stream: lastStreamInfoHash)', async () => {
        const video = episode({ lastStreamInfoHash: PACK });
        const { result } = await resolveWith(video, {
            [torrentio.transportUrl]: { delay: 100, streams: [singleStream, packStream] },
        }, [torrentio]);
        expect(result.stream.infoHash).toBe(PACK);
        expect(result.stream.fileIdx).toBe(4);
    });

    it('does not wait for a hung addon past the auto-pick deadline once it has a candidate', async () => {
        const video = episode();
        jest.setSystemTime(0);
        const pending = resolvePreloadSource({
            video,
            type: 'series',
            addons: [torrentio, debrid],
            fetchStreams: (addon) => (addon === torrentio ?
                Promise.resolve([listedStream(singleStream, torrentio.transportUrl)]) :
                new Promise(() => {})),
            rank: ranker(video),
        });
        let settled = null;
        pending.then((value) => { settled = value; });
        await jest.advanceTimersByTimeAsync(AUTO_PICK_SETTLE_MS - 1);
        expect(settled).toBe(null);
        await jest.advanceTimersByTimeAsync(AUTO_PICK_MAX_WAIT_MS);
        expect(settled.stream.infoHash).toBe(SINGLE);
    });

    it('fails with notTorrent when Watch would play a direct link', async () => {
        const { result } = await resolveWith(episode(), {
            [debrid.transportUrl]: { delay: 10, streams: [directLink] },
        }, [debrid], 'speed');
        expect(result).toEqual({ failure: 'notTorrent', via: 'ranking' });
    });

    it('fails with notTorrent when the episode\'s own single stream is not a torrent', async () => {
        const { result } = await resolveWith(episode({ streams: [{ url: 'https://cdn.example/e5.mp4' }] }), {}, [torrentio]);
        expect(result).toEqual({ failure: 'notTorrent', via: 'own' });
    });

    it('fails with noSource when every addon answered with nothing playable (or failed)', async () => {
        const { result } = await resolveWith(episode(), {
            [torrentio.transportUrl]: { delay: 10, streams: [] },
            [debrid.transportUrl]: { delay: 20, fail: true },
        }, [torrentio, debrid]);
        expect(result).toEqual({ failure: 'noSource' });
    });

    it('gives up on an addon that never answers after ADDON_REQUEST_TIMEOUT_MS', async () => {
        const video = episode();
        jest.setSystemTime(0);
        const pending = resolvePreloadSource({ video, type: 'series', addons: [torrentio], fetchStreams: () => new Promise(() => {}), rank: ranker(video) });
        await jest.advanceTimersByTimeAsync(ADDON_REQUEST_TIMEOUT_MS);
        await expect(pending).resolves.toEqual({ failure: 'noSource' });
    });

    it('fails with noAddons when no installed addon offers streams for the episode', async () => {
        const { result } = await resolveWith(episode(), {}, [cinemeta, kitsuOnly]);
        expect(result).toEqual({ failure: 'noAddons' });
    });
});

// The player's next-episode rule (core models/player.rs next_stream_update):
// the next episode's streams from the SAME addon as the playing stream, and
// the first whose behaviorHints.bingeGroup equals the playing one's. The
// real rule runs in the core (core.transport.bingeMatch, Stream::is_binge_match);
// this stand-in is that rule, for jest.
const coreBingeMatch = jest.fn((anchor, candidates) => {
    const group = anchor.behaviorHints && anchor.behaviorHints.bingeGroup;
    const index = candidates.findIndex((candidate) => typeof group === 'string' &&
        candidate.behaviorHints !== undefined && candidate.behaviorHints.bingeGroup === group);
    return Promise.resolve(index === -1 ? null : index);
});

const GROUP = 'torrentio|1080p|BluRay';
const E4 = `${SHOW}:1:4`;
// Episode 4 was played from the pack, through torrentio.
const anchorOf = (over = {}) => ({
    videoId: E4,
    stream: { infoHash: PACK, fileIdx: 3, name: 'Torrentio\n1080p', description: 'Show.S01.1080p.BluRay', behaviorHints: { bingeGroup: GROUP } },
    streamTransportUrl: torrentio.transportUrl,
    ...over,
});
// The pack's episode 5 as torrentio lists it, in the anchor's binge group;
// the single-episode torrent ranks higher on its own (more peers, bigger).
const packE5 = { ...packStream, title: packStream.description, description: undefined, behaviorHints: { ...packStream.behaviorHints, bingeGroup: GROUP } };

const resolveFrom = async (video, anchor, answers, addons) => {
    coreBingeMatch.mockClear();
    const fetchStreams = jest.fn((addon) => {
        const answer = answers[addon.transportUrl];
        return answer === undefined ? new Promise(() => {}) : Promise.resolve(answer.map((s) => listedStream(s, addon.transportUrl)));
    });
    const result = resolvePreloadSource({ video, type: 'series', addons, fetchStreams, rank: ranker(video), anchor, bingeMatch: coreBingeMatch });
    await jest.runAllTimersAsync();
    return { result: await result, fetchStreams };
};

describe('resolvePreloadSource: the player\'s rule first (same addon, binge match)', () => {
    beforeEach(() => jest.useFakeTimers());
    afterEach(() => jest.useRealTimers());

    it('asks the anchor\'s addon only, and the binge match wins over a higher-ranked stream', async () => {
        const video = episode();
        const answers = { [torrentio.transportUrl]: [singleStream, packE5], [debrid.transportUrl]: [directLink] };
        // Without the anchor the ranking takes the single-episode torrent.
        expect(ranker(video)([singleStream, packE5].map((s) => listedStream(s, torrentio.transportUrl))).entry.stream.infoHash).toBe(SINGLE);
        const { result, fetchStreams } = await resolveFrom(video, anchorOf(), answers, [torrentio, debrid]);
        expect(result.via).toBe('binge');
        expect(result.stream.infoHash).toBe(PACK);
        expect(result.stream.fileIdx).toBe(4);
        expect(result.stream.addonTransportUrl).toBe(torrentio.transportUrl);
        expect(fetchStreams.mock.calls.map(([addon]) => addon.transportUrl)).toEqual([torrentio.transportUrl]);
    });

    it('hands the core streams in its own shape (no title next to description, no web-only tag)', async () => {
        await resolveFrom(episode(), anchorOf(), { [torrentio.transportUrl]: [singleStream, packE5] }, [torrentio]);
        const [anchor, candidates] = coreBingeMatch.mock.calls[0];
        expect(anchor).toEqual(anchorOf().stream);
        for (const candidate of candidates) {
            expect(candidate).not.toHaveProperty('addonTransportUrl');
            expect(candidate).not.toHaveProperty('title');
        }
        expect(candidates[1].description).toBe(packStream.description);
    });

    it('uses the anchor stream itself when the anchor is the target episode', async () => {
        const anchor = anchorOf({ videoId: E5, stream: { ...anchorOf().stream, fileIdx: 4 } });
        const { result, fetchStreams } = await resolveFrom(episode(), anchor, {}, [torrentio]);
        expect(result.via).toBe('binge');
        expect(result.stream.infoHash).toBe(PACK);
        expect(result.stream.fileIdx).toBe(4);
        expect(result.stream.addonTransportUrl).toBe(torrentio.transportUrl);
        expect(fetchStreams).not.toHaveBeenCalled();
    });

    it('with no anchor (the title was never played), ranks as Watch does', async () => {
        const { result } = await resolveFrom(episode(), null, { [torrentio.transportUrl]: [singleStream, packE5] }, [torrentio]);
        expect(result.via).toBe('ranking');
        expect(result.stream.infoHash).toBe(SINGLE);
        expect(coreBingeMatch).not.toHaveBeenCalled();
    });

    it('with an anchor but no binge match, ranks every addon\'s streams, asking the anchor\'s addon once', async () => {
        const answers = { [torrentio.transportUrl]: [singleStream, packStream], [debrid.transportUrl]: [] };
        const { result, fetchStreams } = await resolveFrom(episode(), anchorOf(), answers, [torrentio, debrid]);
        expect(result.via).toBe('ranking');
        expect(result.stream.infoHash).toBe(SINGLE);
        expect(fetchStreams.mock.calls.map(([addon]) => addon.transportUrl).sort()).toEqual([debrid.transportUrl, torrentio.transportUrl].sort());
    });

    it('with an anchor whose addon is no longer installed, ranks', async () => {
        const anchor = anchorOf({ streamTransportUrl: 'https://gone.example/manifest.json' });
        const { result } = await resolveFrom(episode(), anchor, { [torrentio.transportUrl]: [singleStream, packE5] }, [torrentio]);
        expect(result.via).toBe('ranking');
        expect(coreBingeMatch).not.toHaveBeenCalled();
    });

    it('a binge match that is a direct link fails with notTorrent, said as the same source', async () => {
        const anchor = anchorOf({ stream: { url: 'https://debrid.example/e4.mkv', behaviorHints: { bingeGroup: 'debrid|4k' } }, streamTransportUrl: debrid.transportUrl });
        const answers = { [debrid.transportUrl]: [{ ...directLink, behaviorHints: { bingeGroup: 'debrid|4k' } }], [torrentio.transportUrl]: [singleStream] };
        const { result } = await resolveFrom(episode(), anchor, answers, [torrentio, debrid]);
        expect(result).toEqual({ failure: 'notTorrent', via: 'binge' });
    });

    it('when the core cannot judge the anchor, says so and ranks', async () => {
        const error = jest.spyOn(console, 'error').mockImplementation(() => {});
        const failing = jest.fn(() => Promise.reject(new Error('binge_match: the anchor is not a stream')));
        const video = episode();
        const pending = resolvePreloadSource({
            video, type: 'series', addons: [torrentio], rank: ranker(video), anchor: anchorOf(), bingeMatch: failing,
            fetchStreams: (addon) => Promise.resolve([singleStream, packE5].map((s) => listedStream(s, addon.transportUrl))),
        });
        await jest.runAllTimersAsync();
        const result = await pending;
        expect(result.via).toBe('ranking');
        expect(error).toHaveBeenCalled();
        error.mockRestore();
    });

    it('a season pack: the binge match is the pack being watched, and its file already in the cache shows as cached at once', async () => {
        const { result } = await resolveFrom(episode(), anchorOf(), { [torrentio.transportUrl]: [singleStream, packE5] }, [torrentio]);
        expect(result.stream.infoHash).toBe(PACK);
        // The pack is on this device with E05 complete; the row's evidence is
        // the stream Preload just chose (the run), still starting.
        const files = packFiles().map((file) => (file.index === 4 ? { ...file, downloaded: file.length } : file));
        const offers = episodeCacheOffers({
            entries: [{ infoHash: PACK, pinned: true, meta: showMeta }],
            filesByHash: { [PACK]: files },
            metaId: SHOW,
            videos,
            evidence: { [E5]: [{ infoHash: result.stream.infoHash, fileIdx: result.stream.fileIdx }] },
            page,
        });
        const state = rowState({
            resolving: false,
            run: { start: 'pending', infoHash: PACK, fileIdx: null },
            runStats: null,
            offer: offers[E5].best,
            offerStats: null,
        });
        expect(state.kind).toBe('cached');
        expect(canStartPreload(state)).toBe(false);
    });
});

// The pack as the Cache page lists it: E04 complete, E05 being preloaded.
const DIR = 'Show.S01.1080p.BluRay';
const packFiles = () => [
    { index: 3, path: `${DIR}/Show.S01E04.1080p.mkv`, length: 2 * GB, downloaded: 2 * GB, selected: true, video: true },
    { index: 4, path: `${DIR}/Show.S01E05.1080p.mkv`, length: 2 * GB, downloaded: GB / 2, selected: true, video: true },
    { index: 5, path: `${DIR}/Show.S01E06.1080p.mkv`, length: 2 * GB, downloaded: 0, selected: false, video: true },
];
const showMeta = { metaId: SHOW, type: 'series', name: 'Show', videoId: `${SHOW}:1:4`, season: 1, episode: 4, fileIdx: 3, metaTransportUrl: cinemeta.transportUrl };
const page = { type: 'series', name: 'Show', metaTransportUrl: cinemeta.transportUrl };
const videos = [4, 5, 6].map((n) => ({ id: `${SHOW}:1:${n}`, season: 1, episode: n }));

describe('episodeCacheOffers: which row a cached file is (the streams page\'s per-file match)', () => {
    it('finds each episode\'s own file of a pack tied to the title, with that file\'s bytes', () => {
        const offers = episodeCacheOffers({
            entries: [{ infoHash: PACK, pinned: true, state: 'live', meta: showMeta }],
            filesByHash: { [PACK]: packFiles() },
            metaId: SHOW,
            videos,
            evidence: {},
            page,
        });
        expect(offers[`${SHOW}:1:4`].best).toMatchObject({ infoHash: PACK, fileIdx: 3, complete: true, pinned: true });
        expect(offers[`${SHOW}:1:5`].best).toMatchObject({ infoHash: PACK, fileIdx: 4, complete: false, downloaded: GB / 2 });
        // Never selected, nothing on disk: not on this device.
        expect(offers[`${SHOW}:1:6`]).toBeUndefined();
    });

    it('ties a torrent with no record of the title through the stream it was preloaded for', () => {
        const entries = [{ infoHash: SINGLE, pinned: true, state: 'live' }];
        const filesByHash = { [SINGLE]: [{ index: 0, path: 'release.mkv', length: GB, downloaded: GB, selected: true, video: true }] };
        const without = episodeCacheOffers({ entries, filesByHash, metaId: SHOW, videos, evidence: {}, page });
        expect(without[E5]).toBeUndefined();
        const withRun = episodeCacheOffers({ entries, filesByHash, metaId: SHOW, videos, evidence: { [E5]: [{ infoHash: SINGLE, fileIdx: 0 }] }, page });
        expect(withRun[E5].best).toMatchObject({ infoHash: SINGLE, fileIdx: 0, complete: true });
        expect(withRun[`${SHOW}:1:4`]).toBeUndefined();
    });

    it('prefers a complete copy over a partial one', () => {
        const entries = [
            { infoHash: PACK, pinned: true, state: 'live', meta: showMeta },
            { infoHash: SINGLE, pinned: false, state: 'live' },
        ];
        const filesByHash = {
            [PACK]: packFiles(),
            [SINGLE]: [{ index: 0, path: 'Show.S01E05.WEB.mkv', length: GB, downloaded: GB, selected: true, video: true }],
        };
        const offers = episodeCacheOffers({ entries, filesByHash, metaId: SHOW, videos, evidence: { [E5]: [{ infoHash: SINGLE, fileIdx: 0 }] }, page });
        expect(offers[E5].best.infoHash).toBe(SINGLE);
        expect(offers[E5].all).toHaveLength(2);
    });
});

const MB = 1000 * 1000;
const stats = (over) => ({ engineState: 'live', streamLen: 500 * MB, streamProgress: 0.42, downloadSpeed: 3 * MB, peers: 12, swarmPaused: false, ...over });

describe('rowState and the menu item: no second download, the state said', () => {
    it('a row with nothing cached offers Preload', () => {
        const state = rowState({ resolving: false, run: null, runStats: null, offer: null, offerStats: null });
        expect(state.kind).toBe('none');
        expect(canStartPreload(state)).toBe(true);
        expect(menuItem(state)).toEqual({ key: 'PRELOAD_MENU', params: {}, disabled: false });
    });

    it('while the source is being found, the item says so and cannot start another', () => {
        const state = rowState({ resolving: true, run: null, runStats: null, offer: null, offerStats: null });
        expect(canStartPreload(state)).toBe(false);
        expect(menuItem(state)).toEqual({ key: 'PRELOAD_MENU_FINDING', params: {}, disabled: true });
    });

    it('a running preload shows its progress and cannot start another', () => {
        const state = rowState({ resolving: false, run: { start: 'ok', infoHash: PACK, fileIdx: 4 }, runStats: stats({}), offer: null, offerStats: null });
        expect(state.kind).toBe('running');
        expect(canStartPreload(state)).toBe(false);
        expect(menuItem(state)).toEqual({ key: 'PRELOAD_MENU_PROGRESS', params: { percent: 42 }, disabled: true });
    });

    it('a pinned download found in the cache (any source: this list, the player, the streams page) is running too', () => {
        const offer = { infoHash: PACK, fileIdx: 4, complete: false, pinned: true, downloaded: 1, total: 2 };
        const state = rowState({ resolving: false, run: null, runStats: null, offer, offerStats: stats({ engineState: 'paused' }) });
        expect(state.kind).toBe('running');
        expect(canStartPreload(state)).toBe(false);
        expect(menuItem(state)).toEqual({ key: 'PRELOAD_MENU_PAUSED', params: { percent: 42 }, disabled: true });
    });

    it('a complete file is Preloaded, from the cache or from the run while the listing catches up', () => {
        const offer = { infoHash: PACK, fileIdx: 3, complete: true, pinned: false, downloaded: 2, total: 2 };
        const cached = rowState({ resolving: false, run: null, runStats: null, offer, offerStats: null });
        expect(cached.kind).toBe('cached');
        expect(canStartPreload(cached)).toBe(false);
        expect(menuItem(cached)).toEqual({ key: 'PRELOAD_MENU_DONE', params: {}, disabled: true });
        // The stats said done before the next listing did.
        const behind = { infoHash: PACK, fileIdx: 4, complete: false, pinned: true, downloaded: 1, total: 2 };
        const ran = rowState({ resolving: false, run: { start: 'ok', infoHash: PACK, fileIdx: 4 }, runStats: stats({ streamProgress: 1 }), offer: behind, offerStats: null });
        expect(ran.kind).toBe('cached');
    });

    it('a finished preload whose file left the cache (removed on the Cached page) offers Preload again', () => {
        // Found live: the row kept "Preloaded" after the file was removed.
        const state = rowState({ resolving: false, run: { start: 'ok', infoHash: PACK, fileIdx: 4 }, runStats: stats({ streamProgress: 1 }), offer: null, offerStats: null });
        expect(state.kind).toBe('none');
        expect(canStartPreload(state)).toBe(true);
    });

    it('a failed preload can be started again', () => {
        const state = rowState({ resolving: false, run: { start: 'failed', startError: 'down' }, runStats: null, offer: null, offerStats: null });
        expect(state.kind).toBe('failed');
        expect(canStartPreload(state)).toBe(true);
        expect(menuItem(state).disabled).toBe(false);
    });

    it('a partial, unpinned leftover (a stream stopped half way) is not a preload: Preload finishes it', () => {
        const offer = { infoHash: PACK, fileIdx: 4, complete: false, pinned: false, downloaded: 1, total: 2 };
        const state = rowState({ resolving: false, run: null, runStats: null, offer, offerStats: null });
        expect(state.kind).toBe('none');
        expect(canStartPreload(state)).toBe(true);
    });
});

describe('the words', () => {
    it('every key the menu item and the toasts name exists in en-US.json', () => {
        const en = require('../../../packages/translations/en-US.json');
        const running = { kind: 'running', status: { phase: 'downloading', percent: 3 } };
        const paused = { kind: 'running', status: { phase: 'paused', percent: 3 } };
        const keys = [{ kind: 'none' }, { kind: 'resolving' }, running, paused, { kind: 'cached' }, { kind: 'failed' }].map((state) => menuItem(state).key);
        for (const key of [...keys, 'PRELOAD_MEDIA_DETAILS', 'PRELOAD_CANNOT_TOAST', 'PRELOAD_NO_ADDONS', 'PRELOAD_NO_SOURCE', 'PRELOAD_PICK_NOT_TORRENT', 'PRELOAD_NO_SERVER', 'PRELOAD_ON_DEVICE',
            'PRELOAD_SAME_SOURCE_NOT_TORRENT', 'PRELOAD_VIA_SAME_SOURCE', 'PRELOAD_VIA_WATCH_PICK']) {
            expect(typeof en[key]).toBe('string');
        }
    });
});

describe('detailsFile: what Media details reads', () => {
    it('is the cached file, else the running preload\'s once its file is known, else nothing', () => {
        const offer = { infoHash: PACK, fileIdx: 4, name: 'Show.S01E05.1080p.mkv', complete: false, pinned: true };
        expect(detailsFile({ kind: 'running' }, offer, null)).toEqual({ infoHash: PACK, fileIdx: 4, name: 'Show.S01E05.1080p.mkv' });
        expect(detailsFile({ kind: 'running' }, null, { infoHash: SINGLE, fileIdx: 0, start: 'ok', name: 'S01E05' })).toEqual({ infoHash: SINGLE, fileIdx: 0, name: 'S01E05' });
        expect(detailsFile({ kind: 'running' }, null, { infoHash: SINGLE, fileIdx: null, start: 'pending' })).toBe(null);
        expect(detailsFile({ kind: 'none' }, offer, null)).toBe(null);
    });
});
