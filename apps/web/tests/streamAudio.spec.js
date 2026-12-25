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

// The review of 2026-12-22 (findings 1, 3, 4, 5, 9) at the level the
// ranking and the player see.
describe('review: what the ranking makes of the release shapes found', () => {
    const eng = audioContext({ want: want('eng'), metaId: 'tt15398776', titleName: 'Oppenheimer' });
    test('a flagged Russian "Dub" is no English match (finding 1)', () => {
        const rutor = { name: 'Torrentio\n1080p', description: 'Оппенгеймер / Oppenheimer (2023) BDRip 1080p | Dub | Лицензия\n👤 40 💾 9 GB ⚙️ Rutor 🇷🇺', infoHash: IH, fileIdx: 0 };
        expect(level(rutor, eng)).toBe(0);
    });
    test('ESub leaves an unmarked western release English (finding 3)', () => {
        expect(level(torrentio('Oppenheimer.2023.1080p.BluRay.x264.ESub'), eng)).toBe(2);
    });
    test('the episode\'s name is cut (finding 5)', () => {
        const ctx = audioContext({ want: want('eng'), metaId: 'tt0460681', titleName: 'Supernatural', episodeName: 'The French Mistake' });
        expect(level(torrentio('Supernatural.S06E15.The.French.Mistake.1080p.WEB'), ctx)).toBe(2);
    });
    test('a one-word episode name is not cut (it would cut a real tag)', () => {
        const ctx = audioContext({ want: want('fra'), metaId: 'tt1', titleName: 'Show', episodeName: 'French' });
        expect(level(torrentio('Show.S01E02.FRENCH.1080p.WEB'), ctx)).toBe(2);
    });
});

describe('review: Original with the original language unknown (finding 4)', () => {
    const ctx = audioContext({ want: want(ORIGINAL), metaId: 'tt0111161', titleName: 'Movie' });
    test('MULTi and Dual Audio rank below an unmarked release, above a plain dub', () => {
        expect(level(torrentio('Movie.2023.1080p.WEB'), ctx)).toBe(2);
        expect(level(torrentio('Movie.2023.MULTi.TRUEFRENCH.1080p'), ctx)).toBe(1);
        expect(level(torrentio('Movie.2023.1080p.BluRay.Dual.Audio.x265-GRP'), ctx)).toBe(1);
        expect(level(torrentio('Movie.2023.MULTi.1080p'), ctx)).toBe(1);
        expect(level(torrentio('Movie.2023.TRUEFRENCH.1080p'), ctx)).toBe(0);
    });
});

describe('review: the title\'s original language reaches the player (finding 4)', () => {
    const titleOriginalOf = (ctx) => require('../src/common/streamAudio').titleOriginalOf(ctx);
    const dual = torrentio('Show.S01E05.1080p.BluRay.Dual.Audio.x265-GRP');
    const animeStreams = [
        torrentio('[SubsPlease] Show - 05 (1080p) [A1B2C3D4].mkv'),
        torrentio('Show 05 1080p', { provider: 'NyaaSi' }),
        dual,
    ];
    test('the ranking says what it decided: Japanese for a Cinemeta anime, nothing for a western title', () => {
        expect(titleOriginalOf(audioContext({ want: want(ORIGINAL), metaId: 'tt123', titleName: 'Show', streams: animeStreams }))).toBe('jpn');
        expect(titleOriginalOf(audioContext({ want: want(ORIGINAL), metaId: 'tt123', titleName: 'Show', streams: [dual] }))).toBeNull();
    });
    test('the player plays Japanese from a Dual Audio release once the title is known to be anime', () => {
        const base = { seriesAudioLanguage: null, audioLanguage: ORIGINAL, metaId: 'tt123', stream: dual };
        expect(playerAudioLanguages({ ...base, titleOriginal: 'jpn' })).toEqual(['jpn']);
        expect(playerAudioLanguages({ ...base, titleOriginal: null })).toEqual([]);
        // A language asked for outright wins over the original.
        expect(playerAudioLanguages({ ...base, audioLanguage: 'eng', titleOriginal: 'jpn' })).toEqual(['eng']);
    });
});

