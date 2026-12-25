// What a release name says about its audio (common/releaseAudio.js). The
// names are written in the shapes the addons return them: Torrentio's
// "title line + file line + 👤 💾 ⚙️ line" description, scene and p2p tags,
// anime fansub naming.

const { parseReleaseAudio, namedLanguages } = require('../src/common/releaseAudio');

// A Torrentio stream: the release name, then its stats line.
const torrentio = (release, { provider = 'ThePirateBay', flags = '' } = {}) => ({
    name: 'Torrentio\n1080p',
    description: `${release}\n👤 42 💾 2.1 GB ⚙️ ${provider}${flags ? `\n${flags}` : ''}`,
});
const read = (release, options, titleName = null) => {
    const audio = parseReleaseAudio(torrentio(release, options), titleName);
    return {
        named: [...audio.named].sort(),
        subs: [...audio.subs].sort(),
        dub: audio.dub,
        original: audio.original,
        multi: audio.multi,
    };
};

describe('audio languages a release names', () => {
    test.each([
        // [release, flags line, named audio languages]
        ['Movie.2023.1080p.WEB-DL.DDP5.1.H.264-GRP', '🇮🇹', ['ita']],
        ['Movie.2023.1080p.WEB-DL.DDP5.1.H.264-GRP', '🇬🇧 / 🇯🇵', ['eng', 'jpn']],
        ['Movie.2023.iTALiAN.1080p.BluRay.x264-GRP', '', ['ita']],
        ['Movie 2023 1080p WEB-DL iTA ENG AC3 5.1-GRP', '', ['eng', 'ita']],
        ['Movie.2023.FRENCH.1080p.WEB.H264-GRP', '', ['fra']],
        ['Movie.2023.GERMAN.DL.1080p.BluRay.x264-GRP', '', ['deu']],
        ['Movie.2023.GER.1080p.WEB.h264-GRP', '', ['deu']],
        ['Movie.2023.SPANISH.1080p.WEB-DL.x264-GRP', '', ['spa']],
        ['Movie.2023.1080p.PT-BR.WEB-DL.x264-GRP', '', ['por']],
        ['Movie 2023 1080p WEB-DL Hindi DD5.1 x264', '', ['hin']],
        ['Movie.2023.RUS.1080p.WEB-DL.H.264', '', ['rus']],
        ['Movie.2023.KOR.1080p.WEB-DL.H.264', '', ['kor']],
        ['Movie.2023.HEB.1080p.WEB-DL.H.264', '', ['heb']],
        ['Movie.2023.JAP.1080p.BluRay.x264', '', ['jpn']],
        ['Movie.2023.1080p.WEB-DL.Japanese.AAC2.0.x264', '', ['jpn']],
        ['Movie.2023.1080p.WEB-DL.x264-GRP', '', []],
    ])('%s %s -> %j', (release, flags, named) => {
        expect(read(release, { flags }).named).toEqual(named);
    });

    test('a lowercase three-letter code that is also a word is prose, not a tag', () => {
        // "por" (Spanish, Portuguese), "spa", "fra" (Italian), "tel", "pol".
        expect(read('pelicula por la spa fra tel pol 2023 1080p').named).toEqual([]);
    });
});

