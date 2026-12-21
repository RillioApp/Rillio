// The wanted audio, each stream's audio evidence and how well they match
// (common/streamAudio.js): the language term of the stream ranking and the
// player's audio track pick.

const {
    ORIGINAL,
    audioCode,
    wantedAudio,
    audioContext,
    confirmedAudio,
    streamAudio,
    audioLevel,
    shownAudio,
    readTorrentAudio,
    playerAudioLanguages,
} = require('../src/common/streamAudio');

const IH = 'ab'.repeat(20);
const torrentio = (release, { provider = 'ThePirateBay', flags = '', infoHash = IH, fileIdx = 0 } = {}) => ({
    name: 'Torrentio\n1080p',
    description: `${release}\n👤 42 💾 2.1 GB ⚙️ ${provider}${flags ? `\n${flags}` : ''}`,
    infoHash,
    fileIdx,
});
const want = (lang) => (lang === ORIGINAL ? { lang: null, original: true } : { lang, original: false });
const level = (stream, ctx, remembered) => audioLevel(streamAudio(stream, remembered, ctx), ctx);
// The colour store's record for a played file with these audio tracks.
const played = (...langs) => ({ kind: 'sdr', source: 'measured', at: 1, facts: { audio: langs.map((lang) => ({ lang })) } });

describe('language tags in any spelling', () => {
    test.each([
        ['eng', 'eng'], ['en', 'eng'], ['English', 'eng'], ['ger', 'deu'], ['de', 'deu'], ['fre', 'fra'],
        ['ja', 'jpn'], ['pt-BR', 'por'], ['chi', 'zho'], [' jpn ', 'jpn'],
    ])('%s -> %s', (tag, code) => expect(audioCode(tag)).toBe(code));
    test.each([['und'], ['mul'], ['zxx'], [''], ['Track 1'], [null], [undefined], [3]])('%p is no language', (tag) => {
        expect(audioCode(tag)).toBeNull();
    });
});

describe('the wanted audio: the series\' choice, then the setting', () => {
    test('the series\' remembered language wins over the setting', () => {
        expect(wantedAudio({ seriesAudioLanguage: 'ja', audioLanguage: 'eng' })).toEqual({ lang: 'jpn', original: false });
        expect(wantedAudio({ seriesAudioLanguage: 'jpn', audioLanguage: ORIGINAL })).toEqual({ lang: 'jpn', original: false });
    });
    test('"und" (a pick of a track without a language) and none leave it to the setting', () => {
        expect(wantedAudio({ seriesAudioLanguage: 'und', audioLanguage: 'ita' })).toEqual({ lang: 'ita', original: false });
        expect(wantedAudio({ seriesAudioLanguage: null, audioLanguage: 'eng' })).toEqual({ lang: 'eng', original: false });
    });
    test('Original, and no setting at all', () => {
        expect(wantedAudio({ seriesAudioLanguage: null, audioLanguage: ORIGINAL })).toEqual({ lang: null, original: true });
        expect(wantedAudio({ seriesAudioLanguage: null, audioLanguage: null })).toEqual({ lang: null, original: false });
    });
});

describe('the title is anime', () => {
    test('by an anime catalog\'s id', () => {
        expect(audioContext({ want: want('eng'), metaId: 'kitsu:46474' }).anime).toBe(true);
        expect(audioContext({ want: want('eng'), metaId: 'mal:52991' }).anime).toBe(true);
        expect(audioContext({ want: want('eng'), metaId: 'tt0388629' }).anime).toBe(false);
    });
    test('by most of its releases (a Cinemeta id the anime trackers carry)', () => {
        const streams = [
            torrentio('[SubsPlease] One Piece - 1100 (1080p) [A1B2C3D4].mkv'),
            torrentio('One Piece 1100 1080p', { provider: 'NyaaSi' }),
            torrentio('One.Piece.E1100.1080p.WEB.H264-GRP'),
        ];
        expect(audioContext({ want: want('eng'), metaId: 'tt0388629', streams }).anime).toBe(true);
        expect(audioContext({ want: want('eng'), metaId: 'tt0388629', streams: streams.slice(2) }).anime).toBe(false);
    });
});