describe('review: the remembered original language per title (finding 4)', () => {
    const memory = () => require('../src/common/titleOriginalAudio');
    test('nothing stored reads as no title', () => {
        expect(memory().readTitleOriginals(null)).toEqual({});
    });
    test('a written title reads back; null (no original) is a decision too', () => {
        const { readTitleOriginals, withTitleOriginal, writeTitleOriginals } = memory();
        const jpn = { lang: 'jpn', n: 20, video: 'v1', rules: 1, complete: true };
        const one = withTitleOriginal({}, 'tt123', jpn, 5);
        expect(readTitleOriginals(writeTitleOriginals(one))).toEqual({ tt123: { ...jpn, at: 5 } });
        expect(withTitleOriginal(one, 'tt123', { ...jpn, lang: null }, 6)).toEqual({ tt123: { ...jpn, lang: null, at: 6 } });
    });
    test('bounded: the oldest title goes first', () => {
        const { withTitleOriginal, MAX_TITLES } = memory();
        let titles = {};
        for (let i = 0; i < MAX_TITLES + 3; i++) titles = withTitleOriginal(titles, `tt${i}`, { lang: 'jpn', n: 1, video: 'v', rules: 1, complete: true }, i);
        expect(Object.keys(titles)).toHaveLength(MAX_TITLES);
        expect(titles.tt0).toBeUndefined();
        expect(titles[`tt${MAX_TITLES + 2}`]).toEqual({ lang: 'jpn', n: 1, video: 'v', rules: 1, complete: true, at: MAX_TITLES + 2 });
    });
    test.each([
        ['not json'], ['[]'], ['{"version":2,"titles":{}}'],
        ['{"version":1,"titles":{"tt1":{"lang":3,"n":1,"video":"v","rules":1,"at":1}}}'],
        ['{"version":1,"titles":{"tt1":{"lang":"jpn","at":1}}}'],
        ['{"version":1,"titles":{"tt1":{"lang":"jpn","n":1,"rules":1,"complete":true,"at":1}}}'],
        ['{"version":1,"titles":{"tt1":{"lang":"jpn","n":1,"video":"v","rules":1,"at":1}}}'],
    ])('%s fails loud', (raw) => {
        expect(() => memory().readTitleOriginals(raw)).toThrow(/titleOriginalAudio/);
    });
});

