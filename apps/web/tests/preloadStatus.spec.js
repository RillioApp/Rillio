// Copyright (C) 2017-2026 Smart code 203358507

const { describePreload, isSettled, nextStats, GONE, ringParts, detailsKeys, shortEpisodeLabel } = require('../src/routes/Player/preloadStatus');

describe('shortEpisodeLabel', () => {
    it('joins the number and the title, leaves out a title that only repeats the number, and cuts a long one', () => {
        expect(shortEpisodeLabel('Episode 5', 'The Wolf and the Lion')).toBe('Episode 5: The Wolf and the Lion');
        expect(shortEpisodeLabel('Episode 5', ' episode 5 ')).toBe('Episode 5');
        expect(shortEpisodeLabel('Episode 5', undefined)).toBe('Episode 5');
        expect(shortEpisodeLabel('Episode 5', 'A'.repeat(40))).toBe(`Episode 5: ${'A'.repeat(31)}…`);
    });
});

const MB = 1000 * 1000;
const stats = (over) => ({
    engineState: 'live',
    streamLen: 500 * MB,
    streamProgress: 0,
    downloadSpeed: 0,
    peers: 0,
    swarmPaused: false,
    ...over,
});

describe('describePreload', () => {
    it('hides with no preload running (none started, or the episode changed)', () => {
        expect(describePreload(null, null)).toEqual({ phase: 'hidden' });
        expect(describePreload(undefined, stats({}))).toEqual({ phase: 'hidden' });
    });

    it('is starting while the request is out or the engine has nothing yet', () => {
        expect(describePreload({ start: 'pending' }, null)).toEqual({ phase: 'starting' });
        expect(describePreload({ start: 'ok' }, null)).toEqual({ phase: 'starting' });
        expect(describePreload({ start: 'ok' }, stats({ engineState: 'initializing' }))).toEqual({ phase: 'starting', percent: 0 });
    });

    it('waits for peers when nobody sends anything', () => {
        expect(describePreload({ start: 'ok' }, stats({ streamProgress: 0.1 }))).toEqual({ phase: 'waitingPeers', percent: 10, peers: 0 });
    });

    it('downloads with percent of the episode, MB/s and peers', () => {
        expect(describePreload({ start: 'ok' }, stats({ streamProgress: 0.426, downloadSpeed: 3.2 * MB, peers: 12 })))
            .toEqual({ phase: 'downloading', percent: 42, speed: 3.2, peers: 12 });
    });

    it('never says 100% before the last byte', () => {
        expect(describePreload({ start: 'ok' }, stats({ streamProgress: 0.9999, downloadSpeed: MB, peers: 3 })).percent).toBe(99);
    });

    it('is ready once the whole file is there', () => {
        expect(describePreload({ start: 'ok' }, stats({ streamProgress: 1, downloadSpeed: 0, peers: 0 }))).toEqual({ phase: 'ready', percent: 100 });
    });

    it('is not ready for an empty file it knows nothing about', () => {
        expect(describePreload({ start: 'ok' }, stats({ streamLen: 0, streamProgress: 1 })).phase).toBe('waitingPeers');
    });

    it('reports paused', () => {
        expect(describePreload({ start: 'ok' }, stats({ engineState: 'paused', streamProgress: 0.5 }))).toEqual({ phase: 'paused', percent: 50 });
        expect(describePreload({ start: 'ok' }, stats({ swarmPaused: true, streamProgress: 0.5 })).phase).toBe('paused');
    });

    it('fails with the reason from the request or the engine', () => {
        expect(describePreload({ start: 'failed', startError: 'cache/download responded 500' }, null))
            .toEqual({ phase: 'failed', cause: 'start', reason: 'cache/download responded 500' });
        expect(describePreload({ start: 'ok' }, stats({ engineState: 'error', engineError: 'disk full' })))
            .toEqual({ phase: 'failed', cause: 'engine', reason: 'disk full' });
    });

    it('fails (and so stops polling) once the torrent left the engine', () => {
        const status = describePreload({ start: 'ok' }, GONE);
        expect(status).toEqual({ phase: 'failed', cause: 'gone', reason: null });
        expect(isSettled(status)).toBe(true);
    });

    it('fails loud on an unknown start state', () => {
        expect(() => describePreload({ start: 'maybe' }, stats({}))).toThrow(/unknown start/);
    });
});

describe('nextStats', () => {
    const live = stats({ streamProgress: 0.2 });

    it('no answer before any numbers is still starting', () => {
        expect(nextStats(null, null)).toBe(null);
    });

    it('no answer after real numbers means the torrent is gone, and it stays gone', () => {
        expect(nextStats(live, null)).toBe(GONE);
        expect(nextStats(GONE, live)).toBe(GONE);
    });

    it('a fresh answer replaces the last', () => {
        expect(nextStats(null, live)).toBe(live);
        expect(nextStats(stats({}), live)).toBe(live);
    });
});

describe('isSettled', () => {
    it('stops asking once hidden, ready or failed', () => {
        expect(isSettled({ phase: 'hidden' })).toBe(true);
        expect(isSettled({ phase: 'ready' })).toBe(true);
        expect(isSettled({ phase: 'failed' })).toBe(true);
        expect(isSettled({ phase: 'downloading' })).toBe(false);
        expect(isSettled({ phase: 'waitingPeers' })).toBe(false);
    });
});

describe('ringParts (the ring on the next-episode button)', () => {
    it('draws the ring and its track only while the preload works or has stopped', () => {
        for (const phase of ['starting', 'waitingPeers', 'downloading', 'paused', 'failed']) {
            expect(ringParts(phase)).toEqual({ track: true, ring: 'shown', badge: false });
        }
    });

    it('on ready the ring completes and fades, the track is hidden, and a checkmark badge stays', () => {
        expect(ringParts('ready')).toEqual({ track: false, ring: 'complete-then-fade', badge: true });
    });
});

describe('detailsKeys (the next-episode tooltip)', () => {
    it('on ready it says the next episode is ready to play, and what that means', () => {
        expect(detailsKeys('ready')).toEqual({ title: 'PRELOAD_NEXT_READY', explain: 'PRELOAD_READY_EXPLAIN' });
    });

    it('while working it explains what ready will mean; a failure has no extra lines', () => {
        for (const phase of ['starting', 'waitingPeers', 'downloading', 'paused']) {
            expect(detailsKeys(phase)).toEqual({ title: null, explain: 'PRELOAD_READY_MEANS' });
        }
        expect(detailsKeys('failed')).toEqual({ title: null, explain: null });
    });

    it('every key it names exists in en-US.json', () => {
        const en = require('../../../packages/translations/en-US.json');
        for (const phase of ['starting', 'waitingPeers', 'downloading', 'paused', 'ready', 'failed']) {
            const { title, explain } = detailsKeys(phase);
            for (const key of [title, explain].filter(Boolean)) expect(typeof en[key]).toBe('string');
        }
    });
});
