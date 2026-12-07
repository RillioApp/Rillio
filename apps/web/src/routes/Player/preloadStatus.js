// Copyright (C) 2017-2026 Smart code 203358507

// What the next-episode preload is doing, in the words the player shows.
// Pure (jest-covered in tests/preloadStatus.spec.js); useNextEpisodePreload
// feeds it and the control bar's next-episode ring and the prompt region show
// the result.
//
// The preload downloads the next episode's file in full (POST /cache/download
// selects that ONE file and pins it; streaming-server cache_api.rs), so the
// progress is that file's, and "ready" means the whole episode is on disk: it
// will start without buffering.
//
// Numbers come from the engine's per-file statistics, the same route and the
// same fields the player's own stats read for the playing stream
// (GET /{infoHash}/{fileIdx}/stats.json; streaming-server stats.rs).

// Relative, not the 'rillio/' alias: jest resolves no aliases.
const { torrentNumbers } = require('../../common/mediaStats');

const PHASES = Object.freeze(['hidden', 'starting', 'waitingPeers', 'downloading', 'paused', 'ready', 'failed']);

// How often a running preload's numbers are read while it runs (and only
// then). A UI cadence, not a measurement: often enough that the ring visibly
// moves and the speed is current, rare enough to be noise next to the
// player's own stats poll (5 s, useStatistics). Shared by the player's
// next-episode preload and the episode list's.
const PRELOAD_POLL_MS = 2000;

// How long the "started" and "ready" messages stay up (a failure stays
// twice as long: it carries a way to another source).
const PRELOAD_NOTICE_MS = 4000;

// The episode title is cut to this many characters in the short label (the
// ring's details and the toasts are one line).
const EPISODE_TITLE_MAX = 32;

// "Episode 53: The Title", short: `number` is the translated number label
// (PRELOAD_EPISODE_LABEL, or what stands in for it). Many addons title an
// untitled episode "Episode 2": that only repeats the number, so it is left
// out ("Episode 2", not "Episode 2: Episode 2").
const shortEpisodeLabel = (number, title) => {
    const trimmed = typeof title === 'string' ? title.trim() : '';
    if (trimmed.length === 0 || trimmed.toLowerCase() === number.toLowerCase()) return number;
    const short = trimmed.length > EPISODE_TITLE_MAX ? `${trimmed.slice(0, EPISODE_TITLE_MAX - 1).trimEnd()}…` : trimmed;
    return `${number}: ${short}`;
};

// The stats value once the engine stopped answering for a file it HAD
// answered for: the torrent left the engine (deleted on the Cache page, say).
const GONE = Object.freeze({ gone: true });

// The next stats value from the previous one and a fresh answer (null = the
// engine holds no such file). A null after real numbers means GONE, and GONE
// stays; a null before any numbers is still "starting".
const nextStats = (previous, answer) => {
    if (previous !== null && previous !== undefined && previous.gone === true) return GONE;
    if (answer === null || answer === undefined) {
        return previous !== null && previous !== undefined ? GONE : null;
    }
    return answer;
};

// run: null when no preload is running for this episode, else
//   { start: 'pending' | 'ok' | 'failed', startError?: string }
// stats: the per-file stats answer (see nextStats), null while the engine
// has none yet, GONE once it lost the file.
// A failure carries `cause`: 'start' (the download did not start), 'engine'
// (the engine reports an error) or 'gone' (see GONE); the caller words it.
const describePreload = (run, stats) => {
    if (run === null || run === undefined) return { phase: 'hidden' };
    if (run.start === 'failed') {
        return { phase: 'failed', cause: 'start', reason: run.startError || null };
    }
    if (stats !== null && stats !== undefined && stats.gone === true) {
        return { phase: 'failed', cause: 'gone', reason: null };
    }
    if (run.start === 'pending' || stats === null || stats === undefined) {
        return { phase: 'starting' };
    }
    if (run.start !== 'ok') {
        throw new Error(`describePreload: unknown start ${JSON.stringify(run.start)}`);
    }
    if (stats.engineState === 'error') {
        return { phase: 'failed', cause: 'engine', reason: stats.engineError || null };
    }
    const { peers, speed } = torrentNumbers(stats);
    const fraction = typeof stats.streamProgress === 'number' && isFinite(stats.streamProgress) ? stats.streamProgress : 0;
    if (stats.streamLen > 0 && fraction >= 1) {
        return { phase: 'ready', percent: 100 };
    }
    // Rounded down: 99.6% is not "100%" while a byte is still missing.
    const percent = Math.max(0, Math.min(99, Math.floor(fraction * 100)));
    if (stats.engineState === 'initializing') {
        return { phase: 'starting', percent };
    }
    if (stats.engineState === 'paused' || stats.swarmPaused === true) {
        return { phase: 'paused', percent };
    }
    if (peers === 0 && speed === 0) {
        return { phase: 'waitingPeers', percent, peers };
    }
    return { phase: 'downloading', percent, speed, peers };
};

// Whether the numbers can still change, i.e. whether to keep asking.
const isSettled = (status) => status.phase === 'hidden' || status.phase === 'ready' || status.phase === 'failed';

// What the next-episode button draws for a phase (ControlBar/PreloadRing):
// the progress ring and its background track while the preload works or has
// stopped (starting, waitingPeers, downloading, paused, failed). On 'ready'
// the ring completes, fades out, and a small accent checkmark badge stays at
// the button's top-right: a ring drawn full forever read as a stray border.
const ringParts = (phase) => {
    const ready = phase === 'ready';
    return { track: !ready, ring: ready ? 'complete-then-fade' : 'shown', badge: ready };
};

// The tooltip's lines for a phase, as translation keys. 'ready' says what it
// means ("Next episode is ready to play", then why it matters) under the
// episode's name.
const detailsKeys = (phase) => {
    switch (phase) {
        case 'ready': return { title: 'PRELOAD_NEXT_READY', explain: 'PRELOAD_READY_EXPLAIN' };
        case 'failed': return { title: null, explain: null };
        default: return { title: null, explain: 'PRELOAD_READY_MEANS' };
    }
};

module.exports = { PHASES, GONE, PRELOAD_POLL_MS, PRELOAD_NOTICE_MS, nextStats, describePreload, isSettled, ringParts, detailsKeys, shortEpisodeLabel };
