// Copyright (C) 2017-2026 Smart code 203358507

// The playback speed the viewer picks is kept for the next episode (Michael
// 2026-12-18): the player saves it in the stream state, which the core
// carries to every later episode of the series (StreamsBucket::series_choices,
// pinned by the core's own tests), and applies the remembered speed to the
// file that opens. The hold-to-2x boost is never saved.
//
// The real hook drives the real video layers against a fake mpv, because the
// fault was in their order: withStreamingServer reports `stream` the moment a
// load is asked for, ShellVideo has no stream (or still the last one) until
// the shell's handshake answers, and its load then sets mpv to 1x. The hook is
// transpiled here and given a React whose effects this file runs by hand (no
// DOM test environment or React renderer is installed).

// Asks a browser which codecs it plays; the shell path never reads the answer.
jest.mock('../../../packages/video/src/mediaCapabilities', () => ({ formats: [], videoCodecs: [], audioCodecs: [], maxAudioChannels: 2 }));

const fs = require('fs');
const path = require('path');
const ts = require('typescript');
const EventEmitter = require('eventemitter3');
const ShellVideo = require('../../../packages/video/src/ShellVideo/ShellVideo');
const withStreamingServer = require('../../../packages/video/src/withStreamingServer');

const PLAYER = path.join(__dirname, '../src/routes/Player');
const DURATION = 1440;

global.window = global.window || {};

const fakeMpv = () => {
    const bus = new EventEmitter();
    const sent = [];
    return {
        sent,
        report: (name, data) => bus.emit('mpv-prop-change', { name, data }),
        // What mpv plays at: the last speed it was told.
        speed: () => sent.filter(([method, args]) => method === 'mpv-set-prop' && args[0] === 'speed').map(([, args]) => args[1]).pop(),
        on: (name, listener) => bus.on(name, listener),
        off: (name, listener) => bus.off(name, listener),
        send: (method, ...args) => {
            sent.push([method, ...args]);
            if (method === 'mpv-observe-prop' && args[0] === 'mpv-version') {
                Promise.resolve().then(() => bus.emit('mpv-prop-change', { name: 'mpv-version', data: 'mpv v0.41.0' }));
            }
            if (method === 'rillio-stream-cb-query') {
                Promise.resolve().then(() => bus.emit('rillio-stream-cb', { available: false }));
            }
        },
    };
};

// The load's promise chain (server url, stream conversion, handshake) to its end.
const PROMISE_TURNS = 50;
const settled = async () => {
    for (let i = 0; i < PROMISE_TURNS; i++) await Promise.resolve();
};

const loadHook = (React) => {
    const source = fs.readFileSync(path.join(PLAYER, 'usePlaybackSpeed.ts'), 'utf8');
    const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020, esModuleInterop: true } });
    const module = { exports: {} };
    new Function('require', 'module', 'exports', outputText)((id) => {
        if (id !== 'react') throw new Error('Unexpected import ' + id);
        return { __esModule: true, default: React };
    }, module, module.exports);
    return module.exports.default;
};

// A player page: the hook, rendered again on every change of the video state
// or of the core's stream state, over the shell's video layers.
const openPlayer = () => {
    const mpv = fakeMpv();
    const video = new (withStreamingServer(ShellVideo))({ shellTransport: mpv });
    const state = { stream: null, playbackSpeed: null };
    const saved = [];
    let storedSpeed;
    let ref = null;
    let effect = null;
    let page = null;
    const usePlaybackSpeed = loadHook({
        useRef: (value) => { ref = ref ?? { current: value }; return ref; },
        useCallback: (callback) => callback,
        useEffect: (run, deps) => {
            if (effect !== null && deps.every((dep, i) => Object.is(dep, effect.deps[i]))) return;
            effect = { deps, run };
        },
    });
    const render = () => {
        page = usePlaybackSpeed({
            state,
            setPlaybackSpeed: (rate) => video.dispatch({ type: 'setProp', propName: 'playbackSpeed', propValue: rate }),
        }, storedSpeed, (partial) => {
            saved.push(partial);
            storedSpeed = partial.playbackSpeed;
        });
        const run = effect.run;
        effect.run = () => {};
        run();
    };
    const onProp = (name, value) => { state[name] = value; render(); };
    video.on('propValue', onProp);
    video.on('propChanged', onProp);
    ['stream', 'loaded', 'playbackSpeed'].forEach((propName) => video.dispatch({ type: 'observeProp', propName }));
    return {
        mpv,
        saved,
        changeSpeed: (...args) => { page.onPlaybackSpeedChanged(...args); render(); },
        chosenSpeed: () => page.playbackSpeed.current,
        remember: (speed) => { storedSpeed = speed; render(); },
        askLoad: (url) => video.dispatch({
            type: 'command',
            commandName: 'load',
            commandArgs: { stream: { url }, streamingServerURL: null, platform: 'windows', videoMode: null },
        }),
        fileOpens: () => mpv.report('duration', DURATION),
    };
};