describe('dubs and the original version', () => {
    test('English Dub, Eng Dub, and a bare Dubbed are English dubs', () => {
        expect(read('Frieren S01E05 1080p WEB-DL English Dub AAC x264')).toMatchObject({ named: ['eng'], dub: true, original: false });
        // "raws" in the group's name says nothing about this release.
        expect(read('[Erai-raws] Frieren - 05 [1080p][Eng Dub].mkv')).toMatchObject({ named: ['eng'], dub: true, original: false });
        expect(read('Frieren.S01E05.1080p.Dubbed.WEB.x264')).toMatchObject({ named: ['eng'], dub: true });
    });

    test('a language before Dubbed is that dub', () => {
        expect(read('Movie (2023) Hindi Dubbed 1080p WEB-DL x264 ESub')).toMatchObject({ named: ['hin'], dub: true, subs: [] });
        expect(read('Movie.2023.iTA.DUB.1080p')).toMatchObject({ named: ['ita'], dub: true });
    });

    test('French and Spanish dub tags', () => {
        for (const tag of ['VFF', 'VFQ', 'VF', 'TRUEFRENCH']) {
            expect(read(`Movie.2023.${tag}.1080p.WEB.H264-GRP`)).toMatchObject({ named: ['fra'], dub: true });
        }
        expect(read('Movie.2023.1080p.LATINO.WEB-DL.x264')).toMatchObject({ named: ['spa'], dub: true });
        expect(read('Movie.2023.1080p.CASTELLANO.WEB-DL.x264')).toMatchObject({ named: ['spa'], dub: true });
    });

    test('Dual Audio with no list is English plus the original', () => {
        expect(read('[Judas] Frieren - S01E05 (1080p) [Dual Audio][x265 10bit].mkv', { provider: 'NyaaSi' }))
            .toMatchObject({ named: ['eng'], original: true, multi: true, dub: false });
        expect(read('Frieren.S01E05.1080p.BluRay.Dual-Audio.x264-GRP')).toMatchObject({ named: ['eng'], original: true });
    });

    test('Dual Audio that lists its languages is those', () => {
        expect(read('Movie 2023 1080p WEB-DL Dual Audio [Hindi-English] DD5.1 x264 ESubs'))
            .toMatchObject({ named: ['eng', 'hin'], original: true, multi: false });
    });

    test('VO, VOSTFR and Subbed are the original version, naming no audio language', () => {
        expect(read('Show.S01E01.VOSTFR.1080p.WEB.x264-GRP')).toMatchObject({ named: [], subs: ['fra'], original: true });
        expect(read('Movie.2023.VO.1080p.BluRay')).toMatchObject({ named: [], original: true });
        expect(read('Frieren S01E05 1080p Subbed')).toMatchObject({ named: [], original: true });
        expect(read('Movie.2023.1080p.SUBFRENCH.WEB')).toMatchObject({ named: [], subs: ['fra'] });
    });
});

describe('MULTi', () => {
    test('with listed languages: those, and more may be there', () => {
        expect(read('Movie.2023.MULTi.FRENCH.ENGLISH.1080p.BluRay.x264-GRP'))
            .toMatchObject({ named: ['eng', 'fra'], multi: true, original: true });
        expect(read('Movie.2023.MULTi.VFF.1080p.WEB.H264-GRP')).toMatchObject({ named: ['fra'], multi: true, dub: true });
    });
    test('without a list: no language for sure', () => {
        expect(read('Movie.2023.MULTi.1080p.WEB.H264-GRP')).toMatchObject({ named: [], multi: true, original: true });
        expect(read('Movie 2023 1080p Multi Audio')).toMatchObject({ named: [], multi: true });
    });
    test('Multi-Subs and MULTiSubs are subtitles, not audio', () => {
        expect(read('Movie.2023.1080p.WEB-DL.Multi-Subs')).toMatchObject({ named: [], multi: false });
        const gentlemen = 'The Gentlemen (2024) (Season 1) (S01E01-E08) (1080p NF WEB-DL HDR-DV x265 HEVC) (Audio English-MULTiSubs) (elladajarek)';
        expect(read(gentlemen)).toMatchObject({ named: ['eng'], multi: false });
    });
});

describe('subtitle languages are not audio', () => {
    test.each([
        ['Movie.2023.1080p.WEB.SUB.ITA', ['ita']],
        ['Movie.2023.1080p.WEB.Sub-ITA.x264', ['ita']],
        ['Movie 2023 1080p WEB Eng Subs', ['eng']],
        ['Movie 2023 1080p BluRay English Subtitles', ['eng']],
        ['Movie.2023.1080p.Subs.ENG.FRE.x264', ['eng', 'fra']],
    ])('%s: subtitles %j, no audio', (release, subs) => {
        expect(read(release)).toMatchObject({ named: [], subs });
    });
    test('the audio before "AC3 Sub iTA" stays audio', () => {
        expect(read('Movie 2023 1080p iTA AC3 Sub iTA')).toMatchObject({ named: ['ita'], subs: ['ita'] });
    });
});

describe('the title\'s own words are not tags', () => {
    test('The Italian Job names no Italian; its iTALiAN tag still counts', () => {
        expect(read('The.Italian.Job.2003.1080p.BluRay.x264-GRP', {}, 'The Italian Job').named).toEqual([]);
        expect(read('The.Italian.Job.2003.iTALiAN.1080p.BluRay.x264-GRP', {}, 'The Italian Job').named).toEqual(['ita']);
        // Without the title it is the trap the cut exists for.
        expect(read('The.Italian.Job.2003.1080p.BluRay.x264-GRP').named).toEqual(['ita']);
    });
    test('The French Dispatch, English Teacher', () => {
        expect(read('The French Dispatch 2021 1080p WEBRip x265', {}, 'The French Dispatch').named).toEqual([]);
        expect(read('English.Teacher.S01E01.1080p.WEB.h264-GRP', {}, 'English Teacher').named).toEqual([]);
    });
});

