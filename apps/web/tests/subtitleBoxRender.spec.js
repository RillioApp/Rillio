// Copyright (C) 2017-2026 Smart code 203358507

// The HTML subtitle layer sizes the AI track to the picture's box and tells
// the layout what a line may take there (`extraSubtitlesFit`); addon and
// local tracks keep the full width they always had. Review on the first
// round: the box applied to every track, and the AI track's 42-character
// lines wrapped into 3 or 4 in it at size 150.

jest.mock('../../../packages/video/src/withHTMLSubtitles/subtitlesParser', () => ({
    // One cue from 0 to 5 s (the times a cue starts or ends at).
    parse: jest.fn(() => Promise.resolve({ times: [0, 5000], cues: [], 0: [], 5000: [] })),
}));
jest.mock('../../../packages/video/src/withHTMLSubtitles/subtitlesRenderer', () => ({
    render: jest.fn(() => [{ style: {}, textContent: global.cueText }]),
}));

const subtitlesRenderer = require('../../../packages/video/src/withHTMLSubtitles/subtitlesRenderer');
const withHTMLSubtitles = require('../../../packages/video/src/withHTMLSubtitles/withHTMLSubtitles');
const { subtitleBoxWidth, textRoom } = require('../../../packages/video/src/withHTMLSubtitles/subtitleBox');

const VTT = 'WEBVTT\n\n00:00:00.000 --> 00:00:05.000\nline\n';
const WIDTH = 1280;
const HEIGHT = 720;
const FAMILY = '"Nunito Sans", sans-serif';

function fakeElement() {
    return {
        style: {},
        appendChild: () => {},
        removeChild: () => {},
        hasChildNodes: () => false,
        querySelector: () => null,
    };
}

// What the shown cue says and the line boxes the page drew it in (one rect
// per line here; the browser gives one per text run on a line).
const lineRects = (count) => Array.from({ length: count }, (_, k) => ({ top: 600 + k * 40, height: 40, width: 300 }));

beforeEach(() => {
    global.cueText = 'line';
    global.shownRects = lineRects(1);
});

beforeAll(() => {
    global.HTMLElement = function HTMLElement() {};
    global.document = {
        createElement: fakeElement,
        createRange: () => ({ selectNodeContents: () => {}, getClientRects: () => global.shownRects }),
    };
    global.requestAnimationFrame = () => 1;
    global.cancelAnimationFrame = () => {};
    global.window = global.window || global;
    global.window.addEventListener = () => {};
    global.window.removeEventListener = () => {};
    global.window.innerWidth = WIDTH;
    global.window.innerHeight = HEIGHT;
    global.window.getComputedStyle = () => ({ fontStyle: 'normal', fontWeight: '400', fontFamily: FAMILY });
    global.fetch = () => Promise.resolve({ ok: true, text: () => Promise.resolve(VTT) });
});

function StubVideo() {
    const listeners = {};
    this.on = (name, listener) => { listeners[name] = listener; };
    this.dispatch = () => {};
    this.emit = (name, ...args) => listeners[name](...args);
}
StubVideo.manifest = { name: 'Stub', external: false, props: [], commands: [], events: [] };
StubVideo.canPlayStream = () => Promise.resolve(true);

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

function player() {
    let inner = null;
    function Inner() {
        StubVideo.call(this);
        inner = this;
    }
    Inner.manifest = StubVideo.manifest;
    const Video = withHTMLSubtitles(Inner);
    const container = Object.assign(Object.create(global.HTMLElement.prototype), fakeElement(), { clientWidth: WIDTH, clientHeight: HEIGHT });
    const video = new Video({ containerElement: container });
    const props = [];
    video.on('propValue', (name, value) => props.push([name, value]));
    video.on('propChanged', (name, value) => props.push([name, value]));
    return { video, inner, props };
}

async function shownCue({ video, inner }, select) {
    select(video);
    await flush();
    subtitlesRenderer.render.mockClear();
    inner.emit('propChanged', 'time', 1000);
    video.dispatch({ type: 'setProp', propName: 'extraSubtitlesDelay', propValue: 0 });
    expect(subtitlesRenderer.render).toHaveBeenCalled();
    return subtitlesRenderer.render.mock.results.at(-1).value[0];
}

describe('the subtitle box applies to the AI track only', () => {
    it('an addon track keeps the full width', async () => {
        const shown = player();
        const cue = await shownCue(shown, (video) => {
            video.dispatch({ type: 'command', commandName: 'addExtraSubtitlesTracks', commandArgs: { tracks: [{ id: 'addon', url: 'http://addon/1.vtt', lang: 'eng', label: 'English', origin: 'Addon' }] } });
            video.dispatch({ type: 'setProp', propName: 'selectedExtraSubtitlesTrackId', propValue: 'addon' });
        });
        expect(cue.style.maxWidth).toBeUndefined();
        expect(cue.style.boxSizing).toBeUndefined();
    });

    it('the AI track wraps in the picture\'s box', async () => {
        const shown = player();
        const cue = await shownCue(shown, (video) => {
            video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: VTT } });
            video.dispatch({ type: 'setProp', propName: 'selectedExtraSubtitlesTrackId', propValue: 'GENERATED' });
        });
        expect(cue.style.maxWidth).toBe(`${subtitleBoxWidth({ width: WIDTH, height: HEIGHT }, null, 'contain')}px`);
        expect(cue.style.boxSizing).toBe('border-box');
    });
});

