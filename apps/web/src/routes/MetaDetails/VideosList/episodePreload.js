// Copyright (C) 2017-2026 Smart code 203358507

// Preload from the episode list (the row's right-click menu): download that
// episode's file into the local cache ahead of time, so it plays instantly
// later. Pure and dependency-free past its siblings (jest-covered in
// tests/episodePreload.spec.js); useEpisodePreload does the fetching and the
// toasts around it, and the download itself is the player's next-episode
// preload path (useCacheDownload: POST /cache/download pins the torrent;
// preloadStatus: what a running preload is doing).
//
// WHICH STREAM, resolved without navigating:
//   1. the episode's own single stream when it has one (Watch then follows
//      deepLinks.player, the core's Video::stream(): exactly one stream);
//   2. the player's rule for the next episode (resolvePreloadSource):
//      the same addon as the stream last played in this title, and the
//      first of its streams in the same binge group, judged by the core;
//   3. otherwise the streams page's auto-pick (streamQuality.autoPickStream
//      with Watch's inputs, watchRanker; settled by autoPick.step exactly
//      as CuratedStreams' useAutoPick settles it), over the streams Watch
//      would list: the meta's own when it carries more than one (the core
//      then asks no addon), else the stream addons' answers, fetched by the
//      core itself (core.transport.addonStreams: its transports, legacy
//      ones included, and its parsing, which drops what it cannot read).
//      Not through the meta_details model: it holds ONE episode's streams
//      and loading another's would replace the page.
//      The remembered stream (the torrent the title was last played from,
//      core StreamsBucket.last_stream_item) is the ranking's continuity term,
//      as on the streams page: it comes on each video (lastStreamInfoHash).
// Torrent only, as in the player: a pick that is a direct link (debrid, a
// plain file host) is said, never swapped for another stream behind the
// viewer's back.
//
// WHAT A ROW SHOWS: read from the engine's cache listing (the Cached page's
// /cache/list and /cache/files), matched to the row per FILE by the streams
// page's own matcher (StreamsList/cachedEpisodeMatch): a torrent belongs to
// the title by its saved record or by a stream known for that episode (the
// one a Preload downloaded for it), and the file is the episode's by that
// stream's fileIdx, the record's, then the file name.

const autoPickRules = require('../StreamsList/autoPick');
const { matchCachedEpisode, tiedEntries } = require('../StreamsList/cachedEpisodeMatch');
const { autoPickStream, onDeviceShare, keptOnDevice } = require('../StreamsList/streamQuality');
const { describePreload } = require('../../Player/preloadStatus');
const { colourKey } = require('../../../common/colourKind');
const { onDisk } = require('../../../common/cachedFileBytes');

// A stream addon that has not answered by then is treated as having answered
// with nothing. Chosen, not measured: the core sets no deadline of its own
// (Watch would wait on it, on screen, with the list one click away); here
// the menu would say "finding a source" forever. A slow addon still counts
// while a candidate settles (autoPick's own settle and deadline).
const ADDON_REQUEST_TIMEOUT_MS = 20000;

// A YouTube video id (core constants YOUTUBE_ADDON_ID_PREFIX): with no
// streams of its own, Watch plays it from YouTube (core Video::stream()).
const YOUTUBE_ID_PREFIX = 'yt_id:';

/**
 * The installed addons the core asks for this video's streams
 * (Manifest::is_resource_supported for resource 'stream'), in profile order,
 * legacy ones included: the streams are fetched by the core itself
 * (core.transport.addonStreams), over whichever transport the addon speaks.
 */
const streamAddons = (addons, type, id) => (Array.isArray(addons) ? addons : []).filter((addon) => {
    if (!addon || typeof addon.transportUrl !== 'string') return false;
    const manifest = addon.manifest || {};
    const resource = (Array.isArray(manifest.resources) ? manifest.resources : [])
        .find((candidate) => (typeof candidate === 'string' ? candidate : candidate && candidate.name) === 'stream');
    if (resource === undefined) return false;
    const short = typeof resource === 'string';
    const types = short ? manifest.types : resource.types;
    const idPrefixes = short ? manifest.idPrefixes : resource.idPrefixes;
    if (!Array.isArray(types) || !types.includes(type)) return false;
    // No prefixes, or an empty list: every id.
    return !Array.isArray(idPrefixes) || idPrefixes.length === 0 ||
        idPrefixes.some((prefix) => typeof prefix === 'string' && id.startsWith(prefix));
});

