// The stream picker's tiers and Auto preset, fed by the one colour answer.
// STREAM_QUALITY_MODULE lets the failing-first run point this same spec at
// the 0.1.52 parser (transpiled from git) to show what it got wrong.

const modulePath = process.env.STREAM_QUALITY_MODULE || '../src/routes/MetaDetails/StreamsList/streamQuality';
const { parseStream, curateStreams, recommendStream, probeCandidates, PROBES_PER_TITLE } = require(modulePath);

const GB = 1073741824;
let seq = 0;
const torrent = (description, over = {}) => {
    seq += 1;
    return {
        name: 'Torrentio',
        description: `${description}\n💾 ${over.gb ?? 10} GB 👤 ${over.seeders ?? 10}`,
        infoHash: (seq.toString(16).padStart(2, '0')).repeat(20),
        fileIdx: 0,
        ...over.stream,
    };
};
const tierOf = (curated, stream) => {
    const pick = curated.picks.find((p) => p.candidates.some((c) => c.stream === stream));
    return pick ? pick.label : null;
};
const HDR_SCREEN = { hdr: true, resolutionHeight: 2160 };
const SDR_SCREEN = { hdr: false, resolutionHeight: 2160 };

describe('the misses of 0.1.52 land in the HDR tier', () => {
    test.each([
        ['Movie.2024.2160p.BluRay.Dolby.Vision.x265-GRP'],
        ['Movie.2024.2160p.WEB-DL.HLG.H.265-GRP'],
        ['Show.S01E01.2160p.iP.WEB-DL.HLG10.HEVC-GRP'],
        ['Movie.2024.2160p.WEB-DL.HDR10Plus.H.265-GRP'],
        ['Movie.2024.2160p.WEB-DL.HDR10P.H.265-GRP'],
    ])('%s', (name) => {
        expect(parseStream({ name: 'Torrentio\n4k', description: name }).hdr).toBe(true);
    });

    test('a format named only in behaviorHints.filename counts', () => {
        const stream = { name: 'Torrentio\n4k', description: 'Movie 2024', behaviorHints: { filename: 'Movie.2024.2160p.DoVi.mkv' } };
        expect(parseStream(stream).hdr).toBe(true);
    });
});

describe('unknown is not SDR', () => {
    test('an untagged UHD remux is unknown (null), a tagged SDR one is false', () => {
        expect(parseStream({ description: 'Movie.2024.2160p.UHD.BluRay.REMUX.HEVC-GRP' }).hdr).toBeNull();
        expect(parseStream({ description: 'Movie.2024.2160p.WEB-DL.SDR.H.265-GRP' }).hdr).toBe(false);
    });
    test('unknown fills the plain tier (its label claims a resolution only)', () => {
        const remux = torrent('Movie.2024.2160p.UHD.BluRay.REMUX.HEVC-GRP');
        expect(tierOf(curateStreams([remux], 'eng'), remux)).toBe('4K');
    });
});

describe('remembered evidence re-tiers a stream', () => {
    test('a probed HDR10 remux moves to 4K HDR and Auto takes it on an HDR screen', () => {
        const remux = torrent('Movie.2024.2160p.UHD.BluRay.REMUX.HEVC-GRP', { gb: 60 });
        const web = torrent('Movie.2024.2160p.WEB-DL.H.265-GRP', { gb: 15 });
        const before = curateStreams([remux, web], 'eng');
        expect(tierOf(before, remux)).toBe('4K');
        const colourOf = (stream) => (stream === remux ? { kind: 'hdr10', source: 'probed', at: 1 } : undefined);
        const after = curateStreams([remux, web], 'eng', colourOf);
        expect(tierOf(after, remux)).toBe('4K HDR');
        expect(recommendStream(after, 'auto', HDR_SCREEN, 'eng').entry.stream).toBe(remux);
    });
    test('a measured SDR beats a name that claims DV', () => {
        const liar = torrent('Movie.2024.2160p.WEB-DL.DV.H.265-GRP');
        const colourOf = () => ({ kind: 'sdr', source: 'measured', at: 1 });
        expect(tierOf(curateStreams([liar], 'eng', colourOf), liar)).toBe('4K');
    });
});

describe('Auto and unknown', () => {
    test('an HDR screen prefers a known HDR stream over a bigger unknown one', () => {
        const unknown = torrent('Movie.2024.2160p.UHD.BluRay.REMUX.HEVC-GRP', { gb: 60 });
        const hdr = torrent('Movie.2024.2160p.WEB-DL.HDR10.H.265-GRP', { gb: 15 });
        const curated = curateStreams([unknown, hdr], 'eng');
        expect(recommendStream(curated, 'auto', HDR_SCREEN, 'eng').entry.stream).toBe(hdr);
    });
    test('an SDR screen takes an unknown stream at its resolution', () => {
        const unknown = torrent('Movie.2024.2160p.UHD.BluRay.REMUX.HEVC-GRP', { gb: 60 });
        const hdr = torrent('Movie.2024.2160p.WEB-DL.HDR10.H.265-GRP', { gb: 15 });
        const curated = curateStreams([unknown, hdr], 'eng');
        expect(recommendStream(curated, 'auto', SDR_SCREEN, 'eng').entry.stream).toBe(unknown);
    });
});