// Review round 2: the canvas measure the layout fits lines with was never
// checked against the page. An AI cue shown on more (or fewer) lines than it
// was laid out on is reported, loudly.
describe('an AI cue is shown on the lines it was laid out on', () => {
    // The box the renderer has now (extraSubtitlesFit).
    const currentFit = ({ video, props }) => {
        video.dispatch({ type: 'observeProp', propName: 'extraSubtitlesFit' });
        return props.filter(([name]) => name === 'extraSubtitlesFit').at(-1)[1];
    };
    // An AI track laid out for `fit` (by default the renderer's current one).
    const showAi = (shown, fit = currentFit(shown)) => shownCue(shown, (video) => {
        video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: VTT, fit } });
        video.dispatch({ type: 'setProp', propName: 'selectedExtraSubtitlesTrackId', propValue: 'GENERATED' });
    });
    let error;
    beforeEach(() => {
        error = jest.spyOn(console, 'error').mockImplementation(() => {});
    });
    afterEach(() => error.mockRestore());

    it('says nothing when the page draws the laid-out lines', async () => {
        global.cueText = 'We crossed the river\nbefore the sun came up.';
        // Two runs of text on the second line: still two lines.
        global.shownRects = [...lineRects(2), { top: 640, height: 40, width: 20 }];
        await showAi(player());
        expect(error).not.toHaveBeenCalled();
    });

    it('reports a cue the page wrapped into more lines', async () => {
        global.cueText = 'We crossed the river\nbefore the sun came up.';
        global.shownRects = lineRects(3);
        await showAi(player());
        expect(error).toHaveBeenCalledWith(expect.stringMatching(/laid out on 2 lines is shown on 3/));
    });

    it('says nothing while the layout has not caught up with a new box (a resize under way)', async () => {
        // Review round 3: the renderer takes a new box at once while the
        // layout waits for the resize to settle; comparing the new box with
        // the old layout logged false alarms.
        global.cueText = 'We crossed the river\nbefore the sun came up.';
        global.shownRects = lineRects(4);
        const shown = player();
        const now = currentFit(shown);
        await showAi(shown, { ...now, room: now.room + 200 });
        expect(error).not.toHaveBeenCalled();
        // Laid out with no box at all: nothing to compare either.
        await showAi(player(), null);
        expect(error).not.toHaveBeenCalled();
    });

    it('checks a track replaced in place once it is laid out for the box shown', async () => {
        global.cueText = 'We crossed the river\nbefore the sun came up.';
        global.shownRects = lineRects(3);
        const shown = player();
        const now = currentFit(shown);
        await showAi(shown, { ...now, room: now.room + 200 });
        expect(error).not.toHaveBeenCalled();
        shown.video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: VTT, fit: now } });
        await flush();
        shown.inner.emit('propChanged', 'time', 2000);
        shown.video.dispatch({ type: 'setProp', propName: 'extraSubtitlesDelay', propValue: 0 });
        expect(error).toHaveBeenCalledWith(expect.stringMatching(/laid out on 2 lines is shown on 3/));
    });

    it('leaves an addon track alone', async () => {
        global.cueText = 'one line';
        global.shownRects = lineRects(3);
        await shownCue(player(), (video) => {
            video.dispatch({ type: 'command', commandName: 'addExtraSubtitlesTracks', commandArgs: { tracks: [{ id: 'addon', url: 'http://addon/1.vtt', lang: 'eng', label: 'English', origin: 'Addon' }] } });
            video.dispatch({ type: 'setProp', propName: 'selectedExtraSubtitlesTrackId', propValue: 'addon' });
        });
        expect(error).not.toHaveBeenCalled();
    });
});

describe('extraSubtitlesFit', () => {
    const SIZE = 150;
    const fontPx = (size) => Math.floor(size / 25) * Math.min(WIDTH, HEIGHT) / 100;

    it('is the box\'s text room and the cue\'s font, and follows the size', () => {
        const { video, props } = player();
        video.dispatch({ type: 'setProp', propName: 'extraSubtitlesSize', propValue: SIZE });
        video.dispatch({ type: 'observeProp', propName: 'extraSubtitlesFit' });
        const box = subtitleBoxWidth({ width: WIDTH, height: HEIGHT }, null, 'contain');
        const fits = () => props.filter(([name]) => name === 'extraSubtitlesFit').map(([, value]) => value);
        expect(fits().at(-1)).toEqual({ room: textRoom(box, fontPx(SIZE)), font: `normal 400 ${fontPx(SIZE)}px ${FAMILY}` });
        video.dispatch({ type: 'setProp', propName: 'extraSubtitlesSize', propValue: 100 });
        expect(fits().at(-1)).toEqual({ room: textRoom(box, fontPx(100)), font: `normal 400 ${fontPx(100)}px ${FAMILY}` });
    });

    it('follows the picture: a 4:3 picture has the wider share of a narrower picture', () => {
        const { video, inner, props } = player();
        video.dispatch({ type: 'setProp', propName: 'extraSubtitlesSize', propValue: SIZE });
        video.dispatch({ type: 'observeProp', propName: 'extraSubtitlesFit' });
        inner.emit('propChanged', 'pictureAspect', 4 / 3);
        const last = props.filter(([name]) => name === 'extraSubtitlesFit').at(-1)[1];
        expect(last.room).toBeCloseTo(textRoom(0.9 * HEIGHT * 4 / 3, fontPx(SIZE)), 6);
    });
});
