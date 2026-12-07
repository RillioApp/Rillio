// AI subtitles' variants (routes/Player/aiVariants): one transcript per audio
// track, chosen apart from the track that is heard. Each rule of the module's
// header is pinned here.

const {
    audioTrackAid,
    reduceVariants,
    variantRows,
    addableTracks,
    aiChoice,
    variantForChoice,
    languageColumn,
    withSpokenLanguage,
    EMPTY_VARIANTS,
    TRANSLATION_TARGETS,
} = require('../src/routes/Player/aiVariants');

const CODES = { en: 'eng', eng: 'eng', it: 'ita', ita: 'ita', ja: 'jpn', jpn: 'jpn' };
const langEquals = (a, b) => (CODES[a] ?? a) === (CODES[b] ?? b);

// The dual-audio report (2026-12-07): English, Italiano, Japanese, the
// Italian one the file's default. Shaped as ShellVideo reports audio tracks.
const AUDIO = [
    { id: 'EMBEDDED_1', lang: 'eng', label: 'English', embedded: true },
    { id: 'EMBEDDED_2', lang: 'ita', label: 'Italiano', embedded: true, default: true },
    { id: 'EMBEDDED_3', lang: 'jpn', label: 'jpn', embedded: true },
];

describe('audioTrackAid: the identity the player selects with', () => {
    it('is mpv\'s aid behind ShellVideo\'s EMBEDDED_ prefix', () => {
        expect(audioTrackAid('EMBEDDED_1')).toBe(1);
        expect(audioTrackAid('EMBEDDED_12')).toBe(12);
    });

    it('is null before mpv picks a track, or for anything else', () => {
        expect(audioTrackAid('EMBEDDED_auto')).toBeNull();
        expect(audioTrackAid('EMBEDDED_0')).toBeNull();
        expect(audioTrackAid(null)).toBeNull();
        expect(audioTrackAid('2')).toBeNull();
    });
});

describe('the Languages column', () => {
    it('pins AI first, above Off and the file\'s languages', () => {
        expect(languageColumn(['eng', 'ita'], true)).toEqual([
            { kind: 'ai' },
            { kind: 'off' },
            { kind: 'lang', lang: 'eng' },
            { kind: 'lang', lang: 'ita' },
        ]);
    });

    it('has no AI row where the shell cannot run it', () => {
        expect(languageColumn(['eng'], false)).toEqual([{ kind: 'off' }, { kind: 'lang', lang: 'eng' }]);
    });
});

describe('reduceVariants', () => {
    it('rule 1: picking AI adds and selects the PLAYING track', () => {
        const state = reduceVariants(EMPTY_VARIANTS, { type: 'pick-ai', playing: 1 });
        expect(state).toEqual({ variants: [1], selected: 1 });
        expect(reduceVariants(state, { type: 'pick-ai', playing: 3 })).toBe(state);
    });

    it('rule 1: without a known playing track, picking AI changes nothing', () => {
        expect(reduceVariants(EMPTY_VARIANTS, { type: 'pick-ai', playing: null })).toBe(EMPTY_VARIANTS);
    });

    it('rule 3: a track from the picker is added and selected; variants keep their order', () => {
        let state = reduceVariants(EMPTY_VARIANTS, { type: 'pick-ai', playing: 1 });
        state = reduceVariants(state, { type: 'add', aid: 3 });
        expect(state).toEqual({ variants: [1, 3], selected: 3 });
        state = reduceVariants(state, { type: 'select', aid: 1 });
        expect(state).toEqual({ variants: [1, 3], selected: 1 });
        expect(reduceVariants(state, { type: 'select', aid: 2 })).toBe(state);
    });

    it('rule 4: switching the playing audio keeps the selected variant, and the picker offers the new track', () => {
        const state = reduceVariants(EMPTY_VARIANTS, { type: 'pick-ai', playing: 1 });
        expect(reduceVariants(state, { type: 'playing-changed', aid: 3 })).toBe(state);
        expect(addableTracks(AUDIO, state.variants).map((row) => row.aid)).toEqual([2, 3]);
    });

    it('another stream starts with no variant', () => {
        const state = reduceVariants(EMPTY_VARIANTS, { type: 'pick-ai', playing: 1 });
        expect(reduceVariants(state, { type: 'reset' })).toEqual({ variants: [], selected: null });
    });
});