// The second review (findings C and F): the store over its storage.
describe('review 2: the remembered original language per title, as a store', () => {
    const store = (raw = null) => {
        const box = { raw, reports: [], at: 0 };
        const titles = require('../src/common/titleOriginalAudio').createTitleOriginals({
            load: () => box.raw,
            save: (next) => { box.raw = next; },
            report: (message, error) => box.reports.push(String(error)),
            now: () => { box.at += 1; return box.at; },
        });
        return { box, titles };
    };
    // A decision over `n` streams of one video, under the deciding rules' version.
    const decided = (lang, n, video = 'tt1:1:1', rules = 1) => ({ lang, n, video, rules, complete: true });
    test('what the full set decided reads back for the player', () => {
        const { titles } = store();
        titles.remember('tt1', decided('jpn', 40));
        expect(titles.read('tt1')).toBe('jpn');
        expect(titles.read('tt2')).toBeNull();
    });
    test('C: a smaller sample of the same video never forgets nor changes what a larger one decided', () => {
        const { titles } = store();
        titles.remember('tt1', decided('jpn', 40));
        // One addon in with plain names: 6 streams say nothing of anime.
        titles.remember('tt1', decided(null, 6));
        expect(titles.read('tt1')).toBe('jpn');
        // The same or a larger sample decides again.
        titles.remember('tt1', decided(null, 40));
        expect(titles.read('tt1')).toBeNull();
        titles.remember('tt1', decided('jpn', 12));
        expect(titles.read('tt1')).toBeNull();
    });
    test('C: only the full set, every addon in and no addon filter, is a sample', () => {
        const { sampleSize } = require('../src/common/titleOriginalAudio');
        const streams = [{}, {}, {}];
        expect(sampleSize({ streams, addonsLoading: 0, allAddons: true })).toBe(3);
        expect(sampleSize({ streams, addonsLoading: 1, allAddons: true })).toBeNull();
        expect(sampleSize({ streams, addonsLoading: 0, allAddons: false })).toBeNull();
        expect(sampleSize({ streams: [], addonsLoading: 0, allAddons: true })).toBeNull();
    });
    test('F: an unreadable store of this version is reported once, then written fresh', () => {
        const { box, titles } = store('{"version":1,"titles":{"tt9":"broken"');
        expect(titles.read('tt9')).toBeNull();
        expect(titles.read('tt9')).toBeNull();
        expect(box.reports).toHaveLength(1);
        titles.remember('tt1', decided('jpn', 10));
        expect(titles.read('tt1')).toBe('jpn');
        expect(box.reports).toHaveLength(1);
        expect(JSON.parse(box.raw).titles).toEqual({ tt1: { lang: 'jpn', n: 10, video: 'tt1:1:1', rules: 1, complete: true, at: expect.any(Number) } });
    });
    test('F: a newer build\'s store is reported once and left for that build', () => {
        const newer = '{"version":99,"titles":{}}';
        const { box, titles } = store(newer);
        titles.remember('tt1', decided('jpn', 10));
        expect(titles.read('tt1')).toBeNull();
        expect(box.raw).toBe(newer);
        expect(box.reports).toHaveLength(1);
    });
    test('F: Clear data removes it with the profile\'s other keys, read from the store module itself', () => {
        const source = require('fs').readFileSync(require('path').join(__dirname, '../src/core/Error/Error.tsx'), 'utf8');
        expect(source).toMatch(/TITLE_ORIGINAL_KEY/);
        expect(source).toMatch(/'rillio\/common\/titleOriginalAudio'/);
        expect(source).not.toMatch(/'rillio\/common\/wantedStreamAudio'/);
    });
});