/**
 * An addon's stream as the core hands it to the streams page: `title` read
 * as `description` (the core's serde alias), tagged with the addon that
 * listed it (the stream transport url of what it plays).
 */
const listedStream = (stream, transportUrl) => ({
    ...stream,
    description: typeof stream.description === 'string' ? stream.description : stream.title,
    addonTransportUrl: transportUrl,
});

/** The ranking's continuity input for this video, as StreamsList builds it. */
const watchingFor = (video) => (typeof video.lastStreamInfoHash === 'string' && video.lastStreamInfoHash.length > 0 ?
    {
        infoHash: video.lastStreamInfoHash,
        season: typeof video.season === 'number' ? video.season : null,
        episode: typeof video.episode === 'number' ? video.episode : null,
    }
    :
    null);

// The stream to preload, or why there is none, and which way it was chosen:
// 'own' (the episode's single stream), 'binge' (the player's rule, the same
// source as last time) or 'ranking' (the streams page's auto-pick).
const verdict = (stream, via) => (typeof stream.infoHash === 'string' ? { stream, via } : { failure: 'notTorrent', via });

/**
 * A listed stream in the core's own shape, for the core to judge
 * (core.transport.bingeMatch): without the web-only addon tag, and without
 * `title` next to `description` (the core reads an addon's `title` AS its
 * `description`; listedStream already copied it there).
 */
const coreStream = (stream) => {
    const { addonTransportUrl: _addon, title: _title, ...rest } = stream;
    return rest;
};

// What the settle tracks: one key per stream (Watch keys on the stream's
// player route; a stream here has no deep links, its file or url is it).
const streamKey = (stream) => colourKey(stream) ?? (typeof stream.url === 'string' ? stream.url : null);

// One addon's answer within the deadline: { answered, streams }, answered
// false (and no streams) when it failed or did not answer (said in the
// console, the pick goes on without it).
const answerOf = (fetchStreams, addon) => new Promise((resolve) => {
    const timer = setTimeout(() => {
        console.warn(`episodePreload: ${new URL(addon.transportUrl).host} did not answer in ${ADDON_REQUEST_TIMEOUT_MS} ms, picking without it`);
        resolve({ answered: false, streams: [] });
    }, ADDON_REQUEST_TIMEOUT_MS);
    Promise.resolve()
        .then(() => fetchStreams(addon))
        .then((streams) => resolve({ answered: true, streams: Array.isArray(streams) ? streams : [] }))
        .catch((error) => {
            console.warn(`episodePreload: ${new URL(addon.transportUrl).host} answered no streams`, error);
            resolve({ answered: false, streams: [] });
        })
        .finally(() => clearTimeout(timer));
});

// Asked once, on first use: the anchor's addon, when it holds no binge
// match, is one of the ranking's too.
const once = (load) => {
    let answer = null;
    return () => {
        if (answer === null) answer = load();
        return answer;
    };
};