describe('anime releases', () => {
    const anime = (stream) => parseReleaseAudio(stream, null).anime;
    test('an anime tracker, fansub naming, a CRC32 tag', () => {
        expect(anime(torrentio('One Piece 1100 1080p', { provider: 'NyaaSi' }))).toBe(true);
        expect(anime(torrentio('[SubsPlease] Frieren - 05 (1080p) [A1B2C3D4].mkv'))).toBe(true);
        expect(anime(torrentio('[Erai-raws] Frieren - 05 [1080p][Multiple Subtitle].mkv'))).toBe(true);
        expect(anime(torrentio('Frieren.S01E05.1080p.WEB.H264-GRP [1A2B3C4D]'))).toBe(true);
    });
    test('a western release is not', () => {
        expect(anime(torrentio('Movie.2023.1080p.WEB-DL.DDP5.1.H.264-GRP'))).toBe(false);
        expect(anime(torrentio('[YTS.MX] Movie (2023) [1080p] [WEBRip]'))).toBe(false);
    });
});

describe('the picker\'s languages in these streams', () => {
    test('named audio only, the title cut out', () => {
        const streams = [
            torrentio('The.Italian.Job.2003.1080p.BluRay.x264'),
            torrentio('The.Italian.Job.2003.FRENCH.1080p'),
            torrentio('The.Italian.Job.2003.1080p.SUB.ITA'),
        ];
        expect(namedLanguages(streams, 'The Italian Job').sort()).toEqual(['fra']);
    });
});

// The review of 2026-12-22 (findings 1, 2, 3, 5, 6, 7, 8), each on the
// release shape it was found on.
describe('a bare Dub is English only when nothing else names the language', () => {
    test('a Rutor release flagged Russian is a Russian dub, not English', () => {
        const rutor = { name: 'Torrentio\n1080p', description: 'Оппенгеймер / Oppenheimer (2023) BDRip 1080p | Dub | Лицензия\n👤 40 💾 9 GB ⚙️ Rutor 🇷🇺' };
        const audio = parseReleaseAudio(rutor, 'Oppenheimer');
        expect([...audio.named]).toEqual(['rus']);
        expect(audio.dub).toBe(true);
    });
    test('a lowercase ukr after Dub names Ukrainian (no flag needed)', () => {
        expect(read('Oppenheimer.2023.1080p.BluRay.Dub.ukr', {}, 'Oppenheimer')).toMatchObject({ named: ['ukr'], dub: true });
    });
    test('unambiguous lowercase codes are read', () => {
        expect(read('movie.2023.1080p.web.rus.eng', {}, 'Movie').named).toEqual(['eng', 'rus']);
    });
    test('a bare Dub with nothing else is still English', () => {
        expect(read('Frieren.S01E05.1080p.Dubbed.WEB.x264')).toMatchObject({ named: ['eng'], dub: true });
    });
});

describe('a pathological description is read in bounded time', () => {
    test('tens of thousands of newlines and a megabyte line', () => {
        const stream = { name: 'Torrentio', description: `[Group] x${'\n'.repeat(40000)} - ${'a'.repeat(1000000)}\n👤 1 💾 1 GB ⚙️ ThePirateBay` };
        const started = Date.now();
        for (let i = 0; i < 5; i++) parseReleaseAudio(stream, 'Show');
        // Five parses (one ranking update reads a stream about that often).
        expect(Date.now() - started).toBeLessThan(250);
    });
});

describe('ESub and MSub say nothing about the audio', () => {
    test('they name no subtitle language either (only an explicit pair does)', () => {
        expect(read('Oppenheimer.2023.1080p.BluRay.x264.ESub', {}, 'Oppenheimer')).toMatchObject({ named: [], subs: [] });
        expect(read('Oppenheimer.2023.1080p.BluRay.x264.MSubs', {}, 'Oppenheimer')).toMatchObject({ named: [], subs: [] });
        expect(read('Oppenheimer.2023.1080p.BluRay.ENG.SUB', {}, 'Oppenheimer')).toMatchObject({ named: [], subs: ['eng'] });
    });
});

