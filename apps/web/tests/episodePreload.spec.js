// Copyright (C) 2017-2026 Smart code 203358507

// The episode list's Preload: which stream it downloads (the one Watch would
// play), what it says when there is no torrent to preload, and that a row
// already cached, preloading or looking for a source never starts a second
// download.

const {
    streamAddons,
    listedStream,
    watchingFor,
    resolvePreloadSource,
    episodeCacheOffers,
    rowState,
    menuItem,
    canStartPreload,
    detailsFile,
    episodeOnDevice,
    entriesToList,
    watchRanker,
    preloadPlan,
    sharedRun,
    nextVideoId,
    episodeEvidence,
    episodeCacheMeta,
    episodeNeedsRecord,
    removeAction,
    removeMenuItem,
    removeConfirm,
    withoutDownloads,
    ADDON_REQUEST_TIMEOUT_MS,
} = require('../src/routes/MetaDetails/VideosList/episodePreload');
const { describePreload } = require('../src/routes/Player/preloadStatus');
const { autoPickStream, presetForPreference } = {
    ...require('../src/routes/MetaDetails/StreamsList/streamQuality'),
    ...require('../src/routes/MetaDetails/StreamsList/autoPick'),
};
const { AUTO_PICK_SETTLE_MS, AUTO_PICK_MAX_WAIT_MS } = require('../src/routes/MetaDetails/StreamsList/autoPick');
const { audioContext } = require('../src/common/streamAudio');
// English wanted, a western title.
const ENG = audioContext({ want: { lang: 'eng', original: false } });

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

// The title's videos in the meta's order (the core's next_video walks these).
const SHOW_VIDEOS = [1, 2, 3, 4, 5, 6, 7].map((n) => ({ id: `${SHOW}:1:${n}`, season: 1, episode: n }));

const episode = (over = {}) => ({ id: E5, season: 1, episode: 5, title: 'The Wolf and the Lion', streams: [], lastStreamInfoHash: null, ...over });

// The streams page's ranking, as CuratedStreams calls it for an episode pick.
const ranker = (video, preference = 'quality') => (streams) => autoPickStream({
    streams,
    audio: ENG,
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

    it('includes legacy transports: the core asks them through its own legacy transport (review P3)', () => {
        expect(streamAddons([legacy], 'series', E5)).toEqual([legacy]);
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

    it('gives up on an addon that never answers after ADDON_REQUEST_TIMEOUT_MS, and says no addon answered', async () => {
        const video = episode();
        jest.setSystemTime(0);
        const pending = resolvePreloadSource({ video, type: 'series', addons: [torrentio], fetchStreams: () => new Promise(() => {}), rank: ranker(video) });
        await jest.advanceTimersByTimeAsync(ADDON_REQUEST_TIMEOUT_MS);
        await expect(pending).resolves.toEqual({ failure: 'noAnswer' });
    });

    it('when every addon fails, says no addon answered (review P3)', async () => {
        const { result } = await resolveWith(episode(), {
            [torrentio.transportUrl]: { delay: 10, fail: true },
            [debrid.transportUrl]: { delay: 20, fail: true },
        }, [torrentio, debrid]);
        expect(result).toEqual({ failure: 'noAnswer' });
    });

    it('breaks a tie by profile order, as Watch does, not by which addon answered first (review P2a, probe 3)', async () => {
        const slowFirst = { transportUrl: 'https://first.example/manifest.json', manifest: { types: ['series'], resources: ['stream'] } };
        const fastSecond = { transportUrl: 'https://second.example/manifest.json', manifest: { types: ['series'], resources: ['stream'] } };
        const s1 = { infoHash: '1'.repeat(40), fileIdx: 0, name: 'First\n1080p', description: 'Show.S01E05.1080p.WEB 💾 2 GB' };
        const s2 = { infoHash: '2'.repeat(40), fileIdx: 0, name: 'Second\n1080p', description: 'Show.S01E05.1080p.WEB 💾 2 GB' };
        const video = episode();
        const { result } = await resolveWith(video, {
            [slowFirst.transportUrl]: { delay: 300, streams: [s1] },
            [fastSecond.transportUrl]: { delay: 10, streams: [s2] },
        }, [slowFirst, fastSecond]);
        const watch = ranker(video)([listedStream(s1, slowFirst.transportUrl), listedStream(s2, fastSecond.transportUrl)]);
        expect(watch.entry.stream.infoHash).toBe(s1.infoHash);
        expect(result.stream.infoHash).toBe(s1.infoHash);
    });
});

// Review P1b: when the meta carries streams for the episode, the core shows
// THOSE (meta_streams) and asks no addon; Watch picks among them.
describe('resolvePreloadSource: the meta\'s own streams', () => {
    beforeEach(() => jest.useFakeTimers());
    afterEach(() => jest.useRealTimers());

    const META = cinemeta.transportUrl;
    const metaA = { infoHash: 'd'.repeat(40), fileIdx: 0, name: 'Meta\n1080p', description: 'Show.S01E05.1080p 💾 2 GB 👤 50' };
    const metaB = { infoHash: 'e'.repeat(40), fileIdx: 0, name: 'Meta\n720p', description: 'Show.S01E05.720p 💾 1 GB 👤 50' };
    const addonS = { infoHash: 'f'.repeat(40), fileIdx: 0, name: 'Torrentio\n1080p', description: 'Show.S01E05.1080p 💾 4 GB 👤 900' };
    const resolveMeta = async (video, addons, anchor = null) => {
        const fetchStreams = jest.fn(() => Promise.resolve([listedStream(addonS, torrentio.transportUrl)]));
        const result = resolvePreloadSource({ video, type: 'series', addons, fetchStreams, rank: ranker(video), metaTransportUrl: META, anchor, bingeMatch: coreBingeMatch, metaVideos: SHOW_VIDEOS });
        await jest.runAllTimersAsync();
        return { result: await result, fetchStreams };
    };

    it('ranks two or more meta streams and asks no addon (probe 2)', async () => {
        const video = episode({ streams: [metaA, metaB] });
        const { result, fetchStreams } = await resolveMeta(video, [torrentio]);
        const watch = ranker(video)([metaA, metaB].map((s) => listedStream(s, META)));
        expect(result.via).toBe('ranking');
        expect(result.stream.infoHash).toBe(watch.entry.stream.infoHash);
        expect(result.stream.addonTransportUrl).toBe(META);
        expect(fetchStreams).not.toHaveBeenCalled();
    });

    it('needs no stream addon for them (probe 2b)', async () => {
        const { result } = await resolveMeta(episode({ streams: [metaA, metaB] }), []);
        expect(result.stream.infoHash).toBe(metaA.infoHash);
    });

    it('the binge anchor applies among them when it came from the meta addon', async () => {
        const group = 'meta|720p';
        const video = episode({ streams: [metaA, { ...metaB, behaviorHints: { bingeGroup: group } }] });
        const anchor = { videoId: E4, stream: { infoHash: 'e'.repeat(40), fileIdx: 0, behaviorHints: { bingeGroup: group } }, streamTransportUrl: META };
        const { result } = await resolveMeta(video, [torrentio], anchor);
        expect(result.via).toBe('binge');
        expect(result.stream.infoHash).toBe(metaB.infoHash);
    });

    it('a YouTube video with no streams plays from YouTube: notTorrent, no addon asked', async () => {
        const { result, fetchStreams } = await resolveMeta(episode({ id: 'yt_id:UCchannel:dQw4w9WgXcQ', streams: [] }), [torrentio]);
        expect(result).toEqual({ failure: 'notTorrent', via: 'own' });
        expect(fetchStreams).not.toHaveBeenCalled();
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
    const result = resolvePreloadSource({ video, type: 'series', addons, fetchStreams, rank: ranker(video), anchor, bingeMatch: coreBingeMatch, metaVideos: SHOW_VIDEOS });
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
            video, type: 'series', addons: [torrentio], rank: ranker(video), anchor: anchorOf(), bingeMatch: failing, metaVideos: SHOW_VIDEOS,
            fetchStreams: (addon) => Promise.resolve([singleStream, packE5].map((s) => listedStream(s, addon.transportUrl))),
        });
        await jest.runAllTimersAsync();
        const result = await pending;
        expect(result.via).toBe('ranking');
        expect(error).toHaveBeenCalled();
        error.mockRestore();
    });

    // Review round 2 P2-3: the player follows the binge group one episode
    // at a time (next_video of the one playing); an episode further out is
    // chained from whatever the episodes before it played, so ranking it is
    // what Watch would do.
    it('applies only to the episode right after the anchor; further out it ranks', async () => {
        const E6 = `${SHOW}:1:6`;
        const answers = { [torrentio.transportUrl]: [singleStream, packE5] };
        const next = await resolveFrom(episode(), anchorOf(), answers, [torrentio]);
        expect(next.result.via).toBe('binge');
        const further = await resolveFrom(episode({ id: E6, episode: 6 }), anchorOf(), answers, [torrentio]);
        expect(further.result.via).toBe('ranking');
        expect(further.result.stream.infoHash).toBe(SINGLE);
        expect(coreBingeMatch).not.toHaveBeenCalled();
    });

    it('nextVideoId is the core\'s next_video: the next in the meta\'s order, never from a season into the specials', () => {
        const metaVideos = [
            { id: 'x:1:1', season: 1, episode: 1 }, { id: 'x:1:2', season: 1, episode: 2 },
            { id: 'x:0:1', season: 0, episode: 1 }, { id: 'x:2:1', season: 2, episode: 1 },
        ];
        expect(nextVideoId(metaVideos, 'x:1:1')).toBe('x:1:2');
        expect(nextVideoId(metaVideos, 'x:1:2')).toBe(null);
        expect(nextVideoId(metaVideos, 'x:0:1')).toBe('x:2:1');
        expect(nextVideoId(metaVideos, 'x:2:1')).toBe(null);
        expect(nextVideoId(metaVideos, 'missing')).toBe(null);
    });

    it('an anchor without the meta\'s videos fails loud', async () => {
        await expect(resolvePreloadSource({ video: episode(), type: 'series', addons: [torrentio], fetchStreams: () => Promise.resolve([]), rank: ranker(episode()), anchor: anchorOf(), bingeMatch: coreBingeMatch }))
            .rejects.toThrow(/metaVideos/);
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
        expect(state.kind).toBe('preloaded');
        expect(canStartPreload(state)).toBe(false);
    });
});

