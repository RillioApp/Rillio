// Which audio track is playing, as ShellVideo reports it, against a fake
// shell that behaves like mpv's property observers: a property is reported
// only when its value CHANGES. The web sets `aid` itself (the preferred audio
// language), which sets mpv's `aid` option, so the next file of the same
// layout plays that track again and `aid` goes 2 -> 2: mpv says nothing.
// Measured in the dev shell (STATUS.md, ai-subs-track-truth): the second load
// left selectedAudioTrackId null while English played, and AI subtitles said
// "No audio track is selected". `track-list` is reported on every load (it
// empties on stop) and names the selected track, so it is the truth.

const EventEmitter = require('eventemitter3');
const ShellVideo = require('../../../packages/video/src/ShellVideo/ShellVideo');

const URL = 'http://127.0.0.1:8766/dual-audio.mkv';

function fakeMpv() {
    const bus = new EventEmitter();
    const sent = [];
    const reported = new Map();
    // mpv's observer: one report per change of value, none for the same value.
    const report = (name, data) => {
        const key = JSON.stringify(data);
        if (reported.get(name) === key) return;
        reported.set(name, key);
        bus.emit('mpv-prop-change', { name, data });
    };
    return {
        sent,
        report,
        on: (name, listener) => bus.on(name, listener),
        off: (name, listener) => bus.off(name, listener),
        send: (method, ...args) => {
            sent.push([method, ...args]);
            if (method === 'mpv-observe-prop' && args[0] === 'mpv-version') {
                Promise.resolve().then(() => report('mpv-version', 'mpv v0.41.0'));
            }
            if (method === 'rillio-stream-cb-query') {
                Promise.resolve().then(() => bus.emit('rillio-stream-cb', { available: false }));
            }
        },
    };
}

// The fixture's tracks as the shipped libmpv lists them (trimmed), plus two
// subtitle tracks.
const trackList = (selectedAid, selectedSid = null) => [
    { id: 1, type: 'video', selected: true, codec: 'h264' },
    { id: 1, type: 'audio', lang: 'ita', title: 'Italiano', default: true, selected: selectedAid === 1 },
    { id: 2, type: 'audio', lang: 'eng', title: 'English', default: false, selected: selectedAid === 2 },
    { id: 1, type: 'sub', lang: 'eng', title: 'English', default: false, selected: selectedSid === 1 },
    { id: 2, type: 'sub', lang: 'jpn', title: 'Japanese', default: false, selected: selectedSid === 2 },
];

global.window = global.window || {};
beforeEach(() => jest.useFakeTimers());
afterEach(() => jest.useRealTimers());
const flush = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
};

function build(mpv) {
    const video = new ShellVideo({ shellTransport: mpv });
    const state = {};
    video.on('propValue', (name, value) => { state[name] = value; });
    video.on('propChanged', (name, value) => { state[name] = value; });
    video.dispatch({ type: 'observeProp', propName: 'selectedAudioTrackId' });
    video.dispatch({ type: 'observeProp', propName: 'audioTracks' });
    video.dispatch({ type: 'observeProp', propName: 'selectedSubtitlesTrackId' });
    video.dispatch({ type: 'observeProp', propName: 'subtitlesTracks' });
    return { video, state };
}

const load = (video) => video.dispatch({
    type: 'command',
    commandName: 'load',
    commandArgs: { stream: { url: URL }, platform: 'windows', videoMode: null },
});

// What mpv reports while a file opens with `aid` selected: the tracks, the
// selection, the aid (which mpv drops when it did not change).
const opens = (mpv, aid) => {
    mpv.report('track-list', trackList(aid));
    mpv.report('aid', aid);
};
// What mpv reports on `stop`: no tracks; `aid` reads as the option, which the
// web set to the same number, so it does not change.
const stops = (mpv) => mpv.report('track-list', []);

test('the playing audio track is known on the first load', async () => {
    const mpv = fakeMpv();
    const { video, state } = build(mpv);
    load(video);
    await flush();
    opens(mpv, 2);
    expect(state.selectedAudioTrackId).toBe('EMBEDDED_2');
});

test('the playing audio track is known again when the same file loads a second time', async () => {
    const mpv = fakeMpv();
    const { video, state } = build(mpv);
    load(video);
    await flush();
    opens(mpv, 2);
    load(video);
    stops(mpv);
    await flush();
    expect(state.selectedAudioTrackId).toBe(null);
    opens(mpv, 2);
    expect(state.selectedAudioTrackId).toBe('EMBEDDED_2');
});

test('a new player visit on the same file knows the playing track', async () => {
    const mpv = fakeMpv();
    const first = build(mpv);
    load(first.video);
    await flush();
    opens(mpv, 2);
    first.video.dispatch({ type: 'command', commandName: 'destroy' });
    const second = build(mpv);
    load(second.video);
    stops(mpv);
    await flush();
    opens(mpv, 2);
    expect(second.state.selectedAudioTrackId).toBe('EMBEDDED_2');
});

test('the audio list marks the playing track, and a switch moves the mark and the id', async () => {
    const mpv = fakeMpv();
    const { video, state } = build(mpv);
    load(video);
    await flush();
    opens(mpv, 2);
    expect(state.audioTracks.map((t) => [t.id, t.mode])).toEqual([['EMBEDDED_1', 'disabled'], ['EMBEDDED_2', 'showing']]);
    opens(mpv, 1);
    expect(state.selectedAudioTrackId).toBe('EMBEDDED_1');
    expect(state.audioTracks.map((t) => [t.id, t.mode])).toEqual([['EMBEDDED_1', 'showing'], ['EMBEDDED_2', 'disabled']]);
});

test('no audio selected (aid=no) reads as no track', async () => {
    const mpv = fakeMpv();
    const { video, state } = build(mpv);
    load(video);
    await flush();
    mpv.report('track-list', trackList(null));
    mpv.report('aid', 'no');
    expect(state.selectedAudioTrackId).toBe(null);
});

// Subtitles have the same two faults: the list's `mode` compared mpv's number
// with an EMBEDDED_n id (never "showing"), and the shown track came from the
// observed `sid`, which mpv drops when it did not change. The web resets its
// copy on unload, and a sid that ends up where it was (the load's `sid no`
// and the series' choice coalesced between two observer passes, or a new
// visit on the same file) leaves it null while that track shows.
const showsSub = (mpv, sid) => {
    mpv.report('track-list', trackList(2, sid));
    mpv.report('sid', sid === null ? false : sid);
};

test('the subtitle list marks the shown track, and a switch moves the mark and the id', async () => {
    const mpv = fakeMpv();
    const { video, state } = build(mpv);
    load(video);
    await flush();
    showsSub(mpv, 2);
    expect(state.selectedSubtitlesTrackId).toBe('EMBEDDED_2');
    expect(state.subtitlesTracks.map((t) => [t.id, t.mode])).toEqual([['EMBEDDED_1', 'disabled'], ['EMBEDDED_2', 'showing']]);
    showsSub(mpv, 1);
    expect(state.selectedSubtitlesTrackId).toBe('EMBEDDED_1');
    expect(state.subtitlesTracks.map((t) => [t.id, t.mode])).toEqual([['EMBEDDED_1', 'showing'], ['EMBEDDED_2', 'disabled']]);
});

test('the shown subtitle track is known again when the same file loads a second time', async () => {
    const mpv = fakeMpv();
    const { video, state } = build(mpv);
    load(video);
    await flush();
    showsSub(mpv, 2);
    load(video);
    stops(mpv);
    await flush();
    expect(state.selectedSubtitlesTrackId).toBe(null);
    showsSub(mpv, 2);
    expect(state.selectedSubtitlesTrackId).toBe('EMBEDDED_2');
});

test('subtitles off (sid=no) reads as no track, every track disabled', async () => {
    const mpv = fakeMpv();
    const { video, state } = build(mpv);
    load(video);
    await flush();
    showsSub(mpv, 1);
    showsSub(mpv, null);
    expect(state.selectedSubtitlesTrackId).toBe(null);
    expect(state.subtitlesTracks.map((t) => t.mode)).toEqual(['disabled', 'disabled']);
});
