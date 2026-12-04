// What a release name says about the copy itself (resolution, source, HDR
// kind, codec, group) and a clean human name for torrents no title was
// matched to. The Cache window's release line and unidentified rows.

const { parseReleaseInfo, cleanName, releaseLine } = require('../src/common/releaseInfo');
const { nameEvidence, resolveColour } = require('../src/common/colourKind');

// The release line's colour part, as the Cache window builds it: from the
// resolved answer (here, with nothing remembered, the name's).
const lineOf = (name, remembered) => releaseLine(parseReleaseInfo(name), resolveColour({ remembered, text: name }));
const labelOf = (name) => {
    const colour = lineOf(name).find((part) => /DV|Dolby|HDR|HLG/.test(part.text));
    return colour ? colour.text : null;
};

describe('parseReleaseInfo', () => {
    const cases = [
        ['Severance.S02E03.Who.Is.Alive.2160p.ATVP.WEB-DL.DDP5.1.DV.HDR.H.265-FLUX.mkv',
            { resolution: '2160p', source: 'WEB-DL', service: 'ATVP', hdr: ['DV', 'HDR'], codec: 'H.265', group: 'FLUX' }],
        ['Severance.S02E03.1080p.WEB.H264-SuccessfulCrab.mkv',
            { resolution: '1080p', source: 'WEB', service: null, hdr: [], codec: 'H.264', group: 'SuccessfulCrab' }],
        ['Severance.S02.1080p.ATVP.WEB-DL.DDP5.1.H.264-NTb',
            { resolution: '1080p', source: 'WEB-DL', service: 'ATVP', hdr: [], codec: 'H.264', group: 'NTb' }],
        ['Severance (2022) Season 1 S01 (1080p ATVP WEB-DL x265 HEVC 10bit EAC3 Atmos 5.1 Ghost)',
            { resolution: '1080p', source: 'WEB-DL', service: 'ATVP', hdr: [], codec: 'H.265', group: 'Ghost' }],
        ['Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC.TrueHD.7.1.Atmos-FGT',
            { resolution: '2160p', source: 'BluRay REMUX', service: null, hdr: ['DV', 'HDR10'], codec: 'H.265', group: 'FGT' }],
        ['Oppenheimer.2023.1080p.BluRay.x264-SPARKS.mkv',
            { resolution: '1080p', source: 'BluRay', service: null, hdr: [], codec: 'H.264', group: 'SPARKS' }],
        ['The.Bear.S03E01.Tomorrow.720p.HDTV.x264-SYNCOPY[TGx]',
            { resolution: '720p', source: 'HDTV', service: null, hdr: [], codec: 'H.264', group: 'SYNCOPY' }],
        ['[SubsPlease] Frieren - 12 (1080p) [ABCD1234].mkv',
            { resolution: '1080p', source: null, service: null, hdr: [], codec: null, group: 'SubsPlease' }],
        ['www.Torrenting.com - Some.Indie.Thing.2019.WEBRip.x264-ION10',
            { resolution: null, source: 'WEBRip', service: null, hdr: [], codec: 'H.264', group: 'ION10' }],
        ['Download 3f9a1c2b',
            { resolution: null, source: null, service: null, hdr: [], codec: null, group: null }],
        ['Shogun.2024.S01E05.HDR10+.2160p.DSNP.WEB-DL.DDP5.1.Atmos.H.265-NTb.mkv',
            { resolution: '2160p', source: 'WEB-DL', service: 'DSNP', hdr: ['HDR10+'], codec: 'H.265', group: 'NTb' }],
        ['The Gentlemen (2024) (Season 1) (S01E01-E08) (1080p NF WEB-DL HDR-DV x265 HEVC) (Audio English-MULTiSubs) (elladajarek)',
            { resolution: '1080p', source: 'WEB-DL', service: 'NF', hdr: ['DV', 'HDR'], codec: 'H.265', group: 'elladajarek' }],
        ['Lanterns.S01E06.Bad.Optics.2160p.WEB-DL.DV.H.265-MeM.GP.mkv',
            { resolution: '2160p', source: 'WEB-DL', service: null, hdr: ['DV'], codec: 'H.265', group: 'MeM.GP' }],
        ['Some.Show.S01E01.4K.WEBRip.AV1.Opus-Group',
            { resolution: '2160p', source: 'WEBRip', service: null, hdr: [], codec: 'AV1', group: 'Group' }],
    ];
    // The HDR column is the one colour parser's (common/colourKind), asserted
    // over the same names; parseReleaseInfo no longer reads colour itself.
    const SHORT = { dv: 'DV', hdr10plus: 'HDR10+', hdr10: 'HDR10', hlg: 'HLG', hdr: 'HDR' };
    cases.forEach(([name, expected]) => {
        test(name, () => {
            const { hdr, ...packaging } = expected;
            const info = parseReleaseInfo(name);
            expect({
                resolution: info.resolution,
                source: info.source,
                service: info.service,
                codec: info.codec,
                group: info.group,
            }).toEqual(packaging);
            expect(nameEvidence(name).formats.map((kind) => SHORT[kind])).toEqual(hdr);
        });
    });

    test('a "-DL" or "-Rip" tail is the source, never a group', () => {
        expect(parseReleaseInfo('Movie.2020.1080p.WEB-DL').group).toBeNull();
        expect(parseReleaseInfo('Movie.2020.720p.BD-Rip').group).toBeNull();
    });

    test('a two-letter word before the extension is not mistaken for a group', () => {
        expect(parseReleaseInfo('Some Home Movie.mp4').group).toBeNull();
    });
});