/**
 * The stream to preload for `video`, or why none can be.
 *
 * The streams are the ones Watch would see. When the meta carries streams
 * for the episode the core shows those and asks no addon (meta_details
 * meta_streams); one of them is played at once (Video::stream()), none on a
 * YouTube video plays it from YouTube. Otherwise they are the stream addons'
 * answers, joined in profile order as the core lists them.
 *
 *   1. The episode's own single stream (Watch plays deepLinks.player).
 *   2. The player's rule for the next episode (models/player.rs
 *      next_stream_update): `anchor` is the stream last played in this title
 *      ({ videoId, stream, streamTransportUrl }, core
 *      StreamsBucket.last_played_item; in the player, the stream playing).
 *      Its own episode gets that stream; the episode right after it
 *      (nextVideoId over `metaVideos`, the meta's videos in order: the
 *      player's next_video) gets the first
 *      stream of the SAME addon (if still installed; the meta addon for the
 *      meta's own streams) that is its binge match, judged by the core
 *      (bingeMatch(anchorStream, candidates) resolves the index or null:
 *      core.transport.bingeMatch, Stream::is_binge_match).
 *   3. With no anchor, or no binge match: the streams page's auto-pick.
 *
 * addons: the profile's installed addons. fetchStreams(addon) resolves to
 * that addon's streams (listedStream'd, colours looked up). rank(streams) is
 * autoPickStream over them with Watch's inputs (watchRanker; its
 * recommendation or null). metaTransportUrl: the addon that served the meta
 * (its streams' source). Resolves { stream, via } (a torrent stream, tagged
 * with its addon; via 'own' | 'binge' | 'ranking'), { failure: 'notTorrent',
 * via }, or { failure: 'noAddons' | 'noAnswer' (no addon answered) |
 * 'noSource' }.
 */
const resolvePreloadSource = ({ video, type, addons, fetchStreams, rank, anchor = null, bingeMatch = null, metaTransportUrl = null, metaVideos = null }) => {
    if (anchor !== null && !Array.isArray(metaVideos)) {
        return Promise.reject(new Error('resolvePreloadSource: an anchor needs the meta\'s videos (metaVideos) to know which episode is next'));
    }
    const metaStreams = Array.isArray(video.streams) ? video.streams : [];
    if (metaStreams.length === 1) return Promise.resolve(verdict(metaStreams[0], 'own'));
    if (metaStreams.length === 0 && typeof video.id === 'string' && video.id.startsWith(YOUTUBE_ID_PREFIX)) {
        return Promise.resolve({ failure: 'notTorrent', via: 'own' });
    }
    if (anchor !== null && anchor.videoId === video.id) {
        return Promise.resolve(verdict(listedStream(anchor.stream, anchor.streamTransportUrl), 'binge'));
    }
    // The player follows the binge group one episode at a time: only the
    // episode right after the anchor is its binge match. One further out is
    // chained from what the episodes between played, unknown here: it ranks.
    const bingeAnchor = anchor !== null && nextVideoId(metaVideos, anchor.videoId) === video.id ? anchor : null;
    const sources = metaStreams.length > 1 ?
        [{
            transportUrl: metaTransportUrl,
            answer: once(() => Promise.resolve({ answered: true, streams: metaStreams.map((stream) => listedStream(stream, metaTransportUrl)) })),
        }]
        :
        streamAddons(addons, type, video.id).map((addon) => ({
            transportUrl: addon.transportUrl,
            answer: once(() => answerOf(fetchStreams, addon)),
        }));
    if (sources.length === 0) return Promise.resolve({ failure: 'noAddons' });
    const anchorSource = bingeAnchor !== null && bingeMatch !== null ?
        sources.find((source) => source.transportUrl === bingeAnchor.streamTransportUrl)
        :
        undefined;
    if (anchorSource === undefined) return rankingPick({ video, sources, rank });
    return anchorSource.answer()
        .then(({ streams }) => Promise.resolve(bingeMatch(bingeAnchor.stream, streams.map(coreStream)))
            .then((index) => (typeof index === 'number' && streams[index] !== undefined ? verdict(streams[index], 'binge') : null))
            .catch((error) => {
                console.error('episodePreload: the core could not judge the binge match; ranking instead', error);
                return null;
            }))
        .then((picked) => picked ?? rankingPick({ video, sources, rank }));
};

/**
 * The video the player goes to after `videoId` (core MetaItem::next_video):
 * the next one in the meta's order, unless that leaves a real season for the
 * specials (season 0). null when there is none.
 */
