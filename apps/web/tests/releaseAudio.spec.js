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

    test('a three-letter code in lowercase is prose, not a tag', () => {
        expect(read('pelicula por la ita del 2023 1080p').named).toEqual([]);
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
        expect(read('Movie (2023) Hindi Dubbed 1080p WEB-DL x264 ESub')).toMatchObject({ named: ['hin'], dub: true, subs: ['eng'] });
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