// The third review (findings N2, N3, N6 and F's recency).
describe('review 3: the title store never breaks the page, and follows the video played', () => {
    const decided = (lang, n, video, rules = 1, complete = true) => ({ lang, n, video, rules, complete });
    const store = ({ raw = null, save } = {}) => {
        const box = { raw, reports: [], at: 0 };
        const titles = require('../src/common/titleOriginalAudio').createTitleOriginals({
            load: () => box.raw,
            save: save ?? ((next) => { box.raw = next; }),
            report: (message, error) => box.reports.push(String(error)),
            now: () => { box.at += 1; return box.at; },
        });
        return { box, titles };
    };
    test('N2: a full storage is reported, never thrown into the page', () => {
        const quota = () => { throw new Error('QuotaExceededError: the quota has been exceeded'); };
        const { box, titles } = store({ save: quota });
        expect(() => titles.remember('tt1', decided('jpn', 40, 'tt1:1:1'))).not.toThrow();
        expect(box.reports.join()).toMatch(/QuotaExceededError/);
        expect(titles.read('tt1')).toBeNull();
    });
    test('N3: each episode\'s full set decides for the episode played next', () => {
        const { titles } = store();
        // S01E01: 120 streams, 50 of them anime releases: not anime.
        titles.remember('tt1', decided(null, 120, 'tt1:1:1'));
        // S01E05: 40 streams, most of them anime releases.
        titles.remember('tt1', decided('jpn', 40, 'tt1:1:5'));
        expect(titles.read('tt1')).toBe('jpn');
    });
    test('N3: a decision under older rules is replaced by any full set', () => {
        const { titles } = store();
        titles.remember('tt1', decided(null, 120, 'tt1:1:1', 1));
        titles.remember('tt1', decided('jpn', 30, 'tt1:1:1', 2));
        expect(titles.read('tt1')).toBe('jpn');
    });
    test('N3: the rules version comes from the decider', () => {
        expect(require('../src/common/streamAudio').TITLE_ORIGINAL_RULES).toEqual(expect.any(Number));
    });
    test('F: a smaller sample keeps the decision but refreshes its recency', () => {
        const { box, titles } = store();
        titles.remember('tt1', decided('jpn', 40, 'tt1:1:1'));
        const first = JSON.parse(box.raw).titles.tt1.at;
        titles.remember('tt1', decided(null, 6, 'tt1:1:1'));
        const entry = JSON.parse(box.raw).titles.tt1;
        expect(entry).toMatchObject({ lang: 'jpn', n: 40 });
        expect(entry.at).toBeGreaterThan(first);
    });
    test('R4-5: with an addon failed, the leftover streams of another video do not replace a complete decision', () => {
        const { titles } = store();
        titles.remember('tt1', decided('jpn', 40, 'tt1:1:1'));
        titles.remember('tt1', decided(null, 4, 'tt1:1:5', 1, false));
        expect(titles.read('tt1')).toBe('jpn');
        // Every addon answered: that video's set decides again.
        titles.remember('tt1', decided(null, 30, 'tt1:1:5'));
        expect(titles.read('tt1')).toBeNull();
    });
    test('R4-5: an addon that always fails does not freeze the first decision', () => {
        const { titles } = store();
        titles.remember('tt1', decided(null, 120, 'tt1:1:1', 1, false));
        titles.remember('tt1', decided('jpn', 40, 'tt1:1:5', 1, false));
        expect(titles.read('tt1')).toBe('jpn');
    });
    test('R4-5: an addon with no streams for the video answered; one that errored did not', () => {
        const { failedAddons } = require('../src/common/titleOriginalAudio');
        const err = (content) => ({ content: { type: 'Err', content } });
        const ready = { content: { type: 'Ready', content: [] } };
        expect(failedAddons([ready, { content: { type: 'Loading' } }, err({ type: 'EmptyContent' })])).toBe(0);
        expect(failedAddons([ready, err({ type: 'EmptyContent' }), err({ type: 'Env', content: { code: 1, message: 'Failed to fetch' } }), err({ type: 'UnexpectedResponse', content: 'x' })])).toBe(2);
    });
});

describe('review 4 R4-4: an unmarked western release with subtitles in the wanted language is a maybe', () => {
    const western = (lang) => audioContext({ want: want(lang), metaId: 'tt9', titleName: 'Movie' });
    test('English.Subs: 1 for English, below an unmarked release, above a named other language', () => {
        expect(level(torrentio('Movie.2023.1080p.BluRay.English.Subs'), western('eng'))).toBe(1);
        expect(level(torrentio('Movie.2023.1080p.WEB'), western('eng'))).toBe(2);
        expect(level(torrentio('Movie.2023.iTA.1080p.English.Subs'), western('eng'))).toBe(0);
    });
    test('still a no: subtitles in a language the release is not presumed to speak', () => {
        expect(level(torrentio('Movie.2023.1080p.SUB.ITA'), western('ita'))).toBe(0);
        expect(level(torrentio('Movie.2023.VOSTFR.1080p'), western('fra'))).toBe(0);
    });
});