describe('the episode\'s own name is not a tag either', () => {
    const parse = (release, names) => [...parseReleaseAudio(torrentio(release), names).named];
    test('The French Mistake', () => {
        expect(parse('Supernatural.S06E15.The.French.Mistake.1080p.WEB', ['Supernatural', 'The French Mistake'])).toEqual([]);
        expect(parse('Supernatural.S06E15.The.French.Mistake.1080p.WEB.FRENCH', ['Supernatural', 'The French Mistake'])).toEqual(['fra']);
    });
});

describe('a title is cut with or without its leading article', () => {
    test('Italian.Job for The Italian Job', () => {
        expect(read('Italian.Job.2003.1080p.BluRay', {}, 'The Italian Job').named).toEqual([]);
        expect(read('Italian.Job.2003.iTALiAN.1080p.BluRay', {}, 'The Italian Job').named).toEqual(['ita']);
    });
});

describe('a subtitle word followed by languages leaves the ones before it as audio', () => {
    test('ITA ENG Sub ITA ENG: Italian and English audio and subtitles', () => {
        expect(read('Film.2020.ITA.ENG.Sub.ITA.ENG.1080p', {}, 'Film')).toMatchObject({ named: ['eng', 'ita'], subs: ['eng', 'ita'] });
    });
    test('a subtitle word with nothing after it still takes the one before', () => {
        expect(read('Movie 2023 1080p WEB Eng Subs')).toMatchObject({ named: [], subs: ['eng'] });
    });
});

describe('fansub naming, not a site tag or a year', () => {
    const anime = (release) => parseReleaseAudio(torrentio(release), null).anime;
    test('a bracketed domain is a site, a year after " - " is a year', () => {
        expect(anime('[ Torrent911.com ] Oppenheimer - 2023 1080p')).toBe(false);
        expect(anime('[YTS.MX] Movie - 2023 [1080p]')).toBe(false);
        expect(anime('[Group] Movie - 1999 1080p')).toBe(false);
    });
    test('fansub episodes still are', () => {
        expect(anime('[SubsPlease] Frieren - 05 (1080p).mkv')).toBe(true);
        expect(anime('  [Judas] Frieren - 105v2 (1080p).mkv')).toBe(true);
    });
});

// The second review (findings A, B, D, E, G, H).
describe('review 2 A: each "Lang Sub" pair keeps its own language', () => {
    test.each([
        ['Frieren S01E05 1080p WEB Eng Sub Ita Sub', ['eng', 'ita']],
        ['Frieren - 05 [ENG SUB][SPA SUB] 1080p', ['eng', 'spa']],
        ['Frieren S01E05 English Subtitles Spanish Subtitles 1080p', ['eng', 'spa']],
        ['Frieren S01E05 1080p ENG-SUB SPA-SUB', ['eng', 'spa']],
        ['Frieren S01E05 1080p Eng Sub, Spa Sub, Por Sub', ['eng', 'por', 'spa']],
        ['Movie.2023.1080p.WEB.Eng.Subs.Fre.Subs', ['eng', 'fra']],
    ])('%s: subtitles only, no audio', (release, subs) => {
        expect(read(release, {}, 'Frieren')).toMatchObject({ named: [], subs });
    });
    test('a language before a Dub word is the dub, not the previous subtitle word\'s', () => {
        expect(read('Show S01E05 1080p Eng Sub Ita Dub', {}, 'Show')).toMatchObject({ named: ['ita'], subs: ['eng'], dub: true });
    });
    test('a subtitle word with its own languages after it leaves the run before it alone', () => {
        expect(read('Film.2020.Sub.ITA.Sub.ENG.1080p', {}, 'Film')).toMatchObject({ named: [], subs: ['eng', 'ita'] });
        expect(read('Film.2020.ITA.ENG.Sub.ITA.ENG.1080p', {}, 'Film')).toMatchObject({ named: ['eng', 'ita'], subs: ['eng', 'ita'] });
        expect(read('Movie.2023.ENG.SUB.ITA.1080p', {}, 'Movie')).toMatchObject({ named: ['eng'], subs: ['ita'] });
    });
});

