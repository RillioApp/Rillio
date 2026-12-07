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
//   3. otherwise the streams page's auto-pick (streamQuality.autoPickStream,
//      settled by autoPick.step exactly as CuratedStreams' useAutoPick
//      settles it), over the episode's addon streams. Those are asked for
//      over the addon protocol directly, as the core would ask (the same
//      addons, the same URL): the core's meta_details model holds ONE
//      episode's streams and loading another's would replace the page.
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
const { matchCachedEpisode } = require('../StreamsList/cachedEpisodeMatch');
const { describePreload } = require('../../Player/preloadStatus');
const { colourKey } = require('../../../common/colourKind');

// A stream addon that has not answered by then is treated as having answered
// with nothing. Chosen, not measured: the core sets no deadline of its own
// (Watch would wait on it, on screen, with the list one click away); here
// the menu would say "finding a source" forever. A slow addon still counts
// while a candidate settles (autoPick's own settle and deadline).
const ADDON_REQUEST_TIMEOUT_MS = 20000;

// The core's addon transport suffix (constants ADDON_MANIFEST_PATH); a
// transport url without it is a legacy addon the core talks to differently.
const MANIFEST_PATH = '/manifest.json';

/**
 * The installed addons the core asks for this video's streams
 * (Manifest::is_resource_supported for resource 'stream'), in profile order.
 */
