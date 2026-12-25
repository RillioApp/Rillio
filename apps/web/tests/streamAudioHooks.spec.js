// The hooks of common/wantedStreamAudio.ts, run for real: the module is
// transpiled here and given a React whose effects this file runs by hand (no
// DOM test environment or React renderer is installed).

const fs = require('fs');
const path = require('path');
const ts = require('typescript');

const COMMON = path.join(__dirname, '../src/common');

const load = () => {
    const box = { onTop: true, model: null, reads: 0, stored: null, errors: [] };
    const slots = [];
    const refs = [];
    let refAt = 0;
    let at = 0;
    const React = {
        useEffect: (run, deps) => {
            const i = at++;
            const before = slots[i];
            const same = before !== undefined && deps.every((dep, k) => Object.is(dep, before.deps[k]));
            slots[i] = same ? before : { run, deps, stale: before };
        },
        useRef: (value) => { const i = refAt++; refs[i] ??= { current: value }; return refs[i]; },
        useSyncExternalStore: (_, snapshot) => snapshot(),
    };
    const stubs = {
        react: { __esModule: true, default: React },
        'rillio/core': { useCore: () => ({ transport: { getState: async () => { box.reads += 1; return box.model; } } }) },
        './languages': {},
        './profileStorage': { getItem: () => box.stored, setItem: (_, raw) => { box.stored = raw; } },
        './useRouteFocused': { useRouteOnTop: () => box.onTop },
        // Fresh stores per test.
        './seriesAudioPick': (() => {
            const seriesAudioPicks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
            return { seriesAudioPicks };
        })(),
    };
    const source = fs.readFileSync(path.join(COMMON, 'wantedStreamAudio.ts'), 'utf8');
    const { outputText } = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020, esModuleInterop: true } });
    const module = { exports: {} };
    new Function('require', 'module', 'exports', outputText)((id) => stubs[id] ?? require(path.join(COMMON, id)), module, module.exports);
    return {
        box,
        audio: module.exports,
        render: (hook) => {
            at = 0;
            refAt = 0;
            hook();
            for (const slot of slots) {
                if (slot.done) continue;
                slot.stale?.cleanup?.();
                slot.cleanup = slot.run();
                slot.done = true;
            }
        },
        unmount: () => slots.forEach((slot) => slot.cleanup?.()),
    };
};
const details = (lang) => ({ selected: { metaPath: { id: 'tt1' } }, metaItem: { content: { type: 'Ready', content: { id: 'tt1', seriesAudioLanguage: lang } } } });
const settled = () => new Promise((resolve) => { setTimeout(resolve, 5); });

describe('useSettledSeriesAudioPick', () => {
    const shown = (page, model) => {
        let value;
        page.render(() => {});
        value = page.audio.useSeriesAudioLanguage('tt1', model);
        return value;
    };
    test('the page back on top hands the pick over to the model; under the player it stands', async () => {
        const page = load();
        page.box.model = details('jpn');
        page.render(page.audio.useSettledSeriesAudioPick);
        await settled();
        page.audio.pickSeriesAudioLanguage('tt1', 'jpn', 'eng');
        page.box.onTop = false;
        page.render(page.audio.useSettledSeriesAudioPick);
        await settled();
        // The page's first state came from the same model: nothing read yet.
        expect(page.box.reads).toBe(0);
        expect(shown(page, 'jpn')).toBe('eng');
        page.box.onTop = true;
        page.render(page.audio.useSettledSeriesAudioPick);
        await settled();
        expect(page.box.reads).toBe(1);
        expect(shown(page, 'jpn')).toBe('jpn');
    });
    test('a pick made during that read shows although the model comes back different', async () => {
        const page = load();
        page.box.model = details('fra');
        for (const onTop of [true, false, true]) {
            page.box.onTop = onTop;
            page.render(page.audio.useSettledSeriesAudioPick);
        }
        page.audio.pickSeriesAudioLanguage('tt1', 'jpn', 'ita');
        await settled();
        expect(shown(page, 'fra')).toBe('ita');
        expect(shown(page, 'deu')).toBe('deu');
    });
    test('the page gone ends the pick', async () => {
        const page = load();
        page.box.model = details('jpn');
        page.render(page.audio.useSettledSeriesAudioPick);
        await settled();
        page.audio.pickSeriesAudioLanguage('tt1', 'jpn', 'eng');
        page.unmount();
        expect(shown(page, 'jpn')).toBe('jpn');
    });
});

describe('useRememberedTitleOriginal', () => {
    const visit = (page, over) => page.render(() => page.audio.useRememberedTitleOriginal({
        metaId: 'tt1', videoId: 'tt1:1:1', titleOriginal: 'jpn', streams: [{}, {}, {}],
        addonsLoading: 0, addonsFailed: 0, allAddons: true, ...over,
    }));
    test('the full set is remembered, with whether every addon answered', () => {
        const whole = load();
        visit(whole, {});
        expect(JSON.parse(whole.box.stored).titles.tt1).toMatchObject({ lang: 'jpn', n: 3, video: 'tt1:1:1', complete: true });
        const failed = load();
        visit(failed, { addonsFailed: 1 });
        expect(JSON.parse(failed.box.stored).titles.tt1).toMatchObject({ complete: false });
    });
    test('an addon failed: another video\'s leftovers do not replace the decision', () => {
        const page = load();
        visit(page, {});
        visit(page, { videoId: 'tt1:1:5', titleOriginal: null, streams: [{}], addonsFailed: 1 });
        expect(page.audio.readTitleOriginal('tt1')).toBe('jpn');
        visit(page, { videoId: 'tt1:1:5', titleOriginal: null, streams: [{}], addonsFailed: 0 });
        expect(page.audio.readTitleOriginal('tt1')).toBeNull();
    });
    test('nothing is remembered while an addon loads, under a filter, or without a title', () => {
        for (const over of [{ addonsLoading: 1 }, { allAddons: false }, { streams: [] }, { metaId: null }]) {
            const page = load();
            visit(page, over);
            expect(page.box.stored).toBeNull();
        }
    });
    test('a movie without a video id is its own video', () => {
        const page = load();
        visit(page, { videoId: null });
        expect(JSON.parse(page.box.stored).titles.tt1.video).toBe('tt1');
    });
    test('the streams page uses both hooks\' inputs as they are', () => {
        const source = fs.readFileSync(path.join(__dirname, '../src/routes/MetaDetails/StreamsList/CuratedStreams.tsx'), 'utf8');
        expect(source).toMatch(/useRememberedTitleOriginal\(\{ metaId, videoId, titleOriginal: titleOriginalOf\(audio\), streams, addonsLoading, addonsFailed, allAddons \}\)/);
    });
});