describe('review 2 B: a bare Dub in another script is not English', () => {
    const rutorName = 'Оппенгеймер / Oppenheimer (2023) BDRip 1080p | Dub | Лицензия';
    test('Cyrillic on a tracker that is not Russian: a dub, language unknown', () => {
        expect(read(rutorName, {}, 'Oppenheimer')).toMatchObject({ named: [], dub: true });
    });
    test('Rutor and RuTracker write a bare Dub for the Russian dub', () => {
        expect(read(rutorName, { provider: 'Rutor' }, 'Oppenheimer')).toMatchObject({ named: ['rus'], dub: true });
        expect(read('Oppenheimer (2023) BDRip 1080p | Dub', { provider: 'RuTracker' }, 'Oppenheimer')).toMatchObject({ named: ['rus'], dub: true });
    });
    test('Greek or Arabic letters: no language either', () => {
        expect(read('Οπενχάιμερ / Oppenheimer (2023) 1080p Dub', {}, 'Oppenheimer')).toMatchObject({ named: [], dub: true });
        expect(read('أوبنهايمر Oppenheimer 2023 1080p Dubbed', {}, 'Oppenheimer')).toMatchObject({ named: [], dub: true });
    });
    test('a named language next to the Dub still counts in any script', () => {
        expect(read('Оппенгеймер / Oppenheimer (2023) 1080p | Dub UKR', {}, 'Oppenheimer')).toMatchObject({ named: ['ukr'], dub: true });
    });
});

describe('review 2 D: a name cut to one word by its article is not cut', () => {
    const parse = (release, names) => [...parseReleaseAudio(torrentio(release), names).named].sort();
    test('an episode "The Italian" leaves an Italian Dub tag', () => {
        expect(parse('Show S01E05 1080p Italian Dub', ['Show', 'The Italian'])).toEqual(['ita']);
    });
    test('a title "The English" leaves the English of a dual release', () => {
        expect(parse('The.English.S01E01.1080p.Hindi.English.Dual.Audio', ['The English'])).toEqual(['eng', 'hin']);
    });
    test('a title "El Latino" leaves a LATINO tag', () => {
        expect(parse('El.Latino.2020.1080p.WEB.LATINO', ['El Latino'])).toEqual(['spa']);
    });
});

describe('review 2 E: lowercase codes that are words elsewhere stay prose', () => {
    test.each([
        ['Movie 2023 1080p ik heb de film gezien'],
        ['Movie 2023 1080p hin und zurück'],
        ['Movie 2023 1080p a kor filmje'],
    ])('%s', (release) => {
        expect(read(release, {}, 'Movie').named).toEqual([]);
    });
    test('the capitalised codes still are tags', () => {
        expect(read('Movie.2023.HEB.HIN.KOR.1080p', {}, 'Movie').named).toEqual(['heb', 'hin', 'kor']);
    });
});

describe('review 2 G: a dotted group name is a fansub group, a real domain a site', () => {
    const anime = (release) => parseReleaseAudio(torrentio(release), null).anime;
    test('dotted group names', () => {
        expect(anime('[Some.Group] Show - 05 [1080p]')).toBe(true);
        expect(anime('[Anime.Time] Show - 12 (1080p)')).toBe(true);
    });
    test('site tags', () => {
        expect(anime('[ OxTorrent.sbs ] Some Show - 05')).toBe(false);
        expect(anime('[ www.Torrent9.ph ] Movie - 1080p')).toBe(false);
        expect(anime('[ Cpasbien.to ] Show - 05 VOSTFR')).toBe(false);
    });
});

