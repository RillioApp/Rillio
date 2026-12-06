// The one answer to "what colour format is this stream" (common/colourKind):
// the release-name parser over real-world spellings, its false-positive
// guards, and the resolver's evidence order (measured > probed > named >
// unknown) over missing, partial and old-shape store records.

const { nameEvidence, streamText, resolveColour, colourLabel, colourKey, streamTrackers } = require('../src/common/colourKind');

describe('a stream\'s own trackers, for its probe', () => {
    it('keeps the tracker sources, drops dht entries and the prefix', () => {
        const stream = { infoHash: 'a'.repeat(40), announce: ['tracker:udp://tracker.example:1337/announce', 'dht:' + 'a'.repeat(40), 'udp://bare.example:80'] };
        expect(streamTrackers(stream)).toEqual(['udp://tracker.example:1337/announce', 'udp://bare.example:80']);
    });

    it('a stream without sources has none', () => {
        expect(streamTrackers({ infoHash: 'a'.repeat(40) })).toEqual([]);
        expect(streamTrackers(null)).toEqual([]);
        expect(streamTrackers({ announce: [42, null] })).toEqual([]);
    });
});

const kindOf = (text) => nameEvidence(text).kind;

describe('nameEvidence: real-world spellings', () => {
    const table = [
        // The measured misses of 0.1.52 (both parsers or the picker missed these).
        ['Movie.2024.2160p.BluRay.Dolby.Vision.x265-GRP', 'dv'],
        ['Movie 2024 2160p BluRay Dolby Vision x265-GRP', 'dv'],
        ['Movie.2024.2160p.WEB-DL.HDR10Plus.H.265-GRP', 'hdr10plus'],
        ['Movie.2024.2160p.WEB-DL.HDR10P.H.265-GRP', 'hdr10plus'],
        ['Movie.2024.2160p.WEB-DL.HLG.H.265-GRP', 'hlg'],
        ['Show.S01E01.2160p.iP.WEB-DL.HLG10.HEVC-GRP', 'hlg'],
        // The ones that already worked keep working.
        ['Show.S01E01.2160p.WEB-DL.DV.HDR.H.265-GRP', 'dv'],
        ['Movie.2024.2160p.UHD.BluRay.HDR10.x265-GRP', 'hdr10'],
        ['Movie.2024.2160p.WEB-DL.HDR10+.H.265-GRP', 'hdr10plus'],
        ['Movie.2024.2160p.BluRay.DoVi.x265-GRP', 'dv'],
        ['The Gentlemen (2024) (1080p NF WEB-DL HDR-DV x265 HEVC) (elladajarek)', 'dv'],
        ['Shogun.2024.S01E05.HDR10+.2160p.DSNP.WEB-DL.DDP5.1.Atmos.H.265-NTb.mkv', 'hdr10plus'],
        ['Movie_2024_2160p_HDR_x265', 'hdr'],
        ['Movie.2024.2160p.PQ.x265-GRP', 'hdr'],
        // Torrentio's binge group spells its quality words with pipes.
        ['torrentio|4k|DV|HDR10', 'dv'],
        ['torrentio|4k|HDR10+', 'hdr10plus'],
        // Explicit SDR is positive evidence of SDR.
        ['Movie.2024.2160p.WEB-DL.SDR.H.265-GRP', 'sdr'],
    ];
    test.each(table)('%s -> %s', (name, kind) => {
        expect(kindOf(name)).toBe(kind);
    });

    test('a DV release names its HDR10 base layer too, DV first', () => {
        expect(nameEvidence('Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC-FGT').formats).toEqual(['dv', 'hdr10']);
        expect(nameEvidence('X.2160p.HDR10.DV.mkv').formats).toEqual(['dv', 'hdr10']);
    });

    test('a precise HDR10 / HDR10+ drops a generic HDR word beside it', () => {
        expect(nameEvidence('X.2160p.HDR.HDR10+.mkv').formats).toEqual(['hdr10plus']);
    });
});

describe('nameEvidence: never a guess', () => {
    test.each([
        ['Movie.2024.2160p.UHD.BluRay.REMUX.HEVC.TrueHD.7.1-GRP'],
        ['Movie.2024.2160p.UHD.BluRay.x265.10bit.BT2020-GRP'],
        ['Movie.2024.2160p.WEB-DL.DDP5.1.H.265-GRP'],
        ['Movie.2024.1080p.BluRay.x264-GRP'],
    ])('%s says nothing (unknown, not SDR)', (name) => {
        expect(kindOf(name)).toBeNull();
    });

    test('HDR and SDR named together contradict: no evidence either way', () => {
        expect(kindOf('Movie.2024.2160p.HDR.SDR.Pack-GRP')).toBeNull();
    });
});

describe('nameEvidence: false-positive guards', () => {
    test.each([
        ['Movie.2004.DVDRip.XviD-GRP'],
        ['Movie.2004.DVD9-GRP'],
        ['Movie.2010.720p.HDRip.x264-GRP'],
        ['Movie.2010.720p.HDTV.x264-GRP'],
        ['Movie.2010.1080p.HD.x264-GRP'],
        ['The.Adventures.of.Dvorak.2019.1080p-GRP'],
        ['Hdrive.2019.1080p-GRP'],
        ['Pqueno.2019.1080p-GRP'],
    ])('%s is not HDR', (name) => {
        expect(kindOf(name)).toBeNull();
    });
});