const nextVideoId = (metaVideos, videoId) => {
    const videos = Array.isArray(metaVideos) ? metaVideos : [];
    const at = videos.findIndex((candidate) => candidate && candidate.id === videoId);
    if (at === -1 || at + 1 >= videos.length) return null;
    const seasonOf = (candidate) => (typeof candidate.season === 'number' ? candidate.season : 0);
    const current = videos[at];
    const next = videos[at + 1];
    return seasonOf(next) !== 0 || seasonOf(current) === seasonOf(next) ? next.id : null;
};

// The streams page's auto-pick over every source's answers, joined in
// profile order (the core lists them so; a tie goes to the earlier addon,
// never to the faster one), settled by autoPick.step exactly as
// CuratedStreams' useAutoPick settles it.
const rankingPick = ({ video, sources, rank }) => {
    return new Promise((resolve) => {
        const answers = sources.map(() => []);
        let loading = sources.length;
        let answered = 0;
        let session = autoPickRules.SESSION;
        let recheck = null;
        let done = false;
        const step = () => {
            if (done) return;
            const rec = rank(answers.flat());
            const result = autoPickRules.step(session, {
                request: { requestKey: video.id, loadingAddons: loading },
                bestKey: rec !== null ? streamKey(rec.entry.stream) : null,
                now: Date.now(),
            });
            session = result.session;
            if (recheck !== null) {
                clearTimeout(recheck);
                recheck = null;
            }
            if (result.action === 'pick') {
                done = true;
                resolve(verdict(rec.entry.stream, 'ranking'));
            } else if (result.action === 'fallback') {
                done = true;
                resolve({ failure: answered === 0 ? 'noAnswer' : 'noSource' });
            } else if (result.action === 'wait' && result.recheckAt !== null) {
                recheck = setTimeout(step, Math.max(0, result.recheckAt - Date.now()));
            }
        };
        sources.forEach((source, index) => {
            source.answer().then(({ answered: ok, streams }) => {
                answers[index] = streams;
                if (ok) answered += 1;
                loading -= 1;
                step();
            });
        });
    });
};

/**
 * What the streams page offers as already on this device for `video` (its
 * useCachedStreams: matchCachedEpisode with every addon stream as evidence),
 * from the cache listing and the streams just fetched. The ranking's
 * on-device input is built from it, as CuratedStreams builds it.
 */
const episodeOnDevice = ({ entries, filesByHash, metaId, video, streams, page }) => matchCachedEpisode({
    entries,
    filesByHash,
    metaId,
    videoId: video.id,
    season: typeof video.season === 'number' ? video.season : null,
    episode: typeof video.episode === 'number' ? video.episode : null,
    addonStreams: streams,
    page,
});

/** The cached torrents the fetched streams tie to the title whose files are not listed yet. */
const entriesToList = (entries, metaId, streams, filesByHash) =>
    tiedEntries(entries, metaId, streams).filter((entry) => filesByHash[entry.infoHash] === undefined);

/**
 * The ranking Watch does on the streams page (CuratedStreams'
 * autoPickStream call), with its inputs: the audio context (`audioOf`:
 * common/streamAudio audioContext for these streams, so the title's anime
 * presumption reads the streams the ranking ranks), the remembered colours,
 * the remembered stream (watchingFor), the preference's preset, the screen,
 * and what is on this device for these streams (onDeviceOf(streams):
 * episodeOnDevice).
 */
const watchRanker = ({ audioOf, colourOf, watching, preset, screen, onDeviceOf }) => (streams) => {
    const cached = onDeviceOf(streams);
    return autoPickStream({
        streams,
        audio: audioOf(streams),
        colourOf,
        watching,
        preset,
        screen,
        onDevice: onDeviceShare(cached),
        kept: keptOnDevice(cached),
    });
};

// A complete copy first, then one being kept (pinned), then the larger share.
const share = (offer) => (offer.total > 0 ? offer.downloaded / offer.total : 0);
const byPreference = (a, b) => (Number(b.complete) - Number(a.complete)) || (Number(b.pinned) - Number(a.pinned)) || (share(b) - share(a));