describe('a flag line that only says subtitles flags subtitle languages, where the name or anime bears it out', () => {
    const erai = '[Erai-raws] Frieren - 05 [1080p][Multiple Subtitle][ENG][POR-BR][SPA-LA][SPA][ARA][FRE][GER][ITA][RUS]';
    test('the Erai-raws name with "Multi Subs" flags: subtitles only, as the name says', () => {
        expect(read(erai, { provider: 'NyaaSi', flags: 'Multi Subs / 🇬🇧 / 🇮🇹 / 🇪🇸' }, 'Frieren'))
            .toMatchObject({ named: [], subs: ['ara', 'deu', 'eng', 'fra', 'ita', 'por', 'rus', 'spa'], multi: false });
    });
    test.each([['Multi Subs / 🇬🇧 / 🇮🇹'], ['Multi Sub / 🇬🇧 / 🇮🇹'], ['Subs / 🇬🇧 / 🇮🇹'], ['MultiSubs 🇬🇧 🇮🇹']])('%s: subtitles', (flags) => {
        // The name lists them as subtitles, or the release is anime.
        expect(read('Movie.2023.1080p.WEB.Subs.ENG.ITA', { flags }, 'Movie')).toMatchObject({ named: [], subs: ['eng', 'ita'] });
        expect(read('[Group] Frieren - 05 [1080p]', { flags }, 'Frieren')).toMatchObject({ named: [], subs: ['eng', 'ita'] });
        // Nothing bears it out: the flags may be the only sign of a dub.
        expect(read('Movie.2023.1080p.WEB', { flags }, 'Movie')).toMatchObject({ named: ['eng', 'ita'], subs: [] });
    });
    test.each([
        ['Movie.2023.HUN.1080p.Multi.Subs', '🇭🇺', 'hun', false],
        ['Movie.2023.1080p.WEB-DL.PL.Dubbing.MultiSubs', '🇵🇱', 'pol', true],
        ['Movie.2023.Lektor.PL.1080p.WEB-DL.Multi.Subs', '🇵🇱', 'pol', false],
        ['Movie.2023.1080p.NL.Gesproken.Multi.Subs', '🇳🇱', 'nld', false],
        ['Movie.2023.CZ.dabing.1080p.WEB-DL.Multi.Subs', '🇨🇿', 'ces', false],
        ['Movie 2023 1080p [Dub] Multi Subs', '🇷🇺', 'rus', true],
    ])('%s: the flag is the only sign of the dub, and stays audio', (release, flag, lang, dub) => {
        expect(read(release, { flags: `Multi Subs / ${flag}` }, 'Movie')).toMatchObject({ named: [lang], subs: [], dub });
    });
    test('Дубляж on RuTracker', () => {
        expect(read('Movie (2023) 1080p Дубляж Multi Subs', { provider: 'Rutracker', flags: 'Multi Subs / 🇷🇺' }, 'Movie').named).toEqual(['rus']);
    });
    test('a bare Dub on an anime release takes its language from the flags, English first', () => {
        const dub = (flags) => read('[Group] Frieren - 05 [1080p][Dub]', { flags }, 'Frieren');
        expect(dub('Multi Subs / 🇷🇺')).toMatchObject({ named: ['rus'], subs: [], dub: true });
        expect(dub('Multi Subs / 🇮🇹 / 🇬🇧')).toMatchObject({ named: ['eng'], subs: ['ita'], dub: true });
        expect(dub('Multi Subs / 🇯🇵')).toMatchObject({ named: ['eng'], subs: ['jpn'], dub: true });
    });
    test.each([
        ['Dual Audio / 🇬🇧 / 🇯🇵', ['eng', 'jpn']],
        ['🇮🇹', ['ita']],
        ['Multi Audio / Multi Subs / 🇬🇧 🇫🇷', ['eng', 'fra']],
        ['Dubbed / Multi Subs / 🇮🇹', ['ita']],
    ])('%s: audio', (flags, named) => {
        expect(read('Movie.2023.1080p.WEB', { flags }, 'Movie').named).toEqual(named);
    });
    test('a language the name gives as audio stays audio', () => {
        expect(read('Movie.2023.iTA.1080p.Multi.Subs', { flags: 'Multi Subs / 🇮🇹' }, 'Movie')).toMatchObject({ named: ['ita'], subs: [] });
    });
    test('flags in a release name that also says Multi Subs are the name\'s, not a language line', () => {
        expect(read('Movie 2023 🇮🇹 1080p Multi Subs', {}, 'Movie').named).toEqual(['ita']);
    });
});