// The cases Michael's brief names, one context each.
describe('how well a release matches the wanted audio', () => {
    const anime = (lang) => audioContext({ want: want(lang), metaId: 'kitsu:46474', titleName: 'Frieren' });
    const western = (lang) => audioContext({ want: want(lang), metaId: 'tt0111161', titleName: 'Movie' });
    const dual = torrentio('[Judas] Frieren - S01E05 (1080p) [Dual Audio][x265 10bit].mkv', { provider: 'NyaaSi' });
    const jpnFlagged = torrentio('Frieren.S01E05.1080p.WEB-DL.AAC2.0.H.264', { flags: '🇯🇵' });
    const fansub = torrentio('[SubsPlease] Frieren - 05 (1080p) [A1B2C3D4].mkv', { provider: 'NyaaSi' });
    const engDub = torrentio('Frieren S01E05 1080p WEB-DL English Dub AAC x264');

    test('anime, English wanted: Dual Audio and the dub match, Japanese-only does not, a plain fansub is a maybe', () => {
        expect(level(dual, anime('eng'))).toBe(2);
        expect(level(engDub, anime('eng'))).toBe(2);
        expect(level(jpnFlagged, anime('eng'))).toBe(0);
        expect(level(fansub, anime('eng'))).toBe(1);
    });
    test('anime, Japanese wanted: Dual Audio, the flag and the fansub match, the English dub does not', () => {
        expect(level(dual, anime('jpn'))).toBe(2);
        expect(level(jpnFlagged, anime('jpn'))).toBe(2);
        expect(level(fansub, anime('jpn'))).toBe(2);
        expect(level(engDub, anime('jpn'))).toBe(0);
    });
    test('an Italian-flagged release: a match for Italian, not for English; an unmarked one the other way round', () => {
        const italian = torrentio('Movie.2023.1080p.WEB-DL.DDP5.1.H.264-GRP', { flags: '🇮🇹' });
        const unmarked = torrentio('Movie.2023.1080p.WEB-DL.DDP5.1.H.264-GRP');
        expect(level(italian, western('ita'))).toBe(2);
        expect(level(italian, western('eng'))).toBe(0);
        expect(level(unmarked, western('eng'))).toBe(2);
        expect(level(unmarked, western('ita'))).toBe(1);
    });
    test('VOSTFR with French wanted: French subtitles, not French audio', () => {
        const vostfr = torrentio('Show.S01E01.VOSTFR.1080p.WEB.x264-GRP');
        expect(level(vostfr, western('fra'))).toBe(0);
        expect(level(vostfr, western('eng'))).toBe(2);
    });
    test('MULTi: a sure match only for the languages it lists', () => {
        const listed = torrentio('Movie.2023.MULTi.FRENCH.ENGLISH.1080p.BluRay.x264-GRP');
        const bare = torrentio('Movie.2023.MULTi.1080p.WEB.H264-GRP');
        expect(level(listed, western('fra'))).toBe(2);
        expect(level(listed, western('eng'))).toBe(2);
        expect(level(listed, western('ita'))).toBe(1);
        expect(level(bare, western('fra'))).toBe(1);
        expect(level(bare, western('eng'))).toBe(1);
    });
    test('no preference: everything is a maybe', () => {
        const none = audioContext({ want: { lang: null, original: false } });
        expect(level(dual, none)).toBe(1);
        expect(level(jpnFlagged, none)).toBe(1);
    });
});

describe('Original', () => {
    test('anime: the Japanese audio; Dual Audio has it, an English dub ranks below', () => {
        const ctx = audioContext({ want: want(ORIGINAL), metaId: 'kitsu:46474', titleName: 'Frieren' });
        expect(level(torrentio('[SubsPlease] Frieren - 05 (1080p) [A1B2C3D4].mkv'), ctx)).toBe(2);
        expect(level(torrentio('[Judas] Frieren - S01E05 (1080p) [Dual Audio].mkv'), ctx)).toBe(2);
        expect(level(torrentio('Frieren S01E05 1080p WEB-DL English Dub'), ctx)).toBe(0);
    });
    test('original language unknown: unmarked and original-version releases match, dubs rank below, a named language is a maybe', () => {
        const ctx = audioContext({ want: want(ORIGINAL), metaId: 'tt0111161', titleName: 'Movie' });
        expect(level(torrentio('Movie.2023.1080p.WEB-DL.H.264-GRP'), ctx)).toBe(2);
        expect(level(torrentio('Movie.2023.VOSTFR.1080p.WEB'), ctx)).toBe(2);
        expect(level(torrentio('Movie.2023.MULTi.TRUEFRENCH.1080p'), ctx)).toBe(2);
        expect(level(torrentio('Movie.2023.1080p.WEB-DL', { flags: '🇮🇹' }), ctx)).toBe(1);
        expect(level(torrentio('Movie.2023.VFF.1080p.WEB'), ctx)).toBe(0);
        expect(level(torrentio('Movie.2023.iTA.DUB.1080p'), ctx)).toBe(0);
    });
});

