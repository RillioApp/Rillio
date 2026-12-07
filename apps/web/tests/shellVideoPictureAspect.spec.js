// The picture's display aspect as ShellVideo reports it from mpv's
// video-params: the HTML subtitle box is a share of the picture as shown
// (withHTMLSubtitles/subtitleBox), so it needs the shape mpv displays, pixel
// aspect and rotation applied, and nothing between files.

const EventEmitter = require('eventemitter3');
const ShellVideo = require('../../../packages/video/src/ShellVideo/ShellVideo');

function fakeMpv() {
    const bus = new EventEmitter();
    return {
        report: (name, data) => bus.emit('mpv-prop-change', { name, data }),
        on: (name, listener) => bus.on(name, listener),
        off: (name, listener) => bus.off(name, listener),
        send: (method, ...args) => {
            if (method === 'mpv-observe-prop' && args[0] === 'mpv-version') {
                Promise.resolve().then(() => bus.emit('mpv-prop-change', { name: 'mpv-version', data: 'mpv v0.41.0' }));
            }
            if (method === 'rillio-stream-cb-query') {
                Promise.resolve().then(() => bus.emit('rillio-stream-cb', { available: false }));
            }
        },
    };
}

global.window = global.window || {};
beforeEach(() => jest.useFakeTimers());
afterEach(() => jest.useRealTimers());
const flush = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
};

function playing() {
    const mpv = fakeMpv();
    const video = new ShellVideo({ shellTransport: mpv });
    const state = {};
    video.on('propValue', (name, value) => { state[name] = value; });
    video.on('propChanged', (name, value) => { state[name] = value; });
    video.dispatch({ type: 'observeProp', propName: 'pictureAspect' });
    video.dispatch({
        type: 'command',
        commandName: 'load',
        commandArgs: { stream: { url: 'http://127.0.0.1:8766/film.mkv' }, platform: 'windows', videoMode: null },
    });
    return { mpv, video, state };
}

test('is unknown before the first frame', async () => {
    const { state } = playing();
    await flush();
    expect(state.pictureAspect).toBeNull();
});

test('is the display size mpv reports, pixel aspect applied', async () => {
    const { mpv, state } = playing();
    await flush();
    // Anamorphic DVD: 720x480 stored, shown 853x480.
    mpv.report('video-params', { w: 720, h: 480, dw: 853, dh: 480, rotate: 0 });
    expect(state.pictureAspect).toBeCloseTo(853 / 480, 9);
});

test('is turned a quarter for a rotated picture', async () => {
    const { mpv, state } = playing();
    await flush();
    mpv.report('video-params', { w: 1920, h: 1080, dw: 1920, dh: 1080, rotate: 90 });
    expect(state.pictureAspect).toBeCloseTo(1080 / 1920, 9);
});

test('is unknown again once the file is unloaded', async () => {
    const { mpv, video, state } = playing();
    await flush();
    mpv.report('video-params', { w: 1440, h: 1080, dw: 1440, dh: 1080, rotate: 0 });
    expect(state.pictureAspect).toBeCloseTo(4 / 3, 9);
    video.dispatch({ type: 'command', commandName: 'unload' });
    expect(state.pictureAspect).toBeNull();
});
