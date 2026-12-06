// The per-series subtitle choice (routes/Player/subtitleChoice): what a
// track's traits are, how a stored record is read (missing, partial, old or
// damaged shapes), how the next episode's closest track is found, and the
// default-selection order (same-source track, series choice, global
// language).

const { describeTrack, readChoice, matchChoice, decideDefault, mayAutoGenerate, audioLanguageRecord, readAudioLanguage } = require('../src/routes/Player/subtitleChoice');

// The app injects smartTracks.langMatches; this stand-in knows the spellings
// the cases use.
const CODES = { en: 'eng', eng: 'eng', es: 'spa', spa: 'spa', fr: 'fra', fra: 'fra', fre: 'fra' };
const langEquals = (a, b) => (CODES[a.toLowerCase()] ?? a.toLowerCase()) === (CODES[b.toLowerCase()] ?? b.toLowerCase());
// The app injects smartTracks.pickSubtitlesTrack; first non-forced match is
// enough for these cases.
const pickByLanguage = (tracks, lang) => tracks.find((track) => typeof track.lang === 'string' && langEquals(track.lang, lang) && !track.forced) ?? null;

const embedded = (id, lang, extra = {}) => ({ id, lang, label: '', embedded: true, ...extra });
const addon = (id, lang, extra = {}) => ({ id, lang, label: lang, url: `https://subs.example/${id}.srt`, origin: 'OpenSubtitles', ...extra });
const both = (embeddedTracks, extraTracks = []) => embeddedTracks.map((track) => ({ track, embedded: true }))
    .concat(extraTracks.map((track) => ({ track, embedded: false })));
const chosen = (track, isEmbedded = true) => readChoice(JSON.parse(JSON.stringify(describeTrack(track, isEmbedded)))).choice;

describe('describeTrack', () => {
    it('reads forced and SDH from flags and from title words', () => {
        expect(describeTrack(embedded('1', 'eng', { forced: true }), true)).toMatchObject({ forced: true, hearingImpaired: false });
        expect(describeTrack(embedded('2', 'eng', { title: 'English [Forced]' }), true)).toMatchObject({ forced: true });
        expect(describeTrack(embedded('3', 'eng', { title: 'English SDH' }), true)).toMatchObject({ hearingImpaired: true, titleWords: ['english'] });
        expect(describeTrack(embedded('4', 'eng', { title: 'English (HI)' }), true)).toMatchObject({ hearingImpaired: true });
        expect(describeTrack(embedded('5', 'eng', { hearingImpaired: true }), true)).toMatchObject({ hearingImpaired: true });
    });

    it('does not read lowercase "hi" (Hindi) as hearing impaired', () => {
        expect(describeTrack(embedded('1', 'hi', { title: 'hi' }), true).hearingImpaired).toBe(false);
    });

    it('treats the bridge stand-in "Track 3" as no language, and never reads a url as a title', () => {
        expect(describeTrack(embedded('1', 'Track 3'), true).language).toBeNull();
        expect(describeTrack(addon('9', 'eng', { label: 'https://subs.example/9.srt' }), false).titleWords).toEqual([]);
    });
});

describe('readChoice: stored values', () => {
    it('missing is no choice, without a problem', () => {
        expect(readChoice(undefined)).toEqual({ choice: null, problem: null });
        expect(readChoice(null)).toEqual({ choice: null, problem: null });
    });

    it('off is a choice', () => {
        expect(readChoice({ kind: 'off' }).choice).toEqual({ kind: 'off' });
    });

    it('a partial track record fills its flags with false', () => {
        expect(readChoice({ kind: 'track', language: 'eng' }).choice).toEqual({
            kind: 'track', language: 'eng', embedded: false, forced: false, hearingImpaired: false, titleWords: [],
        });
    });

    it('damaged or unknown shapes are dropped with a reason', () => {
        for (const raw of ['eng', 42, { kind: 'shouting' }, { kind: 'track' }, { kind: 'track', titleWords: 'english' }]) {
            const { choice, problem } = readChoice(raw);
            expect(choice).toBeNull();
            expect(typeof problem).toBe('string');
        }
    });
});