describe('variant rows and the picker', () => {
    it('are labelled by their audio track\'s language, or its position without one', () => {
        expect(variantRows(AUDIO, [1, 3])).toEqual([
            { aid: 1, language: 'eng', number: 1 },
            { aid: 3, language: 'jpn', number: 3 },
        ]);
        const unnamed = [{ id: 'EMBEDDED_1', lang: 'Track1' }, { id: 'EMBEDDED_2', lang: 'Track2' }];
        expect(variantRows(unnamed, [2])).toEqual([{ aid: 2, language: null, number: 2 }]);
    });

    it('the picker lists only the tracks not added yet', () => {
        expect(addableTracks(AUDIO, [1, 2, 3])).toEqual([]);
        expect(addableTracks(AUDIO, [2]).map((row) => row.aid)).toEqual([1, 3]);
    });

    it('offers no translation until a translator exists (no dead option)', () => {
        expect(TRANSLATION_TARGETS).toEqual([]);
    });
});

describe('rule 5: the series remembers AI and the variant\'s audio language', () => {
    it('records the variant\'s language', () => {
        expect(aiChoice(AUDIO, 1)).toEqual({ kind: 'ai', audioLanguage: 'eng' });
        expect(aiChoice([{ id: 'EMBEDDED_1', lang: 'Track1' }], 1)).toEqual({ kind: 'ai', audioLanguage: null });
    });

    it('the next episode generates from its track in that language, whatever is playing', () => {
        expect(variantForChoice({ audioTracks: AUDIO, audioLanguage: 'en', playing: 2, langEquals })).toBe(1);
        expect(variantForChoice({ audioTracks: AUDIO, audioLanguage: 'jpn', playing: 2, langEquals })).toBe(3);
    });

    it('falls back to the playing track when it has no track in that language, or none was recorded', () => {
        expect(variantForChoice({ audioTracks: AUDIO, audioLanguage: 'fra', playing: 2, langEquals })).toBe(2);
        expect(variantForChoice({ audioTracks: AUDIO, audioLanguage: null, playing: 2, langEquals })).toBe(2);
        expect(variantForChoice({ audioTracks: [], audioLanguage: 'eng', playing: null, langEquals })).toBeNull();
    });
});

describe('the spoken language a variant is labelled with', () => {
    it('follows the shell\'s word on it, batch by batch', () => {
        let labels = withSpokenLanguage(new Map(), 1, 'en');
        labels = withSpokenLanguage(labels, 2, 'it');
        expect([...labels]).toEqual([[1, 'en'], [2, 'it']]);
    });

    it('drops a label the shell no longer gives (a tag its regions overruled), until the vote locks', () => {
        // Review 0.1.55 round 2 P3-3: track 1 was tagged eng, then its
        // regions overruled the tag; the batches after carry no language
        // until the vote locks Japanese. The variant must not stay "en".
        const before = withSpokenLanguage(new Map([[2, 'it']]), 1, 'en');
        const voting = withSpokenLanguage(before, 1, null);
        expect(voting.has(1)).toBe(false);
        expect(voting.get(2)).toBe('it');
        expect(before.get(1)).toBe('en');
        expect(withSpokenLanguage(voting, 1, 'ja').get(1)).toBe('ja');
    });
});

// Review round 4: a layout error that repeated froze the AI track at its
// last good layout for the rest of the film behind one 6 s toast, and a
// dropped sentence was only in the console. Each variant carries how its
// last layout went, for the menu to show next to it.
describe('a variant\'s layout state', () => {
    const { withLayoutResult, withLayoutState, LAYOUT_OK } = require('../src/routes/Player/aiVariants');

    it('is fine until a layout says otherwise', () => {
        expect(withLayoutState(variantRows([], [1]), new Map())).toEqual([{ aid: 1, language: null, number: 1, layout: LAYOUT_OK }]);
        expect(LAYOUT_OK).toEqual({ error: null, dropped: 0 });
    });

    it('holds a failure with its message for as long as it lasts, and clears it when a layout succeeds', () => {
        let state = new Map();
        state = withLayoutResult(state, 1, { error: 'textMeasure: the canvas did not take the font', dropped: 0 });
        expect(withLayoutState(variantRows([], [1, 2]), state).map((row) => row.layout.error)).toEqual(['textMeasure: the canvas did not take the font', null]);
        const again = withLayoutResult(state, 1, { error: 'textMeasure: the canvas did not take the font', dropped: null });
        expect(again).toBe(state);
        state = withLayoutResult(again, 1, { error: null, dropped: 0 });
        expect(state.get(1)).toEqual(LAYOUT_OK);
    });

    it('counts the sentences a layout left out, and keeps the count through a failed layout', () => {
        let state = withLayoutResult(new Map(), 1, { error: null, dropped: 2 });
        expect(state.get(1)).toEqual({ error: null, dropped: 2 });
        // A failed layout cannot count: the last count stands.
        state = withLayoutResult(state, 1, { error: 'broken', dropped: null });
        expect(state.get(1)).toEqual({ error: 'broken', dropped: 2 });
    });
});