/**
 * The cached files of each video, from the engine's cache listing.
 *
 * entries: /cache/list rows with no issue; filesByHash: { [infoHash]:
 * /cache/files rows } of the torrents tied to the title; videos: the rows
 * ({ id, season, episode }); evidence: { [videoId]: streams known for that
 * episode } (a Preload's stream, the episode's own stream); page: the title
 * ({ type, name, metaTransportUrl }). Returns { [videoId]: { best, all } }
 * where each offer is cachedEpisodeMatch's (that file's bytes) plus
 * `complete` and `pinned`; a video with nothing cached is absent.
 */
const episodeCacheOffers = ({ entries, filesByHash, metaId, videos, evidence, page }) => {
    const pinned = new Map(entries.map((entry) => [entry.infoHash.toLowerCase(), entry.pinned === true]));
    const result = {};
    for (const video of videos) {
        const all = matchCachedEpisode({
            entries,
            filesByHash,
            metaId,
            videoId: video.id,
            season: typeof video.season === 'number' ? video.season : null,
            episode: typeof video.episode === 'number' ? video.episode : null,
            addonStreams: evidence[video.id] ?? [],
            page,
        })
            .filter((offer) => typeof offer.fileIdx === 'number')
            .map((offer) => ({
                ...offer,
                complete: offer.total > 0 && offer.downloaded >= offer.total,
                pinned: pinned.get(offer.infoHash.toLowerCase()) === true,
            }))
            .sort(byPreference);
        if (all.length > 0) result[video.id] = { best: all[0], all };
    }
    return result;
};

/**
 * What a row is doing: 'none' (nothing of it here; Preload can start),
 * 'resolving' (its source is being found), 'running' (downloading, with
 * `status` from describePreload), 'preloaded' (the whole file is here and
 * kept: pinned, the sweeper never removes it), 'onDisk' (its file is here
 * but nobody kept it: an episode watched before, a stream stopped half way;
 * Preload keeps it) or 'failed' (this list's preload failed; Preload can
 * start again).
 *
 * run/runStats: a preload this list started (or, in the player's drawer,
 * the player's next-episode preload: sharedRun) and its file's engine
 * stats; offer/offerStats: the cached file of the row (episodeCacheOffers'
 * best) and its stats. A pinned, incomplete file the engine is fetching
 * (selected) is a download someone asked for (a Preload, the player's
 * next-episode preload, a Download to cache): it is running whoever started
 * it. An unselected file of a pinned pack is kept, not fetched: On disk.
 *
 * On this device is the cache listing's word: a finished run counts only
 * while the listing still has its file (its stats can be a poll ahead of
 * the listing), Preloaded while the listing has it pinned; once the file is
 * gone (removed) the row offers Preload again.
 */
const rowState = ({ resolving, run, runStats, offer, offerStats }) => {
    if (resolving) return { kind: 'resolving' };
    if (offer && offer.complete && offer.pinned) return { kind: 'preloaded' };
    if (run) {
        const status = describePreload(run, runStats);
        if (status.phase === 'ready') {
            if (!offer) return { kind: 'none' };
            return offer.pinned ? { kind: 'preloaded' } : { kind: 'onDisk' };
        }
        return { kind: status.phase === 'failed' ? 'failed' : 'running', status };
    }
    // Downloading only while the engine fetches that file (selected): a
    // pinned pack's other files are kept, not fetched.
    if (offer && offer.pinned && offer.selected && !offer.complete) return { kind: 'running', status: describePreload({ start: 'ok' }, offerStats) };
    if (offer) return { kind: 'onDisk' };
    return { kind: 'none' };
};

const canStartPreload = (state) => state.kind === 'none' || state.kind === 'failed' || state.kind === 'onDisk';

/**
 * What Preload does for a row (state: rowState's; offer: its best cached
 * file): `{ pin }` keeps the copy already here (POST /cache/download of
 * that file pins it: nothing else is downloaded, a complete one is ready at
 * once, a partial one is finished), `{ delegate }` hands it to the player's
 * own next-episode preload (in the player's drawer, for the episode after
 * the one playing, when the player can preload it: one download, one
 * state), `{ resolve }` finds the source Watch would play.
 *
 * nextEpisode: in the player's drawer, { videoId, run, stats, canStart }
 * of the player's next-episode preload; null elsewhere.
 */