const streamAddons = (addons, type, id) => (Array.isArray(addons) ? addons : []).filter((addon) => {
    if (!addon || typeof addon.transportUrl !== 'string') return false;
    if (!new URL(addon.transportUrl).pathname.endsWith(MANIFEST_PATH)) return false;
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

/** The URL the core fetches for a resource of an addon (AddonHTTPTransport). */
const addonStreamsUrl = (transportUrl, type, id) =>
    transportUrl.replace(MANIFEST_PATH, `/stream/${encodeURIComponent(type)}/${encodeURIComponent(id)}.json`);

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
    const { addonTransportUrl, title, ...rest } = stream;
    return rest;
};

// What the settle tracks: one key per stream (Watch keys on the stream's
// player route; a stream here has no deep links, its file or url is it).
const streamKey = (stream) => colourKey(stream) ?? (typeof stream.url === 'string' ? stream.url : null);

// One addon's answer within the deadline: its streams, or [] when it failed
// or did not answer (said in the console, the pick goes on without it).
const answerOf = (fetchStreams, addon) => new Promise((resolve) => {
    const timer = setTimeout(() => {
        console.warn(`episodePreload: ${new URL(addon.transportUrl).host} did not answer in ${ADDON_REQUEST_TIMEOUT_MS} ms, picking without it`);
        resolve([]);
    }, ADDON_REQUEST_TIMEOUT_MS);
    Promise.resolve()
        .then(() => fetchStreams(addon))
        .then((streams) => resolve(Array.isArray(streams) ? streams : []))
        .catch((error) => {
            console.warn(`episodePreload: ${new URL(addon.transportUrl).host} answered no streams`, error);
            resolve([]);
        })
        .finally(() => clearTimeout(timer));
});

/**
 * The stream to preload for `video`, or why none can be.
 *
 *   1. The episode's own single stream (Watch plays deepLinks.player).
 *   2. The player's rule for the next episode (models/player.rs
 *      next_stream_update): `anchor` is the stream last played in this title
 *      ({ videoId, stream, streamTransportUrl }, core
 *      StreamsBucket.last_played_item; in the player, the stream playing).
 *      Its own episode gets that stream; another episode gets the first
 *      stream of the SAME addon (if still installed) that is its binge match,
 *      judged by the core (bingeMatch(anchorStream, candidates) resolves the
 *      index or null: core.transport.bingeMatch, Stream::is_binge_match).
 *   3. With no anchor, or no binge match: the streams page's auto-pick.
 *
 * addons: the profile's installed addons. fetchStreams(addon) resolves to
 * that addon's streams (listedStream'd, colours looked up). rank(streams) is
 * autoPickStream over them with the page's inputs (its recommendation or
 * null). Resolves { stream, via } (a torrent stream, tagged with its addon;
 * via 'own' | 'binge' | 'ranking') or { failure: 'notTorrent', via } or
 * { failure: 'noAddons' | 'noSource' }.
 */
const resolvePreloadSource = ({ video, type, addons, fetchStreams, rank, anchor = null, bingeMatch = null }) => {
    const own = Array.isArray(video.streams) && video.streams.length === 1 ? video.streams[0] : null;
    if (own !== null) return Promise.resolve(verdict(own, 'own'));
    if (anchor !== null && anchor.videoId === video.id) {
        return Promise.resolve(verdict(listedStream(anchor.stream, anchor.streamTransportUrl), 'binge'));
    }
    const asked = streamAddons(addons, type, video.id);
    if (asked.length === 0) return Promise.resolve({ failure: 'noAddons' });
    // Each addon is asked once: the anchor's answer, when it holds no binge
    // match, is one of the ranking's.
    const answers = new Map();
    const answer = (addon) => {
        if (!answers.has(addon)) answers.set(addon, answerOf(fetchStreams, addon));
        return answers.get(addon);
    };
    const anchorAddon = anchor !== null && bingeMatch !== null ?
        asked.find((addon) => addon.transportUrl === anchor.streamTransportUrl)
        :
        undefined;
    if (anchorAddon === undefined) return rankingPick({ video, asked, answer, rank });
    return answer(anchorAddon)
        .then((streams) => Promise.resolve(bingeMatch(anchor.stream, streams.map(coreStream)))
            .then((index) => (typeof index === 'number' && streams[index] !== undefined ? verdict(streams[index], 'binge') : null))
            .catch((error) => {
                console.error('episodePreload: the core could not judge the binge match; ranking instead', error);
                return null;
            }))
        .then((picked) => picked ?? rankingPick({ video, asked, answer, rank }));
};

// The streams page's auto-pick over every asked addon's answers, settled by
// autoPick.step exactly as CuratedStreams' useAutoPick settles it.
const rankingPick = ({ video, asked, answer, rank }) => {
    return new Promise((resolve) => {
        const streams = [];
        let loading = asked.length;
        let session = autoPickRules.SESSION;
        let recheck = null;
        let done = false;
        const step = () => {
            if (done) return;
            const rec = rank(streams.slice());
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
                resolve({ failure: 'noSource' });
            } else if (result.action === 'wait' && result.recheckAt !== null) {
                recheck = setTimeout(step, Math.max(0, result.recheckAt - Date.now()));
            }
        };
        asked.forEach((addon) => {
            answer(addon).then((listed) => {
                streams.push(...listed);
                loading -= 1;
                step();
            });
        });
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
 * What a row is doing: 'none' (Preload can start), 'resolving' (its source
 * is being found), 'running' (downloading, with `status` from
 * describePreload), 'cached' (the whole file is on this device) or 'failed'
 * (this list's preload failed; Preload can start again).
 *
 * run/runStats: a preload this list started and its file's engine stats;
 * offer/offerStats: the cached file of the row (episodeCacheOffers' best)
 * and its stats. A pinned, incomplete file is a download someone asked for
 * (a Preload, the player's next-episode preload, a Download to cache): it
 * is running whoever started it. An unpinned partial file is what a stream
 * left behind; Preload pins it and finishes it.
 *
 * On this device is the cache listing's word: a finished run counts as
 * cached only while the listing still has its file (its stats can be a poll
 * ahead of the listing); once the file is gone (removed on the Cached page)
 * the row offers Preload again.
 */
const rowState = ({ resolving, run, runStats, offer, offerStats }) => {
    if (resolving) return { kind: 'resolving' };
    if (offer && offer.complete) return { kind: 'cached' };
    if (run) {
        const status = describePreload(run, runStats);
        if (status.phase === 'ready') return offer ? { kind: 'cached' } : { kind: 'none' };
        return { kind: status.phase === 'failed' ? 'failed' : 'running', status };
    }
    if (offer && offer.pinned) return { kind: 'running', status: describePreload({ start: 'ok' }, offerStats) };
    return { kind: 'none' };
};

const canStartPreload = (state) => state.kind === 'none' || state.kind === 'failed';

/** The menu item for a row's state: a translation key, its params, and whether it acts. */
const menuItem = (state) => {
    switch (state.kind) {
        case 'none':
        case 'failed':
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
        case 'cached':
            return { key: 'PRELOAD_MENU_DONE', params: {}, disabled: true };
        default:
            throw new Error(`episodePreload: unknown row state ${JSON.stringify(state.kind)}`);
    }
};

/**
 * The file Media details reads for a cached or preloading row: the cached
 * file, else the running preload's once the engine said which file; null
 * otherwise (nothing to read yet).
 */
const detailsFile = (state, offer, run) => {
    if (state.kind !== 'running' && state.kind !== 'cached') return null;
    if (offer) return { infoHash: offer.infoHash, fileIdx: offer.fileIdx, name: offer.name };
    if (run && run.start === 'ok' && typeof run.fileIdx === 'number') return { infoHash: run.infoHash, fileIdx: run.fileIdx, name: run.name };
    return null;
};

module.exports = {
    ADDON_REQUEST_TIMEOUT_MS,
    streamAddons,
    addonStreamsUrl,
    listedStream,
    watchingFor,
    resolvePreloadSource,
    episodeCacheOffers,
    rowState,
    canStartPreload,
    menuItem,
    detailsFile,
};