describe('matchChoice', () => {
    it('remembers off', () => {
        expect(matchChoice({ kind: 'off' }, both([embedded('1', 'eng')]), langEquals)).toEqual({ kind: 'off' });
    });

    it('full dialogue chosen: the full track wins over a forced one listed first', () => {
        const choice = chosen(embedded('7', 'eng'));
        const result = matchChoice(choice, both([embedded('1', 'eng', { forced: true }), embedded('2', 'eng')]), langEquals);
        expect(result).toMatchObject({ kind: 'track', exact: true });
        expect(result.track.id).toBe('2');
    });

    it('forced chosen: the forced track wins over the full one', () => {
        const choice = chosen(embedded('7', 'eng', { forced: true }));
        const result = matchChoice(choice, both([embedded('1', 'eng'), embedded('2', 'eng', { forced: true })]), langEquals);
        expect(result.track.id).toBe('2');
        expect(result.exact).toBe(true);
    });

    it('SDH chosen: the SDH track wins; plain chosen: the plain one wins', () => {
        const tracks = both([embedded('1', 'eng', { title: 'English' }), embedded('2', 'eng', { title: 'English SDH' })]);
        expect(matchChoice(chosen(embedded('9', 'eng', { title: 'English SDH' })), tracks, langEquals).track.id).toBe('2');
        expect(matchChoice(chosen(embedded('9', 'eng', { title: 'English' })), tracks, langEquals).track.id).toBe('1');
    });

    it('the language only as addon subtitles: the addon track, not an exact match', () => {
        const choice = chosen(embedded('3', 'en'));
        const result = matchChoice(choice, both([embedded('1', 'spa')], [addon('a1', 'eng')]), langEquals);
        expect(result).toMatchObject({ kind: 'track', embedded: false, exact: false });
        expect(result.track.id).toBe('a1');
    });

    it('an addon choice prefers the addon track over an embedded one of the same language', () => {
        const choice = chosen(addon('a0', 'eng'), false);
        const result = matchChoice(choice, both([embedded('1', 'eng')], [addon('a1', 'eng')]), langEquals);
        expect(result.track.id).toBe('a1');
        expect(result.exact).toBe(true);
    });

    it('the language missing in the new episode: none, so the global default applies', () => {
        const choice = chosen(embedded('3', 'fre'));
        expect(matchChoice(choice, both([embedded('1', 'eng')], [addon('a1', 'spa')]), langEquals)).toEqual({ kind: 'none' });
    });

    it('title-only tracks without language codes match by their title words', () => {
        const choice = chosen(embedded('3', 'Track 3', { title: 'English' }));
        expect(choice.language).toBeNull();
        const result = matchChoice(choice, both([
            embedded('1', 'Track 1', { title: 'Español' }),
            embedded('2', 'Track 2', { title: 'English' }),
        ]), langEquals);
        expect(result.track.id).toBe('2');
    });

    it('a coded choice still finds a title-only track that names the language', () => {
        const choice = chosen(embedded('3', 'eng', { title: 'English' }));
        const result = matchChoice(choice, both([embedded('1', 'Track 1', { title: 'English' })]), langEquals);
        expect(result.track.id).toBe('1');
    });

    it('ties keep the container order', () => {
        const choice = chosen(embedded('9', 'eng'));
        expect(matchChoice(choice, both([embedded('1', 'eng'), embedded('2', 'eng')]), langEquals).track.id).toBe('1');
    });
});

describe('decideDefault', () => {
    const base = { savedTrack: null, choice: null, globalLang: 'eng', embeddedTracks: [], extraTracks: [], langEquals, pickByLanguage };

    it('the same-source saved track wins and is final', () => {
        const decision = decideDefault({ ...base, savedTrack: { id: '2', embedded: true }, choice: { kind: 'off' }, embeddedTracks: [embedded('1', 'eng'), embedded('2', 'spa')] });
        expect(decision).toEqual({ action: 'select', embedded: true, id: '2', final: true });
    });

    it('a remembered off beats the global language', () => {
        expect(decideDefault({ ...base, choice: { kind: 'off' }, embeddedTracks: [embedded('1', 'eng')] })).toEqual({ action: 'off', final: true });
    });

    it('a series choice beats a global "no subtitles"', () => {
        const decision = decideDefault({ ...base, globalLang: null, choice: chosen(embedded('9', 'spa')), embeddedTracks: [embedded('1', 'spa')] });
        expect(decision).toEqual({ action: 'select', embedded: true, id: '1', final: true });
    });

    it('an inexact match is applied but stays open for a better track', () => {
        const decision = decideDefault({ ...base, choice: chosen(addon('a0', 'eng'), false), embeddedTracks: [embedded('1', 'eng')] });
        expect(decision).toEqual({ action: 'select', embedded: true, id: '1', final: false });
    });

    it('no choice: the global language as before (embedded final, addon not)', () => {
        expect(decideDefault({ ...base, embeddedTracks: [embedded('1', 'eng')] })).toEqual({ action: 'select', embedded: true, id: '1', final: true });
        expect(decideDefault({ ...base, extraTracks: [addon('a1', 'eng')] })).toEqual({ action: 'select', embedded: false, id: 'a1', final: false });
        expect(decideDefault({ ...base, globalLang: null })).toEqual({ action: 'off', final: true });
    });

    it('a choice that does not fit falls to the global default without closing', () => {
        const decision = decideDefault({ ...base, choice: chosen(embedded('9', 'fra')), embeddedTracks: [embedded('1', 'eng')] });
        expect(decision).toEqual({ action: 'select', embedded: true, id: '1', final: false });
    });

    it('nothing yet: wait', () => {
        expect(decideDefault(base)).toEqual({ action: 'wait', final: false });
    });
});