const preloadPlan = ({ state, offer, videoId, nextEpisode }) => {
    if (nextEpisode && nextEpisode.videoId === videoId && nextEpisode.canStart) return { delegate: true };
    if (state.kind === 'onDisk' && offer) return { pin: { infoHash: offer.infoHash, fileIdx: offer.fileIdx } };
    return { resolve: true };
};

/**
 * The run a row shows: in the player's drawer, the episode after the one
 * playing shows the player's own next-episode preload while it has one (the
 * same run and stats the next-episode ring reads, so both say the same);
 * every other row its own (`own`: { run, runStats }).
 */
const sharedRun = ({ videoId, own, nextEpisode }) => (nextEpisode && nextEpisode.videoId === videoId && nextEpisode.run ?
    { run: nextEpisode.run, runStats: nextEpisode.stats }
    :
    own);

/**
 * The streams known for each episode, which tie a torrent to the title and
 * name the episode's file (episodeCacheOffers' `evidence`): the episode's own
 * torrent stream, this list's preload of it and, in the player's drawer, the
 * player's next-episode preload of it (the row shows that run: sharedRun; its
 * torrent need not carry a record of the title). A failed run is no evidence.
 *
 * videos: the rows ({ id, streams }); runs: this list's, by video id;
 * nextEpisode: as in preloadPlan, null outside the player.
 * Returns { [videoId]: [{ infoHash, fileIdx? }] }; a video with none is absent.
 */
const episodeEvidence = ({ videos, runs, nextEpisode }) => {
    const ran = (run) => (run && run.start !== 'failed' && typeof run.infoHash === 'string' ?
        [{ infoHash: run.infoHash, ...(typeof run.fileIdx === 'number' ? { fileIdx: run.fileIdx } : {}) }]
        :
        []);
    const known = {};
    for (const video of videos) {
        const own = Array.isArray(video.streams) && video.streams.length === 1 && typeof video.streams[0].infoHash === 'string' ? [video.streams[0]] : [];
        const player = nextEpisode && nextEpisode.videoId === video.id ? ran(nextEpisode.run) : [];
        const streams = [...own, ...ran(runs[video.id]), ...player];
        if (streams.length > 0) known[video.id] = streams;
    }
    return known;
};

/**
 * The record a preload leaves on its torrent (common/cacheMetadata's
 * CacheMeta, as the player's eager write makes for what plays): which title
 * and episode it is, so every page finds the episode's file again (the
 * Cached page names it, the series page and the drawer mark the row) whatever
 * the torrent's file names say. Written by the list's Preload and by the
 * player's next-episode preload alike.
 *
 * video: { id, season?, episode? }; streamTransportUrl: the addon that listed
 * the stream; fileIdx: the file the engine took.
 */
const episodeCacheMeta = ({ metaItem, metaId, type, video, metaTransportUrl, streamTransportUrl, fileIdx }) => {
    const field = (key) => (metaItem && metaItem[key] !== undefined ? metaItem[key] : null);
    return {
        metaId,
        type,
        name: metaItem && typeof metaItem.name === 'string' ? metaItem.name : '',
        poster: field('poster'),
        background: field('background'),
        logo: field('logo'),
        year: field('releaseInfo'),
        videoId: video.id !== metaId ? video.id : null,
        season: typeof video.season === 'number' ? video.season : null,
        episode: typeof video.episode === 'number' ? video.episode : null,
        metaTransportUrl,
        streamTransportUrl,
        fileIdx,
    };
};

/**
 * Whether a preload writes its record (episodeCacheMeta) on the torrent:
 * only when the torrent has no record of this title yet. A record of this
 * title is the episode PLAYED from it (the player's eager write) or the first
 * one preloaded; a season pack preloaded for another episode keeps it, or the
 * Cached page's Play and "Find another source" would open an episode nobody
 * watched. entries: the /cache/list rows, read just before writing.
 */