describe('streamText reads every field an addon gives', () => {
    test('name, description, legacy title, filename and binge group', () => {
        const text = streamText({
            name: 'Torrentio\n4k',
            description: 'Movie 2024 2160p',
            title: 'legacy title',
            behaviorHints: { filename: 'Movie.2024.2160p.Dolby.Vision.mkv', bingeGroup: 'torrentio|4k|DV' },
        });
        expect(text).toContain('Dolby.Vision');
        expect(text).toContain('torrentio|4k|DV');
        expect(text).toContain('legacy title');
    });
    test('the format named only in the filename hint is found', () => {
        const stream = { name: 'Torrentio\n4k', description: 'Movie 2024', behaviorHints: { filename: 'Movie.2024.2160p.HLG.mkv' } };
        expect(resolveColour({ text: streamText(stream) }).kind).toBe('hlg');
    });
    test('missing or malformed hints are no text, not a crash', () => {
        expect(streamText({ name: 'A', behaviorHints: null })).toBe('A');
        expect(streamText(null)).toBe('');
    });
});

describe('resolveColour: the evidence order', () => {
    test('measured beats the name', () => {
        const answer = resolveColour({ remembered: { kind: 'sdr', source: 'measured', at: 1 }, text: 'X.2160p.DV.mkv' });
        expect(answer).toMatchObject({ kind: 'sdr', source: 'measured', hdr: false });
    });
    test('probed beats the name', () => {
        const answer = resolveColour({ remembered: { kind: 'hdr10', source: 'probed', at: 1 }, text: 'X.2160p.REMUX.mkv' });
        expect(answer).toMatchObject({ kind: 'hdr10', source: 'probed', hdr: true });
    });
    test('a measured DV keeps its profile', () => {
        expect(resolveColour({ remembered: { kind: 'dv', dvProfile: 8, source: 'measured' }, text: '' }).dvProfile).toBe(8);
    });
    test('the name when nothing is remembered', () => {
        expect(resolveColour({ remembered: undefined, text: 'X.HDR10.mkv' })).toMatchObject({ kind: 'hdr10', source: 'named', hdr: true });
    });
    test('nothing at all is unknown: hdr null, not false', () => {
        expect(resolveColour({ remembered: null, text: 'X.2160p.REMUX.mkv' })).toEqual({
            kind: null, formats: [], dvProfile: null, source: 'none', hdr: null,
        });
    });
    test('a partial or old-shape record is ignored, the name stands', () => {
        const spy = jest.spyOn(console, 'error').mockImplementation(() => {});
        expect(resolveColour({ remembered: { kind: 'hdr10' }, text: 'X.DV.mkv' }).source).toBe('named');
        expect(resolveColour({ remembered: { kind: 'HDR', source: 'measured' }, text: '' }).source).toBe('none');
        expect(resolveColour({ remembered: 'hdr10', text: '' }).source).toBe('none');
        expect(resolveColour({ remembered: { kind: 'dv', source: 'measured', dvProfile: 'eight' }, text: '' }).source).toBe('none');
        expect(spy).toHaveBeenCalled();
        spy.mockRestore();
    });
});

describe('colourLabel', () => {
    test('labels read as before', () => {
        expect(colourLabel(resolveColour({ text: 'X.2160p.DV.mkv' }))).toBe('Dolby Vision');
        expect(colourLabel(resolveColour({ text: 'X.2160p.HDR10.DV.mkv' }))).toBe('DV / HDR10');
        expect(colourLabel(resolveColour({ text: 'X.2160p.HDR10Plus.mkv' }))).toBe('HDR10+');
        expect(colourLabel(resolveColour({ text: 'X.2160p.HLG.mkv' }))).toBe('HLG');
    });
    test('SDR and unknown have no label', () => {
        expect(colourLabel(resolveColour({ text: 'X.1080p.SDR.mkv' }))).toBeNull();
        expect(colourLabel(resolveColour({ text: 'X.1080p.mkv' }))).toBeNull();
    });
    test('a measured answer labels what was measured, not what the name claimed', () => {
        expect(colourLabel(resolveColour({ remembered: { kind: 'hdr10', source: 'measured' }, text: 'X.DV.mkv' }))).toBe('HDR10');
    });
});

describe('colourKey', () => {
    const IH = 'A'.repeat(40);
    test('infohash (lowercased) and file index', () => {
        expect(colourKey({ infoHash: IH, fileIdx: 3 })).toBe(`${'a'.repeat(40)}/3`);
    });
    test('a torrent stream with no file index is the -1 alias the player opens', () => {
        expect(colourKey({ infoHash: IH })).toBe(`${'a'.repeat(40)}/-1`);
    });
    test('a direct url stream has no key', () => {
        expect(colourKey({ url: 'https://example.com/a.mkv' })).toBeNull();
        expect(colourKey({ infoHash: 'not-a-hash' })).toBeNull();
    });
});
