// The AI ("Generated") subtitle track is replaced in place while it is shown:
// a new batch of lines, or another AI variant picked from the menu, arrives
// as `setGeneratedSubtitles` with the selected track already GENERATED.
// Measured in the dev shell (2026-12-07): that path called `.then` on the
// converter's plain string, threw "convert(...).then is not a function", and
// the old lines stayed on screen until subtitles were turned off and on.

jest.mock('../../../packages/video/src/withHTMLSubtitles/subtitlesParser', () => ({
    parse: jest.fn((text) => Promise.resolve({ times: [], text })),
}));

const subtitlesParser = require('../../../packages/video/src/withHTMLSubtitles/subtitlesParser');
const withHTMLSubtitles = require('../../../packages/video/src/withHTMLSubtitles/withHTMLSubtitles');

const VTT_A = 'WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nfrom the English audio\n';
const VTT_B = 'WEBVTT\n\n00:00:01.000 --> 00:00:02.000\ndall\'audio italiano\n';

function fakeElement() {
    return {
        style: {},
        appendChild: () => {},
        removeChild: () => {},
        hasChildNodes: () => false,
        querySelector: () => null,
    };
}

beforeAll(() => {
    global.HTMLElement = function HTMLElement() {};
    global.document = { createElement: fakeElement };
    global.requestAnimationFrame = () => 1;
    global.cancelAnimationFrame = () => {};
    // The layer lays its lines out again when the window resizes.
    global.window = global.window || global;
    global.window.addEventListener = () => {};
    global.window.removeEventListener = () => {};
});

function StubVideo() {
    this.on = () => {};
    this.dispatch = () => {};
}
StubVideo.manifest = { name: 'Stub', external: false, props: [], commands: [], events: [] };
StubVideo.canPlayStream = () => Promise.resolve(true);

function shownVideo() {
    const Video = withHTMLSubtitles(StubVideo);
    const container = Object.assign(Object.create(global.HTMLElement.prototype), fakeElement());
    const video = new Video({ containerElement: container });
    video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: VTT_A } });
    video.dispatch({ type: 'setProp', propName: 'selectedExtraSubtitlesTrackId', propValue: 'GENERATED' });
    return video;
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe('the shown AI subtitle track takes new text in place', () => {
    beforeEach(() => subtitlesParser.parse.mockClear());

    it('parses the new text when the AI track is already selected', async () => {
        const video = shownVideo();
        await flush();
        expect(subtitlesParser.parse).toHaveBeenLastCalledWith(VTT_A, { allowEmpty: true });

        expect(() => video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: VTT_B } })).not.toThrow();
        await flush();
        expect(subtitlesParser.parse).toHaveBeenLastCalledWith(VTT_B, { allowEmpty: true });
    });

    it('converts SRT text the same way as a first load does', async () => {
        const video = shownVideo();
        await flush();
        video.dispatch({ type: 'command', commandName: 'setGeneratedSubtitles', commandArgs: { text: '1\n00:00:01,000 --> 00:00:02,000\nline\n' } });
        await flush();
        expect(subtitlesParser.parse.mock.calls.at(-1)[0]).toMatch(/^WEBVTT/);
    });
});