describe('a western release with a "Multi Subs" flag line', () => {
    const ctx = audioContext({ want: want('eng'), metaId: 'tt9', titleName: 'Movie' });
    test.each([
        ['Movie.2023.HUN.1080p.Multi.Subs', '🇭🇺', 0],
        ['Movie.2023.1080p.WEB-DL.PL.Dubbing.MultiSubs', '🇵🇱', 0],
        ['Movie 2023 1080p BluRay Multi Subs', '🇬🇧', 2],
        ['Movie.2023.1080p.BluRay.English.Subs', '🇬🇧', 1],
    ])('%s, %s: %i for English', (release, flag, expected) => {
        expect(level(torrentio(release, { flags: `Multi Subs / ${flag}` }), ctx)).toBe(expected);
    });
    test('of an anime title: subtitles, whatever tracker it comes from', () => {
        const stream = torrentio('Frieren.S01E05.1080p.WEB.Multi.Subs', { provider: '1337x', flags: 'Multi Subs / 🇬🇧 / 🇮🇹' });
        const anime = (lang) => audioContext({ want: want(lang), metaId: 'kitsu:1', titleName: 'Frieren' });
        expect(level(stream, anime(ORIGINAL))).toBe(2);
        expect(level(stream, anime('ita'))).toBe(0);
    });
});

describe('the picker\'s languages in these streams', () => {
    test('of an anime title: those of a "Multi Subs" line are subtitles there too', () => {
        const { availableLanguages } = require('../src/routes/MetaDetails/StreamsList/streamQuality');
        const streams = [torrentio('Frieren.S01E05.1080p.Multi.Subs', { provider: '1337x', flags: 'Multi Subs / 🇬🇧 / 🇮🇹' })];
        const names = (metaId) => availableLanguages(streams, audioContext({ want: want('eng'), metaId, titleName: 'Frieren', streams })).sort();
        expect(names('kitsu:1')).toEqual([]);
        expect(names('tt9')).toEqual(['eng', 'ita']);
    });
});

describe('an anime release whose flag line lists subtitles', () => {
    const ctx = (lang) => audioContext({ want: want(lang), metaId: 'kitsu:1', titleName: 'Frieren' });
    const erai = (flags) => torrentio('[Erai-raws] Frieren - 05 [1080p][Multiple Subtitle][ENG][POR-BR][SPA-LA][SPA][ARA][FRE][GER][ITA][RUS]', { provider: 'NyaaSi', flags });
    const plain = torrentio('[SubsPlease] Frieren - 05 (1080p) [1A2B3C4D].mkv', { provider: 'NyaaSi' });
    test('a match for Original and Japanese, a no for Italian, for English as a plain fansub release', () => {
        const stream = erai('Multi Subs / 🇬🇧 / 🇮🇹 / 🇪🇸');
        expect(level(stream, ctx(ORIGINAL))).toBe(2);
        expect(level(stream, ctx('jpn'))).toBe(2);
        expect(level(stream, ctx('ita'))).toBe(0);
        expect(level(plain, ctx('eng'))).toBe(1);
        expect(level(stream, ctx('eng'))).toBe(1);
        // The flag line changes nothing the name did not say.
        expect(level(erai(''), ctx('eng'))).toBe(1);
    });
    test('Japanese among the subtitles does not take the Japanese audio away', () => {
        const stream = erai('Multi Subs / 🇬🇧 / 🇯🇵');
        expect(level(stream, ctx(ORIGINAL))).toBe(2);
        expect(level(stream, ctx('jpn'))).toBe(2);
    });
    test('an English dub still ranks above it for English', () => {
        expect(level(torrentio('[Yameii] Frieren - 05 [English Dub] [1080p]', { provider: 'NyaaSi' }), ctx('eng'))).toBe(2);
    });
});

describe('review 4 R4-1: an anime release with a long subtitle list is not a dub', () => {
    test('the Erai-raws list: a match for Original, a no for an Italian viewer', () => {
        const erai = torrentio('[Erai-raws] Frieren - 05 [1080p][Multiple Subtitle][ENG][POR-BR][SPA-LA][SPA][ARA][FRE][GER][ITA][RUS]', { provider: 'NyaaSi' });
        const ctx = (lang) => audioContext({ want: want(lang), metaId: 'kitsu:1', titleName: 'Frieren' });
        expect(level(erai, ctx(ORIGINAL))).toBe(2);
        expect(level(erai, ctx('jpn'))).toBe(2);
        expect(level(erai, ctx('ita'))).toBe(0);
    });
});