// Review P2b and the Watch-inputs note: Preload's ranking is fed the way the
// streams page feeds Watch (StreamsList -> useCachedStreams ->
// CuratedStreams), from the same raw data: the cache listing, the addon
// streams just fetched, the remembered stream, the viewer's settings.
describe('Preload ranks with Watch\'s own inputs', () => {
    const { matchCachedEpisode } = require('../src/routes/MetaDetails/StreamsList/cachedEpisodeMatch');
    const { onDeviceShare } = require('../src/routes/MetaDetails/StreamsList/streamQuality');
    const cached = 'c'.repeat(40);
    const sCached = { infoHash: cached, fileIdx: 0, name: 'T\n1080p', description: 'Show.S01E05.1080p 💾 2 GB 👤 3' };
    const sBig = { infoHash: '9'.repeat(40), fileIdx: 0, name: 'T\n1080p', description: 'Show.S01E05.1080p 💾 2 GB 👤 900' };
    // Tied to the title only by an addon listing it for this episode (no sidecar).
    const entries = [{ infoHash: cached, pinned: false, state: 'live' }];
    const filesByHash = { [cached]: [{ index: 0, path: 'Show.S01E05.1080p.mkv', length: 2 * GB, downloaded: 2 * GB, selected: true, video: true }] };
    const video = { id: E5, season: 1, episode: 5, streams: [], lastStreamInfoHash: null };
    const showPage = { type: 'series', name: 'Show', metaTransportUrl: null };

    it('a cached copy tied only by the fetched streams counts as on this device, as on the streams page (probe 4)', () => {
        const listed = [sBig, sCached].map((s) => listedStream(s, torrentio.transportUrl));
        const hook = episodeOnDevice({ entries, filesByHash, metaId: SHOW, video, streams: listed, page: showPage });
        const page = matchCachedEpisode({ entries, filesByHash, metaId: SHOW, videoId: E5, season: 1, episode: 5, addonStreams: listed, page: showPage });
        expect(hook).toEqual(page);
        expect(hook).toHaveLength(1);
        expect(entriesToList(entries, SHOW, listed, {})).toEqual(entries);
        expect(entriesToList(entries, SHOW, listed, filesByHash)).toEqual([]);
    });

    it('so under Fastest start it picks the copy already here, not a second download', async () => {
        jest.useFakeTimers();
        const screen = { hdr: false, resolutionHeight: 1080 };
        const lastStream = null;
        // Watch: CuratedStreams' autoPickStream call with StreamsList's inputs.
        const listed = [sBig, sCached].map((s) => listedStream(s, torrentio.transportUrl));
        const onPage = matchCachedEpisode({ entries, filesByHash, metaId: SHOW, videoId: E5, season: 1, episode: 5, addonStreams: listed, page: showPage });
        const watch = autoPickStream({
            streams: listed, audio: ENG, colourOf: undefined,
            watching: lastStream, preset: presetForPreference('speed'), screen, onDevice: onDeviceShare(onPage),
        });
        // Preload: the hook's ranker over what the addon answered.
        const rank = watchRanker({
            audioOf: () => ENG, colourOf: undefined, watching: watchingFor(video), preset: presetForPreference('speed'), screen,
            onDeviceOf: (streams) => episodeOnDevice({ entries, filesByHash, metaId: SHOW, video, streams, page: showPage }),
        });
        const pending = resolvePreloadSource({ video, type: 'series', addons: [torrentio], fetchStreams: () => Promise.resolve(listed), rank });
        await jest.runAllTimersAsync();
        const result = await pending;
        jest.useRealTimers();
        expect(watch.entry.stream.infoHash).toBe(cached);
        expect(result.stream.infoHash).toBe(cached);
    });
});