describe('what a played file said beats the name', () => {
    const eng = audioContext({ want: want('eng'), metaId: 'tt0111161', titleName: 'Movie' });
    test('a "Dual Audio" release whose file had Japanese only is not English', () => {
        const dual = torrentio('Movie.2023.1080p.Dual-Audio.x264');
        expect(level(dual, eng)).toBe(2);
        expect(level(dual, eng, played('jpn'))).toBe(0);
    });
    test('an Italian-named release whose file had English too is English, confirmed', () => {
        const italian = torrentio('Movie.2023.iTALiAN.1080p.BluRay.x264');
        expect(level(italian, eng)).toBe(0);
        expect(level(italian, eng, played('ita', 'en'))).toBe(3);
    });
    test('a file with an untagged track leaves the name to decide', () => {
        const unmarked = torrentio('Movie.2023.1080p.WEB-DL.H.264-GRP');
        expect(level(unmarked, eng, played('ita', null))).toBe(2);
        expect(level(unmarked, eng, played('ita'))).toBe(0);
    });
    test('a record without facts (an old one, or measured before the track list) is no evidence', () => {
        const dual = torrentio('Movie.2023.1080p.Dual-Audio.x264');
        expect(level(dual, eng, { kind: 'sdr', source: 'measured', at: 1 })).toBe(2);
    });
});

describe('a season pack: one read file tells the others', () => {
    const PACK = 'cd'.repeat(20);
    const ep2 = torrentio('Show.S01.1080p.WEB-DL.H.264-GRP', { infoHash: PACK.toUpperCase(), fileIdx: 5 });
    const ctx = (torrentAudio) => audioContext({ want: want('eng'), metaId: 'tt1', titleName: 'Show', torrentAudio });
    test('episode 1 played with English and Japanese: episode 2 of the pack is confirmed English', () => {
        const audio = streamAudio(ep2, undefined, ctx({ [PACK]: [['eng', 'jpn']] }));
        expect(audio.confirmed).toEqual({ langs: new Set(['eng', 'jpn']), unlabeled: 0, source: 'torrent' });
        expect(audioLevel(audio, ctx({ [PACK]: [['eng', 'jpn']] }))).toBe(3);
    });
    test('files that disagree confirm only what they share', () => {
        expect(confirmedAudio(ep2, undefined, { [PACK]: [['eng', 'jpn'], ['jpn']] }))
            .toEqual({ langs: new Set(['jpn']), unlabeled: 0, source: 'torrent' });
    });
    test('the stream\'s own file comes first', () => {
        expect(confirmedAudio(ep2, played('ita'), { [PACK]: [['eng']] }).source).toBe('file');
    });
    test('a direct link has no files to confirm', () => {
        expect(confirmedAudio({ url: 'https://debrid.example/a.mkv' }, undefined, { [PACK]: [['eng']] })).toBeNull();
    });
});

describe('what the list shows', () => {
    const eng = audioContext({ want: want('eng'), titleName: 'Movie' });
    test('confirmed languages with their source, else the named ones, else nothing', () => {
        const stream = torrentio('Movie.2023.iTALiAN.1080p');
        expect(shownAudio(streamAudio(stream, played('ita', 'eng'), eng))).toEqual({ langs: ['ita', 'eng'], source: 'file' });
        expect(shownAudio(streamAudio(stream, undefined, eng))).toEqual({ langs: ['ita'], source: 'name' });
        expect(shownAudio(streamAudio(torrentio('Movie.2023.1080p'), undefined, eng))).toBeNull();
    });
});

describe('the server\'s torrent audio answer is checked', () => {
    test('a well-formed answer, keys lowercased', () => {
        expect(readTorrentAudio({ [IH.toUpperCase()]: [['jpn', null]] })).toEqual({ [IH]: [['jpn', null]] });
    });
    test.each([[null], [[]], ['x'], [{ [IH]: 'eng' }], [{ [IH]: [['eng', 3]] }], [{ [IH]: [{ lang: 'eng' }] }]])('%p throws', (body) => {
        expect(() => readTorrentAudio(body)).toThrow(/colour\/audio/);
    });
});

describe('the player tries the same languages, in the same order', () => {
    test('the series\' language, then the setting\'s', () => {
        expect(playerAudioLanguages({ seriesAudioLanguage: 'jpn', audioLanguage: 'eng', metaId: 'tt1', stream: {} })).toEqual(['jpn', 'eng']);
        expect(playerAudioLanguages({ seriesAudioLanguage: 'und', audioLanguage: 'eng', metaId: 'tt1', stream: {} })).toEqual(['eng']);
    });
    test('Original: Japanese for anime (by the title or the release), nothing when unknown', () => {
        expect(playerAudioLanguages({ seriesAudioLanguage: null, audioLanguage: ORIGINAL, metaId: 'kitsu:1', stream: {} })).toEqual(['jpn']);
        const fansub = torrentio('[SubsPlease] Frieren - 05 (1080p) [A1B2C3D4].mkv');
        expect(playerAudioLanguages({ seriesAudioLanguage: null, audioLanguage: ORIGINAL, metaId: 'tt1', stream: fansub })).toEqual(['jpn']);
        expect(playerAudioLanguages({ seriesAudioLanguage: null, audioLanguage: ORIGINAL, metaId: 'tt1', stream: torrentio('Movie.2023.1080p') })).toEqual([]);
    });
});