describe('the HDR label', () => {
    test('Dolby Vision alone is spelled out', () => {
        expect(labelOf('X.2160p.DV.mkv')).toBe('Dolby Vision');
        expect(labelOf('X.2160p.DoVi.mkv')).toBe('Dolby Vision');
        expect(labelOf('X.2160p.Dolby.Vision.mkv')).toBe('Dolby Vision');
    });
    test('Dolby Vision with an HDR10 fallback names both, DV first', () => {
        expect(labelOf('X.2160p.HDR10.DV.mkv')).toBe('DV / HDR10');
    });
    test('HDR10+ is told apart from HDR10', () => {
        expect(labelOf('X.2160p.HDR10+.mkv')).toBe('HDR10+');
        expect(labelOf('X.2160p.HDR10Plus.mkv')).toBe('HDR10+');
        expect(labelOf('X.2160p.HDR10P.mkv')).toBe('HDR10+');
        expect(labelOf('X.2160p.HDR10.mkv')).toBe('HDR10');
    });
    test('HLG is named', () => {
        expect(labelOf('X.2160p.HLG.mkv')).toBe('HLG');
    });
    test('no HDR is no label', () => {
        expect(labelOf('X.1080p.mkv')).toBeNull();
    });
    test('a remembered (measured) answer is what the line says, whatever the name claims', () => {
        const line = lineOf('X.2160p.UHD.BluRay.REMUX.mkv', { kind: 'dv', dvProfile: 7, source: 'measured', at: 1 });
        expect(line.map((part) => part.text)).toContain('Dolby Vision');
        const sdr = lineOf('X.2160p.DV.x265.mkv', { kind: 'sdr', source: 'measured', at: 1 });
        expect(sdr.map((part) => part.text)).toEqual(['2160p', 'H.265']);
    });
});

describe('releaseLine', () => {
    test('resolution first (emphasised), then service + source, HDR kind, codec only when useful, group', () => {
        expect(lineOf('Severance.S02E03.Who.Is.Alive.2160p.ATVP.WEB-DL.DDP5.1.DV.HDR.H.265-FLUX.mkv')).toEqual([
            { text: '2160p', strong: true },
            { text: 'ATVP WEB-DL' },
            { text: 'DV / HDR' },
            { text: 'FLUX' },
        ]);
    });
    test('the codec shows when it is what tells two copies apart (no HDR, no source)', () => {
        expect(lineOf('Severance.S02E03.1080p.WEB.H264-SuccessfulCrab.mkv')).toEqual([
            { text: '1080p', strong: true },
            { text: 'WEB' },
            { text: 'H.264' },
            { text: 'SuccessfulCrab' },
        ]);
    });
    test('nothing known is an empty line', () => {
        expect(lineOf('Download 3f9a1c2b')).toEqual([]);
    });
});

describe('cleanName', () => {
    test('a site prefix is dropped and dots become spaces', () => {
        expect(cleanName('www.Torrenting.com - Some.Indie.Thing.2019.WEBRip.x264-ION10.mp4')).toEqual({
            title: 'Some Indie Thing', year: '2019', season: null, episode: null,
        });
    });
    test('a leading [group] is dropped and an absolute episode number is read', () => {
        expect(cleanName('[SubsPlease] Sousou no Frieren - 12 (1080p) [5E0A1C2B].mkv')).toEqual({
            title: 'Sousou no Frieren', year: null, season: null, episode: 12,
        });
    });
    test('a scene episode keeps its season and episode', () => {
        expect(cleanName('The.Bear.S03E01.Tomorrow.720p.HDTV.x264-SYNCOPY[TGx]')).toEqual({
            title: 'The Bear', year: null, season: 3, episode: 1,
        });
    });
    test('a bracketed site prefix is dropped too', () => {
        expect(cleanName('[ www.Speed.cd ] - Oppenheimer.2023.1080p.BluRay.x264-SPARKS').title).toBe('Oppenheimer');
    });
    test('a name with nothing to clean stays itself', () => {
        expect(cleanName('Download 3f9a1c2b')).toEqual({ title: 'Download 3f9a1c2b', year: null, season: null, episode: null });
    });
});