// The sixth review (findings F1, F2, F5, F6).
describe('review 6', () => {
    const anime = (stream) => { const audio = parseReleaseAudio(stream, 'Frieren', true); return { named: [...audio.named].sort(), subs: [...audio.subs].sort() }; };
    test('F1: a bare Dub on an anime title: the tracker and the script speak before the flags', () => {
        expect(anime(torrentio('Frieren 05 [1080p] Dub Multi Subs', { provider: 'Rutor', flags: 'Multi Subs / 🇬🇧 / 🇷🇺' }))).toEqual({ named: ['rus'], subs: ['eng'] });
        expect(anime(torrentio('Фрірен 05 [1080p] Dub Multi Subs', { provider: 'Toloka', flags: 'Multi Subs / 🇬🇧 / 🇺🇦' }))).toEqual({ named: ['ukr'], subs: ['eng'] });
        expect(anime(torrentio('Фрірен 05 [1080p] Dub Multi Subs', { provider: 'Toloka', flags: 'Multi Subs / 🇬🇧' }))).toEqual({ named: [], subs: ['eng'] });
        expect(anime(torrentio('Frieren 05 [1080p] Dub Multi Subs', { flags: 'Multi Subs / 🇬🇧 / 🇷🇺' }))).toEqual({ named: ['eng'], subs: ['rus'] });
    });
    test('F5: a Japanese name does not hide the English of a bare Dub on an anime title, whatever the tracker', () => {
        expect(anime(torrentio('葬送のフリーレン S01E05 1080p Dub', { provider: '1337x' })).named).toEqual(['eng']);
    });
    test.each([
        ['Movie 2023 1080p Subs ENG FRE-CA ITA', ['eng', 'fra', 'ita']],
        ['Movie 2023 1080p Subs ENG POR-EU ITA', ['eng', 'ita', 'por']],
        ['Movie 2023 1080p Subs ENG SPA-AR ITA', ['eng', 'ita', 'spa']],
        ['Movie 2023 1080p Subs ENG SPA-EU ITA', ['eng', 'ita', 'spa']],
        ['Movie 2023 1080p Subs ENG-CA ITA', ['eng', 'ita']],
        ['Movie 2023 1080p Subs ENG-AU ITA', ['eng', 'ita']],
        ['Movie 2023 1080p Subs CHI-SG ITA', ['ita', 'zho']],
    ])('F2: %s: subtitles only', (release, subs) => {
        expect(read(release, {}, 'Movie')).toMatchObject({ named: [], subs });
    });
    test('F5: a lowercase two-letter word is no region', () => {
        expect(read('Movie 2023 1080p Spanish es Sub', {}, 'Movie')).toMatchObject({ named: ['spa'], subs: [] });
        expect(read('Movie 2023 1080p Spanish ES Sub', {}, 'Movie')).toMatchObject({ named: [], subs: ['spa'] });
    });
    test('F6: JP next to another language is Japanese', () => {
        expect(read('[G] Movie - 05 [ENG JP][Multi-Subs]', { flags: 'Multi Subs / 🇬🇧 / 🇯🇵' }, 'Movie')).toMatchObject({ named: ['eng', 'jpn'], subs: [] });
        expect(read('Movie 2023 1080p JP-ENG', {}, 'Movie').named).toEqual(['eng', 'jpn']);
        expect(read('Movie 2023 1080p Subs ENG JP ITA', {}, 'Movie')).toMatchObject({ named: [], subs: ['eng', 'ita', 'jpn'] });
    });
    test.each([['[JP-Raws] Movie - 05 [1080p]'], ['Movie.2023.1080p.WEB.x264-JP'], ['Movie.2023.JP.1080p.WEB'], ['Movie 2023 1080p eng jp']])('F6: JP elsewhere is not read: %s', (release) => {
        expect(read(release, {}, 'Movie').named).not.toContain('jpn');
    });
});

// The fourth review (findings R4-1, R4-3).
describe('review 4 R4-1: a region after a language is part of it, so a subtitle list goes on', () => {
    test('the Erai-raws list', () => {
        expect(read('[Erai-raws] Frieren - 05 [1080p][Multiple Subtitle][ENG][POR-BR][SPA-LA][SPA][ARA][FRE][GER][ITA][RUS]', { provider: 'NyaaSi' }, 'Frieren'))
            .toMatchObject({ named: [], subs: ['ara', 'deu', 'eng', 'fra', 'ita', 'por', 'rus', 'spa'], dub: false });
    });
    test.each([
        ['Movie 2023 1080p Subs SPA-LATAM ENG', ['eng', 'spa']],
        ['Movie 2023 1080p Subs SPA-419 ENG', ['eng', 'spa']],
        ['Movie 2023 1080p Subs POR-PT ENG', ['eng', 'por']],
        ['Movie 2023 1080p Subs ENG PT-BR SPA', ['eng', 'por', 'spa']],
        ['Movie 2023 1080p Subs Spanish (Latin America), Portuguese (Brazil), English', ['eng', 'por', 'spa']],
        ['Movie 2023 1080p ENG-US Subs', ['eng']],
        ['Movie 2023 1080p Subs CHI-TW SPA-MX ENG-UK ITA', ['eng', 'ita', 'spa', 'zho']],
    ])('%s: subtitles only', (release, subs) => {
        expect(read(release, {}, 'Movie')).toMatchObject({ named: [], subs });
    });
    test('codes read as subtitles only inside a list keep it going, and are no audio elsewhere', () => {
        expect(read('[Erai-raws] Frieren - 05 [1080p][Multiple Subtitle][ENG][DUT][NOB][FIN][TUR][SWE][ITA]', { provider: 'NyaaSi' }, 'Frieren'))
            .toMatchObject({ named: [], subs: ['eng', 'fin', 'ita', 'nld', 'nor', 'swe', 'tur'] });
        expect(read('Movie.2023.FIN.1080p.WEB', {}, 'Movie')).toMatchObject({ named: [], subs: [] });
    });
    test.each([
        ['Movie.2023.ITA.ES.Sub.1080p', ['ita']],
        ['Movie 2023 KOREAN ES SUB 1080p', ['kor']],
        ['Movie 2023 1080p ITA UK Sub', ['ita']],
        ['Movie 2023 HINDI CA Subs', ['hin']],
        ['Movie.2023.1080p.HINDI.SPAIN.SUB', ['hin']],
        ['Movie 2023 ENG PT Subs 1080p', ['eng']],
        ['Movie 2023 ENG BR Subs', ['eng']],
    ])('%s: a country that is no region of the language is another language\'s', (release, named) => {
        expect(read(release, {}, 'Movie')).toMatchObject({ named, subs: [] });
    });
    test('a region after an audio language changes nothing', () => {
        expect(read('Movie.2023.1080p.SPA-LA.ENG', {}, 'Movie')).toMatchObject({ named: ['eng', 'spa'], subs: [] });
    });
});