const episodeNeedsRecord = (entries, infoHash, metaId) => {
    const hash = String(infoHash).toLowerCase();
    return !(Array.isArray(entries) ? entries : []).some((entry) => entry && typeof entry.infoHash === 'string' &&
        entry.infoHash.toLowerCase() === hash && entry.meta && entry.meta.metaId === metaId);
};

/**
 * Remove from device for a row, the Cached page's delete (useCacheRemove:
 * POST /cache/delete, the whole download) of every download holding the
 * episode, so the row is back to nothing after it.
 *
 * all: the row's cached files (episodeCacheOffers' `all`); filesByHash: the
 * listed files of those downloads; playing: the episode playing now and its
 * download ({ videoId, infoHash }; the player's drawer), null elsewhere;
 * running: the downloads a preload is fetching now (this list's, the
 * player's next-episode preload, any pinned file still downloading).
 * Returns null (no item: nothing of it on the device, or still
 * downloading), { refuse: 'playing' | 'sameDownload' | 'preloading' } (it,
 * or its download, is playing now, or a preload in its download runs: it is
 * never stopped silently), or { infoHashes, others }: `others` counts the
 * other videos that go with it (a season pack is one download): those on
 * the device, and those selected (asked for, even with no bytes yet).
 */
const removeAction = ({ videoId, state, all, filesByHash, playing, running = [] }) => {
    if (state.kind !== 'preloaded' && state.kind !== 'onDisk') return null;
    const infoHashes = [...new Set(all.map((offer) => offer.infoHash))];
    if (infoHashes.length === 0) return null;
    const inThese = (infoHash) => typeof infoHash === 'string' && infoHashes.some((mine) => mine.toLowerCase() === infoHash.toLowerCase());
    if (playing && playing.videoId === videoId) return { refuse: 'playing' };
    if (playing && inThese(playing.infoHash)) return { refuse: 'sameDownload' };
    if (running.some(inThese)) return { refuse: 'preloading' };
    const mine = new Set(all.map((offer) => `${offer.infoHash}/${offer.fileIdx}`));
    const others = infoHashes.reduce((count, infoHash) => count + (filesByHash[infoHash] ?? [])
        .filter((file) => file.video === true && (file.selected === true || onDisk(file)) && !mine.has(`${infoHash}/${file.index}`))
        .length, 0);
    return { infoHashes, others };
};

/** The Remove from device menu item's words for removeAction's answer, or null for none. */
const removeMenuItem = (action) => {
    if (action === null) return null;
    if (typeof action.others === 'number' && action.others > 0) return { key: 'REMOVE_FROM_DEVICE_WITH_OTHERS', params: { count: action.others } };
    return { key: 'REMOVE_FROM_DEVICE', params: {} };
};

/**
 * Whether Remove from device asks first: only when it takes more than this
 * episode (a season pack goes as one download), naming how many episodes go;
 * one episode is one click, as on the Cached page. null: no question.
 */
const removeConfirm = (action) => (action !== null && typeof action.others === 'number' && action.others > 0 ?
    { key: 'REMOVE_CONFIRM_TITLE', params: { count: action.others + 1 } }
    :
    null);

/**
 * The toast for a refused Remove from device: why, and whether it offers the
 * Cache page. A refusal over a running preload can last forever (a pinned
 * file that never finishes keeps its download fetching), so its toast opens
 * the Cache page, where that download can be stopped or deleted; one over the
 * episode playing ends when playback does.
 */
const REMOVE_REFUSALS = Object.freeze({
    playing: { messageKey: 'REMOVE_REFUSED_PLAYING', openCache: false },
    sameDownload: { messageKey: 'REMOVE_REFUSED_SAME_DOWNLOAD', openCache: false },
    preloading: { messageKey: 'REMOVE_REFUSED_PRELOADING', openCache: true },
});
const removeRefusal = (refuse) => {
    const refusal = Object.prototype.hasOwnProperty.call(REMOVE_REFUSALS, refuse) ? REMOVE_REFUSALS[refuse] : undefined;
    if (refusal === undefined) throw new Error(`removeRefusal: unknown removal refusal ${String(refuse)}`);
    return { ...refusal };
};