describe('probeCandidates: only what can change a decision', () => {
    test('unknown plain-tier heads and Auto pick; never named, never direct urls', () => {
        const unknown4k = torrent('Movie.2024.2160p.UHD.BluRay.REMUX.HEVC-GRP', { gb: 60 });
        const unknown4kSmall = torrent('Movie.2024.2160p.WEB-DL.H.265-GRP', { gb: 12 });
        const unknown1080 = torrent('Movie.2024.1080p.BluRay.x264-GRP', { gb: 8 });
        const named = torrent('Movie.2024.2160p.WEB-DL.DV.H.265-GRP', { gb: 20 });
        const curated = curateStreams([unknown4k, unknown4kSmall, unknown1080, named], 'eng');
        const rec = recommendStream(curated, 'auto', HDR_SCREEN, 'eng');
        const out = probeCandidates(curated, rec, PROBES_PER_TITLE).map((e) => e.stream);
        expect(out).toEqual([unknown4k, unknown1080]);
        expect(out).not.toContain(named);
        // The tail of a tier is not a decision until it becomes the head.
        expect(out).not.toContain(unknown4kSmall);
    });
    test('a direct url head cannot be probed and is not stood in for by the next torrent', () => {
        const direct = { name: 'Debrid', description: 'Movie.2024.2160p.REMUX.mkv 💾 70 GB', url: 'https://example.com/a.mkv' };
        const torrentTail = torrent('Movie.2024.2160p.WEB-DL.H.265-GRP', { gb: 12 });
        const curated = curateStreams([direct, torrentTail], 'eng');
        expect(probeCandidates(curated, null, PROBES_PER_TITLE)).toEqual([]);
    });
    test('the limit holds', () => {
        const streams = [1, 2, 3].map((i) => torrent(`Movie.2024.2160p.REMUX.v${i}-GRP`, { gb: 60 - i }));
        const curated = curateStreams(streams, 'eng');
        expect(probeCandidates(curated, null, 0)).toEqual([]);
        expect(probeCandidates(curated, null, 1)).toHaveLength(1);
    });
    test('the per-title budget is one full set of plain-tier tiles (2 tiers x 2 passes)', () => {
        expect(PROBES_PER_TITLE).toBe(4);
    });
});

describe('continuity: the torrent being watched ranks first when acceptable', () => {
    const SDR_1080_SCREEN = { hdr: false, resolutionHeight: 1080 };
    // Episode 3 of season 1, watched from `infoHash`.
    const watching = (infoHash) => ({ infoHash, season: 1, episode: 3 });
    test('a season pack beats a bigger single-episode file in the same tier', () => {
        const pack = torrent('Show.S01.1080p.WEB-DL.H.264-GRP', { gb: 4 });
        const single = torrent('Show.S01E03.1080p.BluRay.x264-GRP', { gb: 9 });
        const curated = curateStreams([single, pack], 'eng', undefined, watching(pack.infoHash.toUpperCase()));
        const rec = recommendStream(curated, 'auto', SDR_1080_SCREEN, 'eng');
        expect(rec.entry.stream).toBe(pack);
        expect(curated.picks[0].entry.stream).toBe(pack);
    });
    test('it beats the screen-ideal tier too (no new swarm)', () => {
        const pack = torrent('Show.S01.1080p.WEB-DL.H.264-GRP', { gb: 4 });
        const ideal = torrent('Show.S01E03.2160p.WEB-DL.H.265-GRP', { gb: 14 });
        const curated = curateStreams([ideal, pack], 'eng', undefined, watching(pack.infoHash));
        expect(recommendStream(curated, 'auto', SDR_SCREEN, 'eng').entry.stream).toBe(pack);
        expect(recommendStream(curated, 'quality', SDR_SCREEN, 'eng').entry.stream).toBe(pack);
        expect(recommendStream(curated, 'speed', SDR_SCREEN, 'eng').entry.stream).toBe(pack);
    });
    test('but never outside the wanted language', () => {
        const pack = torrent('Show.S01.1080p.WEB-DL.H.264-GRP 🇮🇹', { gb: 4 });
        const english = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 3 });
        const curated = curateStreams([pack, english], 'eng', undefined, watching(pack.infoHash));
        expect(recommendStream(curated, 'auto', SDR_1080_SCREEN, 'eng').entry.stream).toBe(english);
    });
    test('without a watched torrent the ranking is unchanged', () => {
        const small = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 2 });
        const big = torrent('Show.S01E03.1080p.BluRay.x264-GRP', { gb: 9 });
        const curated = curateStreams([small, big], 'eng');
        expect(recommendStream(curated, 'auto', SDR_1080_SCREEN, 'eng').entry.stream).toBe(big);
    });
    test('a pack stream that does not name the file gets no bonus (the engine would guess, maybe another episode)', () => {
        const pack = torrent('Show.S01.1080p.WEB-DL.H.264-GRP', { gb: 4, stream: { fileIdx: undefined } });
        const single = torrent('Show.S01E03.1080p.BluRay.x264-GRP', { gb: 9 });
        const curated = curateStreams([single, pack], 'eng', undefined, watching(pack.infoHash));
        expect(recommendStream(curated, 'auto', SDR_1080_SCREEN, 'eng').entry.stream).toBe(single);
    });
    test('a filename that is this episode names the file; one that is another episode does not', () => {
        const named = torrent('Show.S01.1080p.WEB-DL.H.264-GRP', { gb: 4, stream: { fileIdx: undefined, behaviorHints: { filename: 'Show.S01E03.1080p.WEB-DL.mkv' } } });
        const single = torrent('Show.S01E03.1080p.BluRay.x264-GRP', { gb: 9 });
        expect(recommendStream(curateStreams([single, named], 'eng', undefined, watching(named.infoHash)), 'auto', SDR_1080_SCREEN, 'eng').entry.stream).toBe(named);
        const other = torrent('Show.S01.1080p.WEB-DL.H.264-GRP', { gb: 4, stream: { fileIdx: undefined, behaviorHints: { filename: 'Show.S01E05.1080p.WEB-DL.mkv' } } });
        expect(recommendStream(curateStreams([single, other], 'eng', undefined, watching(other.infoHash)), 'auto', SDR_1080_SCREEN, 'eng').entry.stream).toBe(single);
    });
});