describe('review 4 R4-3: a dub word in its own language always names it', () => {
    test.each([
        ['Movie 2023 1080p ENG Dublado', ['eng', 'por']],
        ['Movie 2023 1080p Dublado ENG', ['eng', 'por']],
        ['Movie 2023 1080p ENG Doblado', ['eng', 'spa']],
    ])('%s', (release, named) => {
        expect(read(release, {}, 'Movie')).toMatchObject({ named, dub: true });
    });
});

// The third review (findings N1, N4, N5).
describe('review 3 N1: a dub word in a language of its own does not take the language before it', () => {
    test.each([
        ['Movie 2023 1080p Legendas ENG Dublado', ['por']],
        ['Movie 2023 1080p Sub ENG Doblado', ['spa']],
        ['Movie 2023 1080p Subtitulado ENG Doblaje', ['spa']],
        ['Movie 2023 1080p Legendado ENG Dublagem', ['por']],
    ])('%s: English subtitles, %p audio', (release, named) => {
        expect(read(release, {}, 'Movie')).toMatchObject({ named, subs: ['eng'], dub: true });
    });
    test('a bare Dub still takes it', () => {
        expect(read('Show S01E05 1080p Eng Sub Ita Dub', {}, 'Show')).toMatchObject({ named: ['ita'], subs: ['eng'] });
    });
});

describe('review 3 N4: the Japanese title of an anime release does not hide its English dub', () => {
    test('a Nyaa release, and fansub naming, with kana and Han in the name', () => {
        expect(read('Frieren (葬送のフリーレン) - S01E05 [1080p][Dub]', { provider: 'NyaaSi' }, 'Frieren')).toMatchObject({ named: ['eng'], dub: true });
        expect(read('[Group] Frieren (葬送のフリーレン) - 05 [1080p][Dub]', {}, 'Frieren')).toMatchObject({ named: ['eng'], dub: true });
        expect(read('[Group] 장송의 프리렌 Frieren - 05 [1080p][Dub]', {}, 'Frieren')).toMatchObject({ named: ['eng'], dub: true });
    });
    test('outside anime releases those scripts still name no language', () => {
        expect(read('葬送のフリーレン Frieren S01E05 1080p Dub', {}, 'Frieren')).toMatchObject({ named: [], dub: true });
    });
    test('Cyrillic in an anime release still does', () => {
        expect(read('Фрирен / Frieren - S01E05 [1080p][Dub]', { provider: 'NyaaSi' }, 'Frieren')).toMatchObject({ named: [], dub: true });
    });
});

describe('review 3 N5: letters of no script are no other script', () => {
    test.each([['Hawaiʻi 2023 1080p Dub'], ['Taʼu 2023 1080p Dub'], ['Movie µ 2023 1080p Dub']])('%s', (release) => {
        expect(read(release, {}, 'Movie')).toMatchObject({ named: ['eng'], dub: true });
    });
});

describe('review 2 H: the end of a long description is still read', () => {
    const files = Array.from({ length: 80 }, (_, i) => `Show.S01E${String(i + 1).padStart(2, '0')}.1080p.WEB.H264-GRP.mkv`).join('\n');
    test('a flag line after a long file list', () => {
        expect(read(`Show S01 1080p WEB\n${files}`, { flags: '🇮🇹' }, 'Show').named).toEqual(['ita']);
    });
    test('an anime tracker named after a long file list', () => {
        expect(parseReleaseAudio(torrentio(`Show S01 1080p\n${files}`, { provider: 'NyaaSi' }), 'Show').anime).toBe(true);
    });
});