describe('audio language record', () => {
    it('records the picked track language, or und for a track without one', () => {
        expect(audioLanguageRecord({ id: '1', lang: 'jpn' })).toBe('jpn');
        expect(audioLanguageRecord({ id: '2' })).toBe('und');
        expect(audioLanguageRecord({ id: '3', lang: 'Track 3' })).toBe('und');
    });

    it('und asks for no series language (the global one applies), a real one is kept', () => {
        expect(readAudioLanguage('und')).toEqual({ language: null, problem: null });
        expect(readAudioLanguage('jpn')).toEqual({ language: 'jpn', problem: null });
        expect(readAudioLanguage(undefined)).toEqual({ language: null, problem: null });
        expect(readAudioLanguage(42).language).toBe(null);
        expect(readAudioLanguage(42).problem).toMatch(/not a language/);
    });
});

describe('mayAutoGenerate (AI subtitles starting on their own)', () => {
    const track = { kind: 'track', language: 'eng', embedded: true, forced: false, hearingImpaired: false, titleWords: [] };

    it('a series set to Off never auto-generates, even with a global language', () => {
        expect(mayAutoGenerate({ hasTracks: false, globalLang: 'eng', choice: { kind: 'off' } })).toBe(false);
    });

    it('no tracks, a global language and no Off: generates', () => {
        expect(mayAutoGenerate({ hasTracks: false, globalLang: 'eng', choice: null })).toBe(true);
        expect(mayAutoGenerate({ hasTracks: false, globalLang: 'eng', choice: track })).toBe(true);
    });

    it('any offered track, or no global language: does not generate', () => {
        expect(mayAutoGenerate({ hasTracks: true, globalLang: 'eng', choice: null })).toBe(false);
        expect(mayAutoGenerate({ hasTracks: false, globalLang: null, choice: null })).toBe(false);
    });
});

describe('the AI choice (AI subtitles from one audio track, remembered per series)', () => {
    it('reads back, with or without an audio language', () => {
        expect(readChoice({ kind: 'ai', audioLanguage: 'eng' })).toEqual({ choice: { kind: 'ai', audioLanguage: 'eng' }, problem: null });
        expect(readChoice({ kind: 'ai' })).toEqual({ choice: { kind: 'ai', audioLanguage: null }, problem: null });
    });

    it('outranks the tracks the next episode offers, like Off does', () => {
        const decision = decideDefault({
            savedTrack: null,
            choice: { kind: 'ai', audioLanguage: 'eng' },
            globalLang: 'eng',
            embeddedTracks: [embedded('EMBEDDED_1', 'eng')],
            extraTracks: [],
            langEquals,
            pickByLanguage,
        });
        expect(decision).toEqual({ action: 'ai', audioLanguage: 'eng', final: true });
    });

    it('the same source keeps its own saved track first', () => {
        const decision = decideDefault({
            savedTrack: { id: 'EMBEDDED_1', embedded: true },
            choice: { kind: 'ai', audioLanguage: 'eng' },
            globalLang: null,
            embeddedTracks: [embedded('EMBEDDED_1', 'eng')],
            extraTracks: [],
            langEquals,
            pickByLanguage,
        });
        expect(decision).toMatchObject({ action: 'select', id: 'EMBEDDED_1' });
    });

    it('starts through the default, not the no-tracks auto-start as well', () => {
        expect(mayAutoGenerate({ hasTracks: false, globalLang: 'eng', choice: { kind: 'ai', audioLanguage: null } })).toBe(false);
    });
});