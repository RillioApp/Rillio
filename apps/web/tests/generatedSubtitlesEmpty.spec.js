// An AI ("Generated") track with no lines yet is a valid, empty track, not a
// broken file. Measured in the 0.1.55 dev-shell check: every AI start showed
// "Failed to load external subtitles" (code 70) before its first line, and a
// variant switch kept the OLD variant's lines on screen (up to 17 s) because
// the empty swap was rejected with "Missing subtitle track cues". A real
// subtitle FILE with no cues still fails loudly.

const subtitlesParser = require('../../../packages/video/src/withHTMLSubtitles/subtitlesParser');
const withHTMLSubtitles = require('../../../packages/video/src/withHTMLSubtitles/withHTMLSubtitles');

const EMPTY_VTT = 'WEBVTT\n\n';
const VTT_A = 'WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nfrom the English audio\n';

function fakeElement() {
    const children = [];
    return {
        style: {},
        children,
        appendChild: (child) => children.push(child),
        removeChild: () => children.pop(),
        hasChildNodes: () => children.length > 0,
        get lastChild() { return children[children.length - 1]; },
        querySelector: () => null,
    };
}

beforeAll(() => {
    global.window = global.window || global;
    // vtt.js builds cues with the browser's VTTCue; Node has none.
    global.window.VTTCue = global.window.VTTCue || function VTTCue(startTime, endTime, text) {
        this.startTime = startTime;
        this.endTime = endTime;
        this.text = text;
    };
    global.HTMLElement = function HTMLElement() {};
    global.document = { createElement: fakeElement };
    global.requestAnimationFrame = () => 1;
    global.cancelAnimationFrame = () => {};
    // The layer lays its lines out again when the window resizes.
    global.window.addEventListener = () => {};
    global.window.removeEventListener = () => {};
});

function StubVideo() {
    this.on = () => {};
    this.dispatch = () => {};
}
StubVideo.manifest = { name: 'Stub', external: false, props: [], commands: [], events: [] };
StubVideo.canPlayStream = () => Promise.resolve(true);

function newVideo() {
    const Video = withHTMLSubtitles(StubVideo);
    const container = Object.assign(Object.create(global.HTMLElement.prototype), fakeElement());
    const video = new Video({ containerElement: container });
    const errors = [];
    video.on('error', (error) => errors.push(error));
    return { video, errors };
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe('the parser', () => {
    it('rejects a subtitle file without cues', async () => {
        await expect(subtitlesParser.parse(EMPTY_VTT)).rejects.toThrow('Missing subtitle track cues');
    });

    it('accepts an empty track when told it may be empty', async () => {
        const result = await subtitlesParser.parse(EMPTY_VTT, { allowEmpty: true });
        expect(result.times).toEqual([]);
        expect(result.cues).toEqual([]);
    });
});

describe('the subtitle layer', () => {
    it('never takes the pointer (a resting pointer must not keep the controls up)', () => {
        const Video = withHTMLSubtitles(StubVideo);
        const container = Object.assign(Object.create(global.HTMLElement.prototype), fakeElement());
        new Video({ containerElement: container });
        expect(container.children[0].style.pointerEvents).toBe('none');
    });

    it('drops the AI track language back to auto when none is sent', () => {
        const { video } = newVideo();
        const langs = [];
        video.on('propChanged', (name, tracks) => {
            if (name === 'extraSubtitlesTracks') langs.push(tracks.find((track) => track.id === 'GENERATED').lang);
        });
        video.dispatch({ type: 'observeProp', propName: 'extraSubtitlesTracks' });
        video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: EMPTY_VTT, lang: 'en' } });
        video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: EMPTY_VTT } });
        expect(langs).toEqual(['en', 'auto']);
    });
});

describe('an AI track with no lines yet', () => {
    it('selects without an error', async () => {
        const { video, errors } = newVideo();
        video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: EMPTY_VTT } });
        video.dispatch({ type: 'setProp', propName: 'selectedExtraSubtitlesTrackId', propValue: 'GENERATED' });
        await flush();
        expect(errors).toEqual([]);
    });

    it('replaces the shown lines when a new variant starts empty', async () => {
        const { video, errors } = newVideo();
        const loaded = [];
        video.on('extraSubtitlesTrackLoaded', (track, cues) => loaded.push(cues));
        video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: VTT_A } });
        video.dispatch({ type: 'setProp', propName: 'selectedExtraSubtitlesTrackId', propValue: 'GENERATED' });
        await flush();
        expect(loaded).toEqual([[[1000, 2000]]]);

        const warn = jest.spyOn(console, 'error').mockImplementation(() => {});
        video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: EMPTY_VTT } });
        await flush();
        expect(warn).not.toHaveBeenCalled();
        warn.mockRestore();
        expect(errors).toEqual([]);
    });
});
