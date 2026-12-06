// Copyright (C) 2017-2026 Smart code 203358507

const { describePreload, isSettled } = require('../src/routes/Player/preloadStatus');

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
            .toEqual({ phase: 'failed', reason: 'cache/download responded 500' });
        expect(describePreload({ start: 'ok' }, stats({ engineState: 'error', engineError: 'disk full' })))
            .toEqual({ phase: 'failed', reason: 'disk full' });
    });

    it('fails loud on an unknown start state', () => {
        expect(() => describePreload({ start: 'maybe' }, stats({}))).toThrow(/unknown start/);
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