const play = async (player, url) => {
    player.askLoad(url);
    await settled();
    player.fileOpens();
};

const EPISODE_1 = 'http://127.0.0.1:8766/episode-1.mkv';
const EPISODE_2 = 'http://127.0.0.1:8766/episode-2.mkv';

describe('playback speed across episodes', () => {
    let warn;
    beforeEach(() => {
        jest.useFakeTimers();
        warn = jest.spyOn(console, 'warn').mockImplementation(() => {});
    });
    afterEach(() => {
        warn.mockRestore();
        jest.useRealTimers();
    });

    it('a speed remembered before mpv has a file plays once the file opens', async () => {
        const player = openPlayer();
        player.remember(1.5);
        await play(player, EPISODE_1);
        expect(player.mpv.speed()).toBe(1.5);
        expect(player.chosenSpeed()).toBe(1.5);
        // Asked for when it could be played, so nothing was dropped.
        expect(warn).not.toHaveBeenCalled();
    });

    it('the next episode in the same player plays at the speed picked in the last one', async () => {
        const player = openPlayer();
        await play(player, EPISODE_1);
        expect(player.mpv.speed()).toBe(1);
        player.changeSpeed(1.5);
        expect(player.saved).toEqual([{ playbackSpeed: 1.5 }]);
        await play(player, EPISODE_2);
        expect(player.mpv.speed()).toBe(1.5);
    });

    it('a speed the core reports after the file opened is played, 1x included', async () => {
        const player = openPlayer();
        player.remember(1.5);
        await play(player, EPISODE_1);
        expect(player.mpv.speed()).toBe(1.5);
        player.remember(1);
        expect(player.mpv.speed()).toBe(1);
    });

    it('back to 1x is a choice too: it is saved', async () => {
        const player = openPlayer();
        player.remember(1.5);
        await play(player, EPISODE_1);
        player.changeSpeed(1);
        expect(player.saved).toEqual([{ playbackSpeed: 1 }]);
        await play(player, EPISODE_2);
        expect(player.mpv.speed()).toBe(1);
    });

    it('the hold-to-2x boost is never saved and gives the remembered speed back', async () => {
        const player = openPlayer();
        player.remember(1.5);
        await play(player, EPISODE_1);
        player.changeSpeed(2, true);
        expect(player.mpv.speed()).toBe(2);
        player.changeSpeed(player.chosenSpeed());
        expect(player.mpv.speed()).toBe(1.5);
        expect(player.saved).toEqual([]);
    });

    it('a speed set while no file is open is dropped with a warning, not in silence', () => {
        const mpv = fakeMpv();
        const video = new ShellVideo({ shellTransport: mpv });
        video.dispatch({ type: 'setProp', propName: 'playbackSpeed', propValue: 1.5 });
        expect(mpv.speed()).toBe(undefined);
        expect(warn).toHaveBeenCalledTimes(1);
    });

    it('the player uses the hook with the core\'s stream state', () => {
        const source = fs.readFileSync(path.join(PLAYER, 'Player.tsx'), 'utf8');
        expect(source).toContain('usePlaybackSpeed(video, player.streamState?.playbackSpeed, streamStateChanged)');
    });
});