describe('review 3 N6: a multi-audio release with subtitles in the wanted language is a maybe', () => {
    test('Multi Audio, English and Spanish subtitles: 1 for English, not 0', () => {
        const ctx = audioContext({ want: want('eng'), metaId: 'tt1', titleName: 'Frieren' });
        expect(level(torrentio('Frieren S01E05 1080p Multi Audio Eng Sub Spa Sub'), ctx)).toBe(1);
        // Subtitles in the language and no multi audio: still a no.
        expect(level(torrentio('Frieren S01E05 1080p ITA Eng Sub'), ctx)).toBe(0);
    });
});

describe('review: one picked series language for the whole page (finding 9)', () => {
    test('a pick stands for its title while the model still says what it said', () => {
        const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
        const heard = [];
        picks.subscribe(() => heard.push(picks.effective('tt1', 'jpn')));
        expect(picks.effective('tt1', 'jpn')).toBe('jpn');
        picks.pick('tt1', 'jpn', 'eng');
        expect(heard).toEqual(['eng']);
        expect(picks.effective('tt1', 'jpn')).toBe('eng');
        // Another title, or a model that brought a newer value: the pick is not theirs.
        expect(picks.effective('tt2', 'jpn')).toBe('jpn');
        expect(picks.effective('tt1', 'ita')).toBe('ita');
    });
    test('R4-2: back from the player, the re-read model decides, also when it says what it said before the pick', async () => {
        const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
        // jpn remembered, English picked on the page; the player's switch
        // back to Japanese makes the model say jpn again.
        picks.pick('tt1', 'jpn', 'eng');
        let answer;
        const settled = picks.settle(() => new Promise((resolve) => { answer = resolve; }));
        // Until the model is read again the page keeps the pick (no flash).
        expect(picks.effective('tt1', 'jpn')).toBe('eng');
        const heard = [];
        picks.subscribe(() => heard.push(picks.effective('tt1', 'jpn')));
        answer({ metaId: 'tt1', lang: 'jpn' });
        await settled;
        expect(heard).toEqual(['jpn']);
        expect(picks.effective('tt1', 'jpn')).toBe('jpn');
    });
    test('review 5: the old value never shows on return, whether the page or the store has the answer first', async () => {
        const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
        // Remembered jpn, English picked: the core stored it, the page's
        // model still says jpn.
        picks.pick('tt1', 'jpn', 'eng');
        await picks.settle(async () => ({ metaId: 'tt1', lang: 'eng' }));
        expect(picks.effective('tt1', 'jpn')).toBe('eng');
        expect(picks.effective('tt1', 'eng')).toBe('eng');
        // And then switched back to Japanese in the player.
        expect(picks.effective('tt1', 'eng')).toBe('eng');
        await picks.settle(async () => ({ metaId: 'tt1', lang: 'jpn' }));
        expect(picks.effective('tt1', 'jpn')).toBe('jpn');
        // Another language from the player.
        expect(picks.effective('tt1', 'fra')).toBe('fra');
    });
    test('review 5: a model that holds another title, or none yet, ends the pick', async () => {
        for (const model of [{ metaId: 'tt2', lang: 'fra' }, null]) {
            const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
            picks.pick('tt1', 'jpn', 'eng');
            await picks.settle(async () => model);
            expect(picks.effective('tt1', 'jpn')).toBe('jpn');
        }
    });
    test('R4-2: a pick made while the model is being read is newer, and stays', async () => {
        const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
        picks.pick('tt1', 'jpn', 'eng');
        await picks.settle(async () => { picks.pick('tt1', 'jpn', 'ita'); return { metaId: 'tt1', lang: 'jpn' }; });
        expect(picks.effective('tt1', 'jpn')).toBe('ita');
    });
    test.each([['after an earlier pick', true], ['with no earlier pick', false]])('review 5: a pick made during the read shows although the read brings another value, %s', async (_, earlier) => {
        const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
        if (earlier) picks.pick('tt1', 'jpn', 'eng');
        let answer;
        const settled = picks.settle(() => new Promise((resolve) => { answer = resolve; }));
        // The page still shows the old model; the player made it French.
        picks.pick('tt1', 'jpn', 'ita');
        expect(picks.effective('tt1', 'jpn')).toBe('ita');
        answer({ metaId: 'tt1', lang: 'fra' });
        await settled;
        // The page's own model may be a moment behind.
        expect(picks.effective('tt1', 'jpn')).toBe('ita');
        expect(picks.effective('tt1', 'fra')).toBe('ita');
        // From here it stands as any pick: a newer model value wins.
        expect(picks.effective('tt1', 'deu')).toBe('deu');
    });
    test('review 6: of overlapping reads the one asked last decides, in either order of answers', async () => {
        for (const order of [[0, 1], [1, 0]]) {
            const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
            picks.pick('tt1', 'jpn', 'eng');
            const answer = [];
            const reads = [0, 1].map(() => picks.settle(() => new Promise((resolve) => { answer.push(resolve); })));
            for (const i of order) {
                answer[i]({ metaId: 'tt1', lang: ['ita', 'fra'][i] });
                await reads[i];
            }
            expect(picks.effective('tt1', 'jpn')).toBe('fra');
        }
    });
    test('review 6: a pick made during overlapping reads stands on any model until the last answer is in', async () => {
        const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
        const answer = [];
        const reads = [0, 1].map(() => picks.settle(() => new Promise((resolve) => { answer.push(resolve); })));
        picks.pick('tt1', 'jpn', 'ita');
        // The page has the new model before the store has its answer.
        expect(picks.effective('tt1', 'fra')).toBe('ita');
        answer[0]({ metaId: 'tt1', lang: 'fra' });
        await reads[0];
        expect(picks.effective('tt1', 'deu')).toBe('ita');
        answer[1]({ metaId: 'tt1', lang: 'deu' });
        await reads[1];
        expect(picks.effective('tt1', 'jpn')).toBe('ita');
        expect(picks.effective('tt1', 'deu')).toBe('ita');
        expect(picks.effective('tt1', 'fra')).toBe('fra');
    });
    test('review 5: a read that fails keeps the picks as they were', async () => {
        const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
        picks.pick('tt1', 'jpn', 'eng');
        await expect(picks.settle(async () => { throw new Error('down'); })).rejects.toThrow('down');
        expect(picks.effective('tt1', 'jpn')).toBe('eng');
        expect(picks.effective('tt1', 'fra')).toBe('fra');
    });
    test('R4-2: leaving the page drops the pick', () => {
        const picks = require('../src/common/seriesAudioPick').createSeriesAudioPicks();
        picks.pick('tt1', 'jpn', 'eng');
        picks.clear();
        expect(picks.effective('tt1', 'jpn')).toBe('jpn');
    });
    test('R4-2: the details page settles the pick', () => {
        const source = require('fs').readFileSync(require('path').join(__dirname, '../src/routes/MetaDetails/MetaDetails.tsx'), 'utf8');
        // After useMetaDetails: its own re-read on coming back is asked first.
        expect(source).toMatch(/useMetaDetails\(urlParams\);[\s\S]*useSettledSeriesAudioPick\(/);
    });
    test('the streams page and the episode list both read it', () => {
        const fs = require('fs');
        const path = require('path');
        for (const file of ['routes/MetaDetails/StreamsList/CuratedStreams.tsx', 'routes/MetaDetails/VideosList/VideosList.tsx']) {
            const source = fs.readFileSync(path.join(__dirname, '../src', file), 'utf8');
            expect(source).toMatch(/useSeriesAudioLanguage\(/);
        }
    });
});