/**
 * What Confirm in the remove dialog does: `asked` is the removeAction answer
 * the question was about, `current` the row's answer now (a poll may have
 * changed it while the dialog was open). The same downloads and the same
 * count run ({ kind: 'run' }); a removal that now takes more, or other
 * downloads, is asked again with the new count ({ kind: 'askAgain', confirm });
 * one that now needs no question (only this episode) runs, and so does a
 * refusal (run says why in a toast); nothing left to remove is { kind: 'gone' }.
 */
const removalAfterAsking = (asked, current) => {
    if (current === null) return { kind: 'gone' };
    if ('refuse' in current) return { kind: 'run' };
    const confirm = removeConfirm(current);
    if (confirm === null) return { kind: 'run' };
    const hashes = (action) => [...new Set(action.infoHashes.map((infoHash) => infoHash.toLowerCase()))].sort().join(',');
    const same = asked !== null && typeof asked === 'object' && Array.isArray(asked.infoHashes) &&
        asked.others === current.others && hashes(asked) === hashes(current);
    return same ? { kind: 'run' } : { kind: 'askAgain', confirm };
};

/**
 * The cache listing without the removed downloads: shown at once (as the
 * Cached page hides a deleted row), until the next poll says what is there.
 */
const withoutDownloads = (listing, infoHashes) => {
    const gone = new Set(infoHashes.map((infoHash) => infoHash.toLowerCase()));
    const filesByHash = {};
    for (const [infoHash, files] of Object.entries(listing.filesByHash)) {
        if (!gone.has(infoHash.toLowerCase())) filesByHash[infoHash] = files;
    }
    return { entries: listing.entries.filter((entry) => !gone.has(entry.infoHash.toLowerCase())), filesByHash };
};

/** The menu item for a row's state: a translation key, its params, and whether it acts. */
const menuItem = (state) => {
    switch (state.kind) {
        case 'none':
        case 'failed':
        case 'onDisk':
            return { key: 'PRELOAD_MENU', params: {}, disabled: false };
        case 'resolving':
            return { key: 'PRELOAD_MENU_FINDING', params: {}, disabled: true };
        case 'running': {
            const percent = state.status.percent ?? 0;
            return state.status.phase === 'paused' ?
                { key: 'PRELOAD_MENU_PAUSED', params: { percent }, disabled: true }
                :
                { key: 'PRELOAD_MENU_PROGRESS', params: { percent }, disabled: true };
        }
        case 'preloaded':
            return { key: 'PRELOAD_MENU_DONE', params: {}, disabled: true };
        default:
            throw new Error(`episodePreload: unknown row state ${JSON.stringify(state.kind)}`);
    }
};

/**
 * The file Media details reads for a row with a file here or coming: the
 * cached file, else the running preload's once the engine said which file;
 * null otherwise (nothing to read yet).
 */
const detailsFile = (state, offer, run) => {
    if (state.kind !== 'running' && state.kind !== 'preloaded' && state.kind !== 'onDisk') return null;
    if (offer) return { infoHash: offer.infoHash, fileIdx: offer.fileIdx, name: offer.name };
    if (run && run.start === 'ok' && typeof run.fileIdx === 'number') return { infoHash: run.infoHash, fileIdx: run.fileIdx, name: run.name };
    return null;
};

module.exports = {
    ADDON_REQUEST_TIMEOUT_MS,
    streamAddons,
    listedStream,
    coreStream,
    watchingFor,
    resolvePreloadSource,
    episodeOnDevice,
    entriesToList,
    watchRanker,
    episodeCacheOffers,
    rowState,
    canStartPreload,
    preloadPlan,
    sharedRun,
    nextVideoId,
    episodeEvidence,
    episodeCacheMeta,
    episodeNeedsRecord,
    removeAction,
    removeMenuItem,
    removeConfirm,
    removalAfterAsking,
    removeRefusal,
    withoutDownloads,
    menuItem,
    detailsFile,
};
