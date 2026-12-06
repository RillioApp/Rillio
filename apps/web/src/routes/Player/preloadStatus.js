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

// run: null when no preload is running for this episode, else
//   { start: 'pending' | 'ok' | 'failed', startError?: string }
// stats: the per-file stats answer, null while the engine has none yet.
const describePreload = (run, stats) => {
    if (run === null || run === undefined) return { phase: 'hidden' };
    if (run.start === 'failed') {
        return { phase: 'failed', reason: run.startError || null };
    }
    if (run.start === 'pending' || stats === null || stats === undefined) {
        return { phase: 'starting' };
    }
    if (run.start !== 'ok') {
        throw new Error(`describePreload: unknown start ${JSON.stringify(run.start)}`);
    }
    if (stats.engineState === 'error') {
        return { phase: 'failed', reason: stats.engineError || null };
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

module.exports = { PHASES, describePreload, isSettled };