// Review round 2 P1: Preload took the binge match, Watch (the streams page's
// auto-pick) ranked another stream and played it, so the preload was wasted.
// One rule at the owner: a complete copy of the episode kept on this device
// (pinned: preloaded, or kept on the Cached page) is what Watch plays.
describe('Watch plays the copy Preload kept', () => {
    const { matchCachedEpisode } = require('../src/routes/MetaDetails/StreamsList/cachedEpisodeMatch');
    const { onDeviceShare, keptOnDevice } = require('../src/routes/MetaDetails/StreamsList/streamQuality');
    const WEB = 'torrentio|1080p|WEB';
    const E6 = `${SHOW}:1:6`;
    const web6 = { infoHash: '5'.repeat(40), fileIdx: 0, name: 'T\n1080p', description: 'Show.S01E06.1080p.WEB 💾 1.5 GB 👤 200', behaviorHints: { bingeGroup: WEB } };
    const bluray6 = { infoHash: '6'.repeat(40), fileIdx: 0, name: 'T\n1080p', description: 'Show.S01E06.1080p.BluRay 💾 6 GB 👤 500', behaviorHints: { bingeGroup: 'torrentio|1080p|BluRay' } };
    const uhd6 = { infoHash: '4'.repeat(40), fileIdx: 0, name: 'T\n4K', description: 'Show.S01E06.2160p.HDR.WEB 💾 9 GB 👤 300', behaviorHints: { bingeGroup: 'torrentio|4k|HDR' } };
    const listed = [uhd6, bluray6, web6].map((s) => listedStream(s, torrentio.transportUrl));
    const video = { id: E6, season: 1, episode: 6, streams: [], lastStreamInfoHash: null };
    const anchor = { videoId: E5, streamTransportUrl: torrentio.transportUrl, stream: { infoHash: '7'.repeat(40), fileIdx: 0, name: 'T\n1080p', description: 'Show.S01E05.1080p.WEB', behaviorHints: { bingeGroup: WEB } } };
    const metaVideos = [4, 5, 6, 7].map((n) => ({ id: `${SHOW}:1:${n}`, season: 1, episode: n }));
    const showPage = { type: 'series', name: 'Show', metaTransportUrl: null };
    const screen = { hdr: false, resolutionHeight: 1080 };
    const onDeviceWith = (pinned) => matchCachedEpisode({
        entries: [{ infoHash: web6.infoHash, pinned, state: 'live' }],
        filesByHash: { [web6.infoHash]: [{ index: 0, path: 'Show.S01E06.1080p.WEB.mkv', length: GB, downloaded: GB, selected: true, video: true }] },
        metaId: SHOW, videoId: E6, season: 1, episode: 6, addonStreams: listed, page: showPage,
    });
    // CuratedStreams' autoPickStream call, with useCachedStreams' list.
    const watch = (cached) => autoPickStream({
        streams: listed, audio: ENG, colourOf: undefined, watching: null, preset: presetForPreference('quality'), screen,
        onDevice: onDeviceShare(cached), kept: keptOnDevice(cached),
    });

    it('Preload and the ranking disagree; once the preloaded copy is complete and kept, Watch plays it', async () => {
        jest.useFakeTimers();
        const pending = resolvePreloadSource({
            video, type: 'series', addons: [torrentio], fetchStreams: () => Promise.resolve(listed), rank: ranker(video),
            anchor, bingeMatch: coreBingeMatch, metaVideos,
        });
        await jest.runAllTimersAsync();
        const preload = await pending;
        jest.useRealTimers();
        expect(preload).toMatchObject({ via: 'binge', stream: { infoHash: web6.infoHash } });
        // Nothing on the device: Watch ranks, and ranks another stream.
        expect(watch([]).entry.stream.infoHash).not.toBe(web6.infoHash);
        // The preload done and kept: Watch plays it.
        expect(watch(onDeviceWith(true)).entry.stream.infoHash).toBe(web6.infoHash);
    });

    it('only a kept, complete copy: one nobody kept, or still downloading, leaves Watch to its ranking', () => {
        const ranked = watch([]).entry.stream.infoHash;
        expect(watch(onDeviceWith(false)).entry.stream.infoHash).toBe(ranked);
        const partial = onDeviceWith(true).map((offer) => ({ ...offer, downloaded: offer.total / 2 }));
        expect(watch(partial).entry.stream.infoHash).toBe(ranked);
    });

    // Review round 3 P2: many addons leave fileIdx out (the engine picks the
    // file). The cached offers are already this episode's file, so a stream
    // of a torrent with a kept offer for this episode is the kept copy.
    it('a stream without fileIdx plays the kept copy of its torrent for this episode', () => {
        const noIdx = (stream) => { const { fileIdx, ...rest } = stream; return rest; };
        const bare = [uhd6, bluray6, web6].map((s) => listedStream(noIdx(s), torrentio.transportUrl));
        const watchBare = (cached) => autoPickStream({
            streams: bare, audio: ENG, colourOf: undefined, watching: null, preset: presetForPreference('quality'), screen,
            onDevice: onDeviceShare(cached), kept: keptOnDevice(cached),
        });
        expect(watchBare([]).entry.stream.infoHash).not.toBe(web6.infoHash);
        expect(watchBare(onDeviceWith(true)).entry.stream.infoHash).toBe(web6.infoHash);
        // Still only a kept, complete copy.
        expect(watchBare(onDeviceWith(false)).entry.stream.infoHash).not.toBe(web6.infoHash);
        // A stream that names ANOTHER file of the torrent is not this copy.
        expect(keptOnDevice(onDeviceWith(true))({ infoHash: web6.infoHash, fileIdx: 7 })).toBe(false);
    });

    // Review round 5 P2: a stream with no fileIdx plays whatever the engine
    // picks (`/{ih}/-1`: the largest media file), and the kept offer's file
    // was not always this title's. It is the kept copy only when the offer's
    // file is provably this title's AND it is the file the engine plays.
    describe('a stream that names no file is the kept copy only when that is provably what plays', () => {
        const T = torrentio.transportUrl;
        const pick = (streams, cached) => autoPickStream({
            streams, audio: ENG, colourOf: undefined, watching: null, preset: presetForPreference('quality'), screen,
            onDevice: onDeviceShare(cached), kept: keptOnDevice(cached),
        });

        it('a collection pack kept for movie A is not movie B\'s kept copy (its offer file is only the torrent\'s selection)', () => {
            const PACK = 'c'.repeat(40);
            const entries = [{ infoHash: PACK, pinned: true, state: 'live', fileIdx: 0, downloaded: 4 * GB, total: 4 * GB, name: 'Trilogy',
                meta: { metaId: 'ttA', type: 'movie', name: 'Movie A', videoId: null, fileIdx: 0 } }];
            const filesByHash = { [PACK]: [
                { index: 0, path: 'Trilogy/Movie.A.2001.1080p.mkv', length: 4 * GB, downloaded: 4 * GB, selected: true, video: true },
                { index: 1, path: 'Trilogy/Movie.B.2003.1080p.mkv', length: 4 * GB, downloaded: 0, selected: false, video: true },
            ] };
            const streams = [
                { infoHash: PACK, name: 'T\n720p', description: 'Trilogy.720p.FRENCH 💾 12 GB 👤 5', behaviorHints: { filename: 'Movie.B.2003.720p.mkv' } },
                { infoHash: '9'.repeat(40), fileIdx: 0, name: 'T\n1080p', description: 'Movie.B.2003.1080p.WEB 💾 2 GB 👤 900' },
            ].map((s) => listedStream(s, T));
            const cached = matchCachedEpisode({ entries, filesByHash, metaId: 'ttB', videoId: 'ttB', addonStreams: streams,
                page: { type: 'movie', name: 'Movie B', metaTransportUrl: null } });
            expect(keptOnDevice(cached)(streams[0])).toBe(false);
            expect(pick(streams, cached).entry.stream.infoHash).toBe('9'.repeat(40));
        });

        it('a movie torrent recorded for this movie, whose movie is what the engine plays, is the kept copy', () => {
            const ONE = 'd'.repeat(40);
            const entries = [{ infoHash: ONE, pinned: true, state: 'live', fileIdx: 1, downloaded: 2 * GB, total: 2 * GB, name: 'Movie.B',
                meta: { metaId: 'ttB', type: 'movie', name: 'Movie B', videoId: null, fileIdx: 1 } }];
            const filesByHash = { [ONE]: [
                { index: 0, path: 'Movie.B/sample.mkv', length: 50 * MB, downloaded: 0, selected: false, video: true },
                { index: 1, path: 'Movie.B/Movie.B.2003.720p.FRENCH.mkv', length: 2 * GB, downloaded: 2 * GB, selected: true, video: true },
            ] };
            const streams = [
                { infoHash: ONE, name: 'T\n720p', description: 'Movie.B.720p.FRENCH 💾 2 GB 👤 5' },
                { infoHash: '9'.repeat(40), fileIdx: 0, name: 'T\n1080p', description: 'Movie.B.2003.1080p.WEB 💾 2 GB 👤 900' },
            ].map((s) => listedStream(s, T));
            const cached = matchCachedEpisode({ entries, filesByHash, metaId: 'ttB', videoId: 'ttB', addonStreams: streams,
                page: { type: 'movie', name: 'Movie B', metaTransportUrl: null } });
            expect(keptOnDevice(cached)(streams[0])).toBe(true);
            expect(pick(streams, cached).entry.stream.infoHash).toBe(ONE);
        });

        const SP = 'a'.repeat(40);
        const seriesCached = (e3Length, streams) => matchCachedEpisode({
            entries: [{ infoHash: SP, pinned: true, state: 'live', meta: { metaId: SHOW, type: 'series', name: 'Show', videoId: `${SHOW}:1:1`, season: 1, episode: 1, fileIdx: 0 } }],
            filesByHash: { [SP]: [
                { index: 0, path: 'S/Show.S01E01.mkv', length: GB, downloaded: GB, selected: true, video: true },
                { index: 1, path: 'S/Show.S01E02.mkv', length: 3 * GB, downloaded: 0, selected: false, video: true },
                { index: 2, path: 'S/Show.S01E03.mkv', length: e3Length, downloaded: e3Length, selected: false, video: true },
            ] },
            metaId: SHOW, videoId: `${SHOW}:1:3`, season: 1, episode: 3, addonStreams: streams, page: showPage,
        });
        const e3Streams = (extra = {}) => [
            { infoHash: SP, name: 'T\n720p', description: 'Show.S01.720p 💾 5 GB 👤 5', ...extra },
            { infoHash: '8'.repeat(40), fileIdx: 0, name: 'T\n1080p', description: 'Show.S01E03.1080p.WEB 💾 2 GB 👤 900' },
        ].map((s) => listedStream(s, T));

        it('a pack whose E03 is complete is not E03\'s kept copy when the engine would play the larger E02', () => {
            const streams = e3Streams();
            const cached = seriesCached(GB, streams);
            expect(cached.map((offer) => offer.fileIdx)).toEqual([2]);
            expect(keptOnDevice(cached)(streams[0])).toBe(false);
            expect(pick(streams, cached).entry.stream.infoHash).toBe('8'.repeat(40));
        });

        it('the same pack is E03\'s kept copy when E03 is the file the engine plays', () => {
            const streams = e3Streams();
            expect(keptOnDevice(seriesCached(4 * GB, streams))(streams[0])).toBe(true);
        });

        it('a fileMustInclude stream plays the first matching file, which the offers cannot prove: not credited', () => {
            const streams = e3Streams({ fileMustInclude: ['S01E03'] });
            expect(keptOnDevice(seriesCached(4 * GB, streams))(streams[0])).toBe(false);
        });
    });

    it('the cached offers say whether their torrent is kept', () => {
        expect(onDeviceWith(true)[0].pinned).toBe(true);
        expect(onDeviceWith(false)[0].pinned).toBe(false);
    });

    it('Preload\'s own ranking follows the same rule (watchRanker)', () => {
        const rank = watchRanker({
            audioOf: () => ENG, colourOf: undefined, watching: null, preset: presetForPreference('quality'), screen,
            onDeviceOf: () => onDeviceWith(true),
        });
        expect(rank(listed).entry.stream.infoHash).toBe(web6.infoHash);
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
        const offer = { infoHash: PACK, fileIdx: 4, complete: false, pinned: true, selected: true, downloaded: 1, total: 2 };
        const state = rowState({ resolving: false, run: null, runStats: null, offer, offerStats: stats({ engineState: 'paused' }) });
        expect(state.kind).toBe('running');
        expect(canStartPreload(state)).toBe(false);
        expect(menuItem(state)).toEqual({ key: 'PRELOAD_MENU_PAUSED', params: { percent: 42 }, disabled: true });
    });

    it('a complete, pinned file is Preloaded, from the cache or from the run while the listing catches up', () => {
        const offer = { infoHash: PACK, fileIdx: 3, complete: true, pinned: true, selected: true, downloaded: 2, total: 2 };
        const preloaded = rowState({ resolving: false, run: null, runStats: null, offer, offerStats: null });
        expect(preloaded.kind).toBe('preloaded');
        expect(canStartPreload(preloaded)).toBe(false);
        expect(menuItem(preloaded)).toEqual({ key: 'PRELOAD_MENU_DONE', params: {}, disabled: true });
        // The stats said done before the next listing did.
        const behind = { infoHash: PACK, fileIdx: 4, complete: false, pinned: true, selected: true, downloaded: 1, total: 2 };
        const ran = rowState({ resolving: false, run: { start: 'ok', infoHash: PACK, fileIdx: 4 }, runStats: stats({ streamProgress: 1 }), offer: behind, offerStats: null });
        expect(ran.kind).toBe('preloaded');
    });

    // Round 3 (Michael: "only mark preloaded episodes, previous ones could be
    // marked as on disk"): a file in the cache that nobody kept is On disk.
    it('a complete file nobody pinned (an episode watched before) is On disk, and Preload stays offered', () => {
        const offer = { infoHash: PACK, fileIdx: 3, complete: true, pinned: false, selected: true, downloaded: 2, total: 2 };
        const state = rowState({ resolving: false, run: null, runStats: null, offer, offerStats: null });
        expect(state.kind).toBe('onDisk');
        expect(canStartPreload(state)).toBe(true);
        expect(menuItem(state)).toEqual({ key: 'PRELOAD_MENU', params: {}, disabled: false });
    });

    it('a finished run whose file the listing shows unpinned (unkept on the Cached page) is On disk, not Preloaded', () => {
        const offer = { infoHash: PACK, fileIdx: 4, complete: true, pinned: false, selected: true, downloaded: 2, total: 2 };
        const state = rowState({ resolving: false, run: { start: 'ok', infoHash: PACK, fileIdx: 4 }, runStats: stats({ streamProgress: 1 }), offer, offerStats: null });
        expect(state.kind).toBe('onDisk');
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

    it('a pinned pack\'s file that is not selected is not downloading, whatever bytes it holds', () => {
        // Review P1a: the next episode of a preloaded pack sat at "Preloading 0%".
        const offer = { infoHash: PACK, fileIdx: 5, complete: false, pinned: true, selected: false, downloaded: 40 * MB, total: 2 * GB };
        const state = rowState({ resolving: false, run: null, runStats: null, offer, offerStats: stats({ streamProgress: 0.02 }) });
        // Its own bytes are on the device, kept, not fetched: On disk.
        expect(state.kind).toBe('onDisk');
        expect(canStartPreload(state)).toBe(true);
    });

    it('after preloading E01 of a pack, E02 (only the shared last piece of E01) has no offer and can be preloaded (review probe 1)', () => {
        const share = 3 * 1024 * 1024;
        const files = [
            { index: 0, path: 'Show.S01/Show.S01E01.1080p.mkv', length: 2 * GB, downloaded: 2 * GB, selected: true, video: true, sharedPieceBytes: share },
            { index: 1, path: 'Show.S01/Show.S01E02.1080p.mkv', length: 2 * GB, downloaded: 1500 * 1024, selected: false, video: true, sharedPieceBytes: share },
            { index: 2, path: 'Show.S01/Show.S01E03.1080p.mkv', length: 2 * GB, downloaded: 0, selected: false, video: true, sharedPieceBytes: share },
        ];
        const meta = { metaId: SHOW, type: 'series', name: 'Show', videoId: `${SHOW}:1:1`, season: 1, episode: 1, fileIdx: 0 };
        const three = [1, 2, 3].map((n) => ({ id: `${SHOW}:1:${n}`, season: 1, episode: n }));
        const offers = episodeCacheOffers({ entries: [{ infoHash: PACK, pinned: true, state: 'live', meta }], filesByHash: { [PACK]: files }, metaId: SHOW, videos: three, evidence: {}, page });
        expect(Object.keys(offers)).toEqual([`${SHOW}:1:1`]);
        expect(offers[`${SHOW}:1:1`].best.selected).toBe(true);
        const e2 = rowState({ resolving: false, run: null, runStats: null, offer: offers[`${SHOW}:1:2`]?.best ?? null, offerStats: null });
        expect(e2.kind).toBe('none');
    });

    it('a partial, unpinned leftover (a stream stopped half way) is On disk: Preload keeps and finishes it', () => {
        const offer = { infoHash: PACK, fileIdx: 4, complete: false, pinned: false, selected: true, downloaded: 1, total: 2 };
        const state = rowState({ resolving: false, run: null, runStats: null, offer, offerStats: null });
        expect(state.kind).toBe('onDisk');
        expect(canStartPreload(state)).toBe(true);
    });
});

describe('preloadPlan: what Preload does for a row', () => {
    const onDiskOffer = { infoHash: PACK, fileIdx: 3, complete: true, pinned: false, selected: true, downloaded: 2, total: 2 };

    it('an On disk row pins the copy already here: no source to find, nothing else downloaded', () => {
        expect(preloadPlan({ state: { kind: 'onDisk' }, offer: onDiskOffer, videoId: E5, nextEpisode: null }))
            .toEqual({ pin: { infoHash: PACK, fileIdx: 3 } });
    });

    it('a row with nothing here finds its source', () => {
        expect(preloadPlan({ state: { kind: 'none' }, offer: null, videoId: E5, nextEpisode: null })).toEqual({ resolve: true });
        expect(preloadPlan({ state: { kind: 'failed' }, offer: null, videoId: E5, nextEpisode: null })).toEqual({ resolve: true });
    });

    it('in the player, the next episode is the player\'s own preload (one download, one state), whatever is on disk', () => {
        const nextEpisode = { videoId: E5, run: null, stats: null, canStart: true };
        expect(preloadPlan({ state: { kind: 'none' }, offer: null, videoId: E5, nextEpisode })).toEqual({ delegate: true });
        expect(preloadPlan({ state: { kind: 'onDisk' }, offer: onDiskOffer, videoId: E5, nextEpisode })).toEqual({ delegate: true });
        // Another episode, or a next episode the player cannot preload (no torrent): the list's own way.
        expect(preloadPlan({ state: { kind: 'none' }, offer: null, videoId: `${SHOW}:1:6`, nextEpisode })).toEqual({ resolve: true });
        expect(preloadPlan({ state: { kind: 'none' }, offer: null, videoId: E5, nextEpisode: { ...nextEpisode, canStart: false } })).toEqual({ resolve: true });
    });
});

describe('the player\'s next-episode preload on the drawer\'s row', () => {
    it('the row shows exactly what the next-episode ring shows, and starts nothing while it runs', () => {
        const playerRun = { start: 'ok', infoHash: PACK, fileIdx: 4 };
        const playerStats = stats({ streamProgress: 0.37 });
        const nextEpisode = { videoId: E5, run: playerRun, stats: playerStats, canStart: false };
        const own = { run: null, runStats: null };
        const input = sharedRun({ videoId: E5, own, nextEpisode });
        expect(input).toEqual({ run: playerRun, runStats: playerStats });
        const state = rowState({ resolving: false, ...input, offer: null, offerStats: null });
        expect(state.kind).toBe('running');
        expect(state.status).toEqual(describePreload(playerRun, playerStats));
        expect(canStartPreload(state)).toBe(false);
        // Other rows keep their own.
        expect(sharedRun({ videoId: `${SHOW}:1:6`, own, nextEpisode })).toBe(own);
        // No player run yet: the row's own.
        expect(sharedRun({ videoId: E5, own, nextEpisode: { ...nextEpisode, run: null } })).toBe(own);
    });

    it('once the player\'s preload finishes, the row is Preloaded (its torrent is tied to the episode like the list\'s own runs)', () => {
        // Found live (round 3 drawer check): the ring said ready while the
        // drawer's row went blank, as the player's torrent had no record of
        // the title and only the list's own runs counted as evidence.
        const playerRun = { start: 'ok', infoHash: SINGLE, fileIdx: 0 };
        const nextEpisode = { videoId: E5, run: playerRun, stats: stats({ streamProgress: 1 }), canStart: false };
        const evidence = episodeEvidence({ videos, runs: {}, nextEpisode });
        expect(evidence[E5]).toEqual([{ infoHash: SINGLE, fileIdx: 0 }]);
        const entries = [{ infoHash: SINGLE, pinned: true, state: 'live' }];
        const filesByHash = { [SINGLE]: [{ index: 0, path: 'release.mkv', length: GB, downloaded: GB, selected: true, video: true }] };
        const offers = episodeCacheOffers({ entries, filesByHash, metaId: SHOW, videos, evidence, page });
        const state = rowState({ resolving: false, ...sharedRun({ videoId: E5, own: { run: null, runStats: null }, nextEpisode }), offer: offers[E5]?.best ?? null, offerStats: null });
        expect(state.kind).toBe('preloaded');
    });

    it('the record a preload leaves (the list\'s or the player\'s) ties its torrent to the episode on every page', () => {
        // Found live: after the player preloaded the next episode, the series
        // page could not tell which episode the torrent was (no record, a
        // file name that does not name the show).
        const metaItem = { id: SHOW, name: 'Show', poster: 'p.jpg', background: null, logo: null, releaseInfo: '2011-' };
        const meta = episodeCacheMeta({
            metaItem, metaId: SHOW, type: 'series', video: { id: E5, season: 1, episode: 5 },
            metaTransportUrl: cinemeta.transportUrl, streamTransportUrl: torrentio.transportUrl, fileIdx: 0,
        });
        expect(meta).toEqual({
            metaId: SHOW, type: 'series', name: 'Show', poster: 'p.jpg', background: null, logo: null, year: '2011-',
            videoId: E5, season: 1, episode: 5,
            metaTransportUrl: cinemeta.transportUrl, streamTransportUrl: torrentio.transportUrl, fileIdx: 0,
        });
        const entries = [{ infoHash: SINGLE, pinned: true, state: 'live', meta }];
        const filesByHash = { [SINGLE]: [{ index: 0, path: 'release.mkv', length: GB, downloaded: GB, selected: true, video: true }] };
        // The series page: no run, no evidence, only the record.
        const offers = episodeCacheOffers({ entries, filesByHash, metaId: SHOW, videos, evidence: {}, page });
        expect(offers[E5].best).toMatchObject({ infoHash: SINGLE, fileIdx: 0, complete: true, pinned: true });
        expect(Object.keys(offers)).toEqual([E5]);
        // A movie-like id (the video is the title): no videoId, no episode.
        const movie = episodeCacheMeta({ metaItem: null, metaId: SHOW, type: 'movie', video: { id: SHOW }, metaTransportUrl: null, streamTransportUrl: null, fileIdx: null });
        expect(movie).toMatchObject({ name: '', poster: null, videoId: null, season: null, episode: null });
    });

    it('a pack\'s record keeps the episode played from it: a preload of another episode writes none (review round 2 P2-1)', () => {
        // The pack was played at E04 (its record says so); preloading E05 of
        // the same pack must not rewrite it, or the Cached page's Play and
        // "Find another source" open E05, an episode nobody watched.
        const entries = [{ infoHash: PACK, pinned: true, state: 'live', meta: showMeta }];
        expect(episodeNeedsRecord(entries, PACK.toUpperCase(), SHOW)).toBe(false);
        // The record still names E04's file, and E04 stays found by it.
        const offers = episodeCacheOffers({ entries, filesByHash: { [PACK]: packFiles() }, metaId: SHOW, videos, evidence: {}, page });
        expect(offers[`${SHOW}:1:4`].best).toMatchObject({ infoHash: PACK, fileIdx: 3 });
        // A torrent with no record of this title gets one: new, or recorded
        // as another title.
        expect(episodeNeedsRecord(entries, SINGLE, SHOW)).toBe(true);
        expect(episodeNeedsRecord([{ infoHash: SINGLE, meta: { ...showMeta, metaId: 'tt0000001' } }], SINGLE, SHOW)).toBe(true);
        expect(episodeNeedsRecord([{ infoHash: SINGLE, meta: null }], SINGLE, SHOW)).toBe(true);
    });

    it('evidence: the episode\'s own torrent stream, the list\'s run and the player\'s run; never a failed run', () => {
        const ownStream = { infoHash: OTHER, fileIdx: 2 };
        const withOwn = videos.map((video) => (video.id === E5 ? { ...video, streams: [ownStream] } : video));
        const runs = { [E5]: { start: 'ok', infoHash: PACK, fileIdx: 4 } };
        const nextEpisode = { videoId: E5, run: { start: 'pending', infoHash: SINGLE, fileIdx: null }, stats: null, canStart: false };
        expect(episodeEvidence({ videos: withOwn, runs, nextEpisode })[E5]).toEqual([
            ownStream,
            { infoHash: PACK, fileIdx: 4 },
            { infoHash: SINGLE },
        ]);
        const failed = { videoId: E5, run: { start: 'failed', infoHash: SINGLE, fileIdx: null }, stats: null, canStart: true };
        expect(episodeEvidence({ videos, runs: {}, nextEpisode: failed })[E5]).toBeUndefined();
        // Outside the player there is no next-episode preload.
        expect(episodeEvidence({ videos, runs: {}, nextEpisode: null })).toEqual({});
    });
});

describe('removeAction: Remove from device', () => {
    const E4 = `${SHOW}:1:4`;
    const single = { infoHash: SINGLE, fileIdx: 0, complete: true, pinned: false, selected: true, downloaded: GB, total: GB };
    const singleFiles = { [SINGLE]: [{ index: 0, path: 'Show.S01E05.WEB.mkv', length: GB, downloaded: GB, selected: true, video: true }] };

    it('is offered for an episode on the device in both states, and removes its download', () => {
        for (const kind of ['onDisk', 'preloaded']) {
            expect(removeAction({ videoId: E5, state: { kind }, all: [single], filesByHash: singleFiles, playing: null }))
                .toEqual({ infoHashes: [SINGLE], others: 0 });
        }
    });

    it('is not offered when nothing of it is on the device, or while it downloads', () => {
        for (const kind of ['none', 'resolving', 'running', 'failed']) {
            expect(removeAction({ videoId: E5, state: { kind }, all: [], filesByHash: {}, playing: null })).toBe(null);
        }
    });

    it('says how many other videos the same download holds on the device (a pack goes as a whole)', () => {
        const e4 = { infoHash: PACK, fileIdx: 3, complete: true, pinned: true, selected: true, downloaded: 2 * GB, total: 2 * GB };
        // E04 complete, E05 half, E06 nothing: E04's removal takes E05's bytes too.
        expect(removeAction({ videoId: E4, state: { kind: 'preloaded' }, all: [e4], filesByHash: { [PACK]: packFiles() }, playing: null }))
            .toEqual({ infoHashes: [PACK], others: 1 });
    });

    it('is refused for the episode playing now, and for any episode in the download playing now', () => {
        expect(removeAction({ videoId: E5, state: { kind: 'onDisk' }, all: [single], filesByHash: singleFiles, playing: { videoId: E5, infoHash: OTHER } }))
            .toEqual({ refuse: 'playing' });
        const e4 = { infoHash: PACK, fileIdx: 3, complete: true, pinned: true, selected: true, downloaded: 2 * GB, total: 2 * GB };
        expect(removeAction({ videoId: E4, state: { kind: 'preloaded' }, all: [e4], filesByHash: { [PACK]: packFiles() }, playing: { videoId: E5, infoHash: PACK.toUpperCase() } }))
            .toEqual({ refuse: 'sameDownload' });
        // Something else playing: removable.
        expect(removeAction({ videoId: E4, state: { kind: 'preloaded' }, all: [e4], filesByHash: { [PACK]: packFiles() }, playing: { videoId: E5, infoHash: SINGLE } }))
            .toEqual({ infoHashes: [PACK], others: 1 });
    });

    it('names its menu item with what goes with it', () => {
        expect(removeMenuItem({ infoHashes: [SINGLE], others: 0 })).toEqual({ key: 'REMOVE_FROM_DEVICE', params: {} });
        expect(removeMenuItem({ infoHashes: [PACK], others: 3 })).toEqual({ key: 'REMOVE_FROM_DEVICE_WITH_OTHERS', params: { count: 3 } });
        expect(removeMenuItem({ refuse: 'playing' })).toEqual({ key: 'REMOVE_FROM_DEVICE', params: {} });
        expect(removeMenuItem(null)).toBe(null);
    });

    // Review round 2 P3 (probe2 REMOVE): a pack with E01, E02 complete, E03
    // complete but deselected, E04 selected with no bytes yet (a preload just
    // starting).
    const fourFiles = () => [0, 1, 2, 3].map((i) => ({
        index: i, path: `S/Show.S01E0${i + 1}.mkv`, length: GB, downloaded: i === 3 ? 0 : GB, selected: i !== 2, video: true, sharedPieceBytes: 3 * 1024 * 1024,
    }));
    const e1 = { infoHash: PACK, fileIdx: 0, complete: true, pinned: true };

    it('counts every other episode that goes: on the device, or selected (a download asked for, even at 0 bytes)', () => {
        expect(removeAction({ videoId: `${SHOW}:1:1`, state: { kind: 'preloaded' }, all: [e1], filesByHash: { [PACK]: fourFiles() }, playing: null, running: [] }))
            .toEqual({ infoHashes: [PACK], others: 3 });
    });

    it('is refused while a preload in the same download runs, never killing it silently', () => {
        expect(removeAction({ videoId: `${SHOW}:1:1`, state: { kind: 'preloaded' }, all: [e1], filesByHash: { [PACK]: fourFiles() }, playing: null, running: [PACK.toUpperCase()] }))
            .toEqual({ refuse: 'preloading' });
        // A preload of another download changes nothing.
        expect(removeAction({ videoId: `${SHOW}:1:1`, state: { kind: 'preloaded' }, all: [e1], filesByHash: { [PACK]: fourFiles() }, playing: null, running: [SINGLE] }))
            .toEqual({ infoHashes: [PACK], others: 3 });
        const en = require('../../../packages/translations/en-US.json');
        expect(typeof en.REMOVE_REFUSED_PRELOADING).toBe('string');
    });

    it('asks first only when the removal takes more than this episode, naming how many go (review round 2 P2-2)', () => {
        // One episode: one click, as on the Cached page.
        expect(removeConfirm({ infoHashes: [SINGLE], others: 0 })).toBe(null);
        // A pack: "Remove 3 episodes in this download?"
        expect(removeConfirm({ infoHashes: [PACK], others: 2 })).toEqual({ key: 'REMOVE_CONFIRM_TITLE', params: { count: 3 } });
        // A refusal is a toast, never a question.
        expect(removeConfirm({ refuse: 'playing' })).toBe(null);
        expect(removeConfirm(null)).toBe(null);
        const en = require('../../../packages/translations/en-US.json');
        expect(en.REMOVE_CONFIRM_TITLE.replace('{{count}}', '3')).toBe('Remove 3 episodes in this download?');
        for (const key of ['REMOVE_CONFIRM_MESSAGE', 'REMOVE_CONFIRM_ACTION', 'BUTTON_CANCEL']) expect(typeof en[key]).toBe('string');
    });

    // Review round 3: a pinned file that never finishes keeps its download
    // "preloading" forever, so the refusal alone is a dead end. Its toast
    // offers the Cache page, where the download can be stopped or deleted.
    it('a refusal over a running preload offers the Cache page as the way out', () => {
        const { removeRefusal } = require('../src/routes/MetaDetails/VideosList/episodePreload');
        expect(removeRefusal('preloading')).toEqual({ messageKey: 'REMOVE_REFUSED_PRELOADING', openCache: true });
        // Playing: it ends on its own when playback does.
        expect(removeRefusal('playing')).toEqual({ messageKey: 'REMOVE_REFUSED_PLAYING', openCache: false });
        expect(removeRefusal('sameDownload')).toEqual({ messageKey: 'REMOVE_REFUSED_SAME_DOWNLOAD', openCache: false });
        expect(() => removeRefusal('other')).toThrow(/unknown removal refusal/);
        const en = require('../../../packages/translations/en-US.json');
        expect(en.REMOVE_REFUSED_OPEN_CACHE).toBe('Open Cache');
    });

    // Review round 3: the dialog said "Remove 3 episodes" and Confirm then ran
    // whatever the row offered by then. What was agreed to is what runs; a
    // change in between is asked again.
    it('Confirm runs only what was asked about; a removal that changed meanwhile is asked again', () => {
        const { removalAfterAsking } = require('../src/routes/MetaDetails/VideosList/episodePreload');
        const asked = { infoHashes: [PACK], others: 2 };
        expect(removalAfterAsking(asked, { infoHashes: [PACK], others: 2 })).toEqual({ kind: 'run' });
        // Hash case does not make it another download.
        expect(removalAfterAsking(asked, { infoHashes: [PACK.toUpperCase()], others: 2 })).toEqual({ kind: 'run' });
        // Another episode got selected in the pack: 4 go now, not 3.
        expect(removalAfterAsking(asked, { infoHashes: [PACK], others: 3 }))
            .toEqual({ kind: 'askAgain', confirm: { key: 'REMOVE_CONFIRM_TITLE', params: { count: 4 } } });
        // A second download of the episode turned up: also asked again.
        expect(removalAfterAsking(asked, { infoHashes: [PACK, SINGLE], others: 2 }).kind).toBe('askAgain');
        // Now only this episode goes: one click needs no question, it runs.
        expect(removalAfterAsking(asked, { infoHashes: [PACK], others: 0 })).toEqual({ kind: 'run' });
        // Now refused (it started playing, a preload started): run says why in a toast.
        expect(removalAfterAsking(asked, { refuse: 'preloading' })).toEqual({ kind: 'run' });
        // Nothing left to remove (the poll found it gone): nothing runs.
        expect(removalAfterAsking(asked, null)).toEqual({ kind: 'gone' });
    });

    it('after removal the listing has no copy, and the row is back to nothing', () => {
        const entries = [{ infoHash: SINGLE, pinned: false, state: 'live' }];
        const evidence = { [E5]: [{ infoHash: SINGLE, fileIdx: 0 }] };
        const before = episodeCacheOffers({ entries, filesByHash: singleFiles, metaId: SHOW, videos, evidence, page });
        expect(rowState({ resolving: false, run: null, runStats: null, offer: before[E5].best, offerStats: null }).kind).toBe('onDisk');
        const left = withoutDownloads({ entries, filesByHash: singleFiles }, [SINGLE]);
        expect(left).toEqual({ entries: [], filesByHash: {} });
        const after = episodeCacheOffers({ ...left, metaId: SHOW, videos, evidence, page });
        expect(rowState({ resolving: false, run: null, runStats: null, offer: after[E5]?.best ?? null, offerStats: null }).kind).toBe('none');
    });
});

describe('the words', () => {
    it('every key the menu item and the toasts name exists in en-US.json', () => {
        const en = require('../../../packages/translations/en-US.json');
        const running = { kind: 'running', status: { phase: 'downloading', percent: 3 } };
        const paused = { kind: 'running', status: { phase: 'paused', percent: 3 } };
        const keys = [{ kind: 'none' }, { kind: 'resolving' }, running, paused, { kind: 'preloaded' }, { kind: 'onDisk' }, { kind: 'failed' }].map((state) => menuItem(state).key);
        const removeKeys = [{ infoHashes: [PACK], others: 0 }, { infoHashes: [PACK], others: 2 }].map((action) => removeMenuItem(action).key);
        for (const key of [...keys, ...removeKeys, 'PRELOAD_MEDIA_DETAILS', 'PRELOAD_CANNOT_TOAST', 'PRELOAD_NO_ADDONS', 'PRELOAD_NO_SOURCE', 'PRELOAD_PICK_NOT_TORRENT', 'PRELOAD_NO_SERVER', 'PRELOAD_ON_DEVICE',
            'PRELOAD_SAME_SOURCE_NOT_TORRENT', 'PRELOAD_VIA_SAME_SOURCE', 'PRELOAD_VIA_WATCH_PICK', 'PRELOAD_NO_ANSWER', 'PRELOAD_VIA_ON_DEVICE',
            'REMOVE_REFUSED_TOAST', 'REMOVE_REFUSED_PLAYING', 'REMOVE_REFUSED_SAME_DOWNLOAD']) {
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
        // Both on-device states read their file.
        expect(detailsFile({ kind: 'onDisk' }, offer, null)).toEqual({ infoHash: PACK, fileIdx: 4, name: 'Show.S01E05.1080p.mkv' });
        expect(detailsFile({ kind: 'preloaded' }, offer, null)).toEqual({ infoHash: PACK, fileIdx: 4, name: 'Show.S01E05.1080p.mkv' });
    });
});

// Review round 3: the rules above are tested, the wiring that feeds them was
// not. The hooks and components are TypeScript that this jest setup does not
// load (no TS transform, no DOM), so these read their source, as
// volumeMax.spec.js does for the shell player: they fail when a call site
// drops the rule.
describe('the wiring of the kept copy and the preload record', () => {
    const fs = require('fs');
    const path = require('path');
    const src = (file) => fs.readFileSync(path.join(__dirname, '../src', file), 'utf8');
    // The argument object of the first call of `fn` in `text`.
    const callArgs = (text, fn) => {
        const at = text.indexOf(`${fn}(`);
        if (at < 0) return null;
        let depth = 0;
        for (let i = at + fn.length; i < text.length; i++) {
            if (text[i] === '(') depth++;
            if (text[i] === ')' && --depth === 0) return text.slice(at + fn.length + 1, i);
        }
        return null;
    };

    it('CuratedStreams gives Watch\'s auto-pick the kept copies of useCachedStreams\' list', () => {
        const curated = src('routes/MetaDetails/StreamsList/CuratedStreams.tsx');
        // `kept` is keptOnDevice over the cached offers...
        expect(curated).toMatch(/const kept = React\.useMemo\(\(\) => keptOnDevice\(cachedRef\.current\), \[cachedKey\]\)/);
        // ...and goes into the auto-pick call, as `kept`.
        const args = callArgs(curated, 'autoPickStream');
        expect(args).not.toBe(null);
        expect(args).toMatch(/[{,]\s*kept\s*[,}]/);
        // The cache key changes when a torrent is kept, so `kept` follows it.
        expect(curated).toMatch(/cachedKey[^;]*pinned/);
    });

    it('both preload writers record through recordPreload, never saveCacheMeta directly', () => {
        for (const file of ['routes/MetaDetails/VideosList/useEpisodePreload.ts', 'routes/Player/useNextEpisodePreload.ts']) {
            const text = src(file);
            expect([file, /import recordPreload from '[^']*recordPreload'/.test(text)]).toEqual([file, true]);
            expect([file, /recordPreload\(serverUrl, /.test(text)]).toEqual([file, true]);
            expect([file, /saveCacheMeta\(/.test(text)]).toEqual([file, false]);
        }
        // recordPreload writes only what episodeNeedsRecord allows.
        const record = src('routes/MetaDetails/VideosList/recordPreload.ts');
        expect(record).toMatch(/episodeNeedsRecord\(entries, infoHash, meta\.metaId\) \?\s*saveCacheMeta\(/);
    });
});
