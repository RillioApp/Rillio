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

describe('the auto-pick preference: Best quality and Fastest start, one comparator', () => {
    const { presetForPreference } = require('../src/routes/MetaDetails/StreamsList/autoPick');
    const { onDeviceShare } = require(modulePath);
    const pick = (curated, preference, screen = SDR_SCREEN, onDevice) =>
        recommendStream(curated, presetForPreference(preference), screen, 'eng', onDevice).entry.stream;
    const watching = (infoHash) => ({ infoHash, season: 1, episode: 3 });

    test('the two modes disagree: quality takes the screen-fit 4K, speed the busier lighter 1080p', () => {
        const uhd = torrent('Show.S01E03.2160p.WEB-DL.H.265-GRP', { gb: 14, seeders: 12 });
        const fhd = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 3, seeders: 240 });
        const curated = curateStreams([uhd, fhd], 'eng');
        expect(pick(curated, 'quality')).toBe(uhd);
        expect(pick(curated, 'speed')).toBe(fhd);
    });

    // Golden: what 8103b0a's recommendStream (before this branch) chose for
    // each set, screen and preset, computed by running that commit's file
    // (.claude/journal-read/autopick-preference/golden-8103b0a.txt).
    describe('Auto and Quality choose exactly what 8103b0a chose', () => {
        const mk = (tag, desc, gb, seeders) => ({ tag, name: 'Torrentio', description: `${desc}\n💾 ${gb} GB 👤 ${seeders}`, infoHash: tag.charCodeAt(0).toString(16).repeat(20), fileIdx: 0 });
        const S = {
            A: mk('A', 'Movie.2024.2160p.WEB-DL.HDR10.H.265-GRP', 15, 40),
            B: mk('B', 'Movie.2024.2160p.UHD.BluRay.REMUX.HEVC-GRP', 60, 12),
            C: mk('C', 'Movie.2024.1080p.WEB-DL.H.264-GRP', 4, 300),
            D: mk('D', 'Movie.2024.1080p.BluRay.HDR10.x265-GRP', 8, 25),
            E: mk('E', 'Movie.2024.720p.WEB-DL.H.264-GRP', 1, 900),
            F: mk('F', 'Movie.2024.1080p.WEB-DL.H.264-GRP 🇮🇹', 6, 50),
        };
        const SCREENS = { SDR_4K: SDR_SCREEN, HDR_4K: HDR_SCREEN, SDR_1080: { hdr: false, resolutionHeight: 1080 }, NONE: null };
        const { autoPickStream } = require(modulePath);
        test.each([
            ['ABCDE', 'SDR_4K', 'auto', 'B', '4k-lang'],
            ['ABCDE', 'SDR_4K', 'quality', 'A', '4k-hdr-lang'],
            ['ABCDE', 'HDR_4K', 'auto', 'A', '4k-hdr-lang'],
            ['ABCDE', 'SDR_1080', 'auto', 'C', '1080-lang'],
            ['ABCDE', 'SDR_1080', 'quality', 'A', '4k-hdr-lang'],
            ['ABCDE', 'NONE', 'auto', 'A', '4k-hdr-lang'],
            ['BCE', 'SDR_4K', 'auto', 'B', '4k-lang'],
            ['BCE', 'HDR_4K', 'auto', 'B', '4k-lang'],
            ['BCE', 'SDR_1080', 'auto', 'C', '1080-lang'],
            ['BCE', 'SDR_1080', 'quality', 'B', '4k-lang'],
            ['CE', 'HDR_4K', 'auto', 'C', '1080-lang'],
            ['E', 'SDR_4K', 'auto', 'E', 'best'],
            ['E', 'NONE', 'quality', 'E', 'best'],
            ['AC', 'SDR_1080', 'auto', 'C', '1080-lang'],
            ['AC', 'SDR_1080', 'quality', 'A', '4k-hdr-lang'],
            ['DF', 'SDR_1080', 'auto', 'D', '1080-hdr-lang'],
            ['BDF', 'SDR_4K', 'auto', 'B', '4k-lang'],
            ['BDF', 'SDR_4K', 'quality', 'D', '1080-hdr-lang'],
            ['BDF', 'HDR_4K', 'auto', 'D', '1080-hdr-lang'],
            ['BDF', 'SDR_1080', 'auto', 'D', '1080-hdr-lang'],
            ['BDF', 'NONE', 'auto', 'D', '1080-hdr-lang'],
        ])('%s on %s with %s plays %s (%s)', (set, screenName, preset, tag, tierKey) => {
            const streams = [...set].map((k) => S[k]);
            const rec = recommendStream(curateStreams(streams, 'eng'), preset, SCREENS[screenName], 'eng');
            expect([rec.entry.stream.tag, rec.tierKey]).toEqual([tag, tierKey]);
            if (preset === presetForPreference('quality')) {
                const auto = autoPickStream({ streams, lang: 'eng', preset, screen: SCREENS[screenName] });
                expect(auto.entry.stream.tag).toBe(tag);
            }
        });
    });

    test('speed: zero seeders is a class of its own, below every live swarm and an unknown count', () => {
        const dead = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 0.5, seeders: 0 });
        const eight = torrent('Show.S01E03.1080p.BluRay.x264-GRP', { gb: 2, seeders: 8 });
        expect(pick(curateStreams([dead, eight], 'eng'), 'speed')).toBe(eight);
        const unknown = { name: 'Other', description: 'Show.S01E03.1080p.WEB-DL.H.264-GRP 💾 3 GB', infoHash: 'cd'.repeat(20), fileIdx: 0 };
        expect(pick(curateStreams([dead, unknown], 'eng'), 'speed')).toBe(unknown);
    });

    test('speed: an order of magnitude more seeders beats a lighter file', () => {
        const lonely = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 1, seeders: 5 });
        const busy = torrent('Show.S01E03.1080p.BluRay.x264-GRP', { gb: 4, seeders: 80 });
        expect(pick(curateStreams([lonely, busy], 'eng'), 'speed')).toBe(busy);
    });

    test('speed: within one magnitude the lighter file wins over a few more seeders', () => {
        const remux = torrent('Show.S01E03.2160p.REMUX.HEVC-GRP', { gb: 60, seeders: 500 });
        const web = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 2, seeders: 400 });
        const curated = curateStreams([remux, web], 'eng');
        expect(pick(curated, 'speed')).toBe(web);
        expect(pick(curated, 'quality')).toBe(remux);
    });

    test('speed: the raw seeder count breaks a tie of magnitude and size', () => {
        const a = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRPA', { gb: 2, seeders: 30 });
        const b = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRPB', { gb: 2, seeders: 60 });
        expect(pick(curateStreams([a, b], 'eng'), 'speed')).toBe(b);
    });

    test('speed: an unknown seeder count ranks after any known swarm', () => {
        const unknown = { name: 'Other', description: 'Show.S01E03.1080p.WEB-DL.H.264-GRP 💾 1 GB', infoHash: 'ab'.repeat(20), fileIdx: 0 };
        const known = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 3, seeders: 1 });
        expect(pick(curateStreams([unknown, known], 'eng'), 'speed')).toBe(known);
    });

    test('speed: a COMPLETE file on this device beats any swarm', () => {
        const complete = torrent('Show.S01E03.720p.WEB-DL.H.264-GRP', { gb: 1, seeders: 0 });
        const swarm = torrent('Show.S01E03.1080p.BluRay.x264-GRP', { gb: 2, seeders: 900 });
        const curated = curateStreams([complete, swarm], 'eng');
        const onDevice = onDeviceShare([{ infoHash: complete.infoHash.toUpperCase(), fileIdx: 0, downloaded: 100, total: 100 }]);
        expect(pick(curated, 'speed', SDR_SCREEN, onDevice)).toBe(complete);
        expect(pick(curated, 'speed', SDR_SCREEN, onDeviceShare([]))).toBe(swarm);
        // Best quality does not read the device: the 1080p tier, as always.
        const fhdScreen = { hdr: false, resolutionHeight: 1080 };
        expect(pick(curated, 'quality', fhdScreen, onDevice)).toBe(swarm);
    });

    test('speed: a partial file never beats a swarm; it only breaks a tie after the seeders', () => {
        const crumb = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 2, seeders: 0 });
        const swarm = torrent('Show.S01E03.1080p.BluRay.x264-GRP', { gb: 2, seeders: 2000 });
        const onCrumb = onDeviceShare([{ infoHash: crumb.infoHash, fileIdx: 0, downloaded: 1, total: 2 * 1073741824 }]);
        expect(pick(curateStreams([crumb, swarm], 'eng'), 'speed', SDR_SCREEN, onCrumb)).toBe(swarm);
        // Same magnitude, size and seeders: the one with more bytes here wins.
        const a = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRPA', { gb: 2, seeders: 40 });
        const b = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRPB', { gb: 2, seeders: 40 });
        const onB = onDeviceShare([{ infoHash: b.infoHash, fileIdx: 0, downloaded: 30, total: 100 }]);
        expect(pick(curateStreams([a, b], 'eng'), 'speed', SDR_SCREEN, onB)).toBe(b);
    });

    test('continuity leads both modes, ahead of bytes on device and of any swarm', () => {
        const pack = torrent('Show.S01.1080p.WEB-DL.H.264-GRP', { gb: 40, seeders: 3 });
        const cached = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 1, seeders: 5 });
        const busy = torrent('Show.S01E03.2160p.WEB-DL.H.265-GRP', { gb: 2, seeders: 2000 });
        const curated = curateStreams([pack, cached, busy], 'eng', undefined, watching(pack.infoHash));
        const onDevice = onDeviceShare([{ infoHash: cached.infoHash, fileIdx: 0, downloaded: 100, total: 100 }]);
        expect(pick(curated, 'quality', SDR_SCREEN, onDevice)).toBe(pack);
        expect(pick(curated, 'speed', SDR_SCREEN, onDevice)).toBe(pack);
    });

    test('speed stays inside the wanted language', () => {
        const italian = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP 🇮🇹', { gb: 1, seeders: 3000 });
        const english = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 3, seeders: 20 });
        expect(pick(curateStreams([italian, english], 'eng'), 'speed')).toBe(english);
    });

    test('a stream outside the tiers can be the fastest (its own tile), never the best quality', () => {
        const sd = torrent('Show.S01E03.480p.WEB-DL.x264-GRP', { gb: 0.3, seeders: 300 });
        const fhd = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 3, seeders: 250 });
        const curated = curateStreams([sd, fhd], 'eng');
        const fast = recommendStream(curated, presetForPreference('speed'), SDR_SCREEN, 'eng');
        expect(fast.entry.stream).toBe(sd);
        expect(fast.pickIndex).toBe(-1);
        expect(fast.candidates.map((c) => c.stream)).toEqual([sd, fhd]);
        expect(pick(curated, 'quality')).toBe(fhd);
    });

    test('a direct link needs no swarm: Fastest start takes it over a 500-seeder torrent, Best quality does not', () => {
        const direct = { name: 'Debrid', description: 'Show.S01E03.1080p.WEB-DL.H.264-GRP 💾 3 GB', url: 'https://debrid.example/dl/abc.mkv' };
        const torrent500 = torrent('Show.S01E03.2160p.WEB-DL.H.265-GRP', { gb: 12, seeders: 500 });
        const curated = curateStreams([torrent500, direct], 'eng');
        expect(pick(curated, 'speed')).toBe(direct);
        expect(pick(curated, 'quality')).toBe(torrent500);
    });

    test('a complete file on this device beats a direct link, even when its torrent has 0 seeders', () => {
        const local = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 2, seeders: 0 });
        const direct = { name: 'Debrid', description: 'Show.S01E03.1080p.WEB-DL.H.264-GRP 💾 3 GB', url: 'https://debrid.example/dl/abc.mkv' };
        const curated = curateStreams([direct, local], 'eng');
        const complete = onDeviceShare([{ infoHash: local.infoHash, fileIdx: 0, downloaded: 100, total: 100 }]);
        expect(pick(curated, 'speed', SDR_SCREEN, complete)).toBe(local);
        // Only complete: half of it here leaves the direct link ahead.
        const half = onDeviceShare([{ infoHash: local.infoHash, fileIdx: 0, downloaded: 50, total: 100 }]);
        expect(pick(curated, 'speed', SDR_SCREEN, half)).toBe(direct);
    });

    test('a direct link still ranks after the torrent being watched', () => {
        const pack = torrent('Show.S01.1080p.WEB-DL.H.264-GRP', { gb: 40, seeders: 3 });
        const direct = { name: 'Debrid', description: 'Show.S01E03.1080p.WEB-DL.H.264-GRP 💾 3 GB', url: 'https://debrid.example/dl/abc.mkv' };
        const curated = curateStreams([direct, pack], 'eng', undefined, watching(pack.infoHash));
        expect(pick(curated, 'speed')).toBe(pack);
        expect(pick(curated, 'quality')).toBe(pack);
    });

    test('YouTube and external-player streams are not direct links: they never outrank a swarm', () => {
        const youtube = { name: 'Trailers', description: 'Show.S01E03.1080p', ytId: 'dQw4w9WgXcQ' };
        const external = { name: 'Web', description: 'Show.S01E03.1080p', externalUrl: 'https://example.com/watch/s01e03' };
        const notHttp = { name: 'Odd', description: 'Show.S01E03.1080p', url: 'magnet:?xt=urn:btih:' + 'ab'.repeat(20) };
        const lonely = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 9, seeders: 1 });
        const curated = curateStreams([youtube, external, notHttp, lonely], 'eng');
        const fast = recommendStream(curated, presetForPreference('speed'), SDR_SCREEN, 'eng');
        expect(fast.entry.stream).toBe(lonely);
        expect(pick(curated, 'quality')).toBe(lonely);
    });

    describe('auto-pick plays only what plays inside Rillio', () => {
        const { autoPickStream, playsInApp } = require(modulePath);
        const external = { name: 'Web', description: 'Show.S01E03.1080p.WEB-DL 💾 30 GB', externalUrl: 'https://example.com/watch/s01e03' };
        const youtube = { name: 'Trailers', description: 'Show.S01E03.1080p', ytId: 'dQw4w9WgXcQ' };
        const autoPicked = (streams, preference) => {
            const rec = autoPickStream({ streams, lang: 'eng', preset: presetForPreference(preference), screen: SDR_SCREEN });
            return rec === null ? null : rec.entry.stream;
        };
        test.each(['quality', 'speed'])('the wanted language only out of the app: nothing is auto-played, the list opens (%s)', (preference) => {
            const englishExternal = { name: 'Web', description: 'Show.S01E03.1080p.WEB-DL', externalUrl: 'https://example.com/watch/s01e03' };
            const italian = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP 🇮🇹', { gb: 2, seeders: 300 });
            expect(autoPicked([englishExternal, italian], preference)).toBeNull();
        });
        test.each(['quality', 'speed'])('no wanted-language stream anywhere: the in-app fallback still plays (%s)', (preference) => {
            const italian = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP 🇮🇹', { gb: 2, seeders: 300 });
            const youtube2 = { name: 'Trailers', description: 'Show.S01E03 🇮🇹', ytId: 'abc' };
            expect(autoPicked([youtube2, italian], preference)).toBe(italian);
        });
        test.each(['quality', 'speed'])('an English external 4K and an English 720p torrent: the torrent plays (%s)', (preference) => {
            const external4k = { name: 'Web', description: 'Show.S01E03.2160p.WEB-DL 💾 20 GB', externalUrl: 'https://example.com/watch/s01e03' };
            const sd = torrent('Show.S01E03.720p.WEB-DL.H.264-GRP', { gb: 1, seeders: 30 });
            expect(autoPicked([external4k, sd], preference)).toBe(sd);
        });
        test.each(['quality', 'speed'])('a lone external stream: nothing is auto-played (%s)', (preference) => {
            expect(autoPicked([external], preference)).toBeNull();
            // The page itself still shows it.
            expect(recommendStream(curateStreams([external], 'eng'), presetForPreference(preference), SDR_SCREEN, 'eng').entry.stream).toBe(external);
        });
        test.each(['quality', 'speed'])('a lone YouTube stream: nothing is auto-played (%s)', (preference) => {
            expect(autoPicked([youtube], preference)).toBeNull();
        });
        test.each(['quality', 'speed'])('an external stream next to a 1-seeder torrent: the torrent plays (%s)', (preference) => {
            const lonely = torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP', { gb: 2, seeders: 1 });
            // The external stream is the bigger file, so it heads the 1080p tier on the page.
            expect(recommendStream(curateStreams([external, lonely], 'eng'), presetForPreference(preference), SDR_SCREEN, 'eng').entry.stream)
                .toBe(preference === 'quality' ? external : lonely);
            expect(autoPicked([external, lonely], preference)).toBe(lonely);
        });
        test('a direct link plays; a non-http url does not', () => {
            expect(playsInApp({ url: 'https://debrid.example/a.mkv' })).toBe(true);
            expect(playsInApp(torrent('Show.S01E03.1080p'))).toBe(true);
            expect(playsInApp({ url: 'magnet:?xt=urn:btih:' + 'ab'.repeat(20) })).toBe(false);
            expect(playsInApp(youtube)).toBe(false);
            expect(playsInApp(external)).toBe(false);
        });
    });

    test('onDeviceShare credits a file only by torrent AND file index', () => {
        const share = onDeviceShare([
            { infoHash: 'AA'.repeat(20), fileIdx: 2, downloaded: 30, total: 120 },
            { infoHash: 'bb'.repeat(20), fileIdx: undefined, downloaded: 10, total: 10 },
            { infoHash: 'cc'.repeat(20), fileIdx: 0, downloaded: 0, total: 10 },
        ]);
        expect(share({ infoHash: 'aa'.repeat(20), fileIdx: 2 })).toBe(0.25);
        expect(share({ infoHash: 'aa'.repeat(20), fileIdx: 1 })).toBe(0);
        expect(share({ infoHash: 'aa'.repeat(20) })).toBe(0);
        expect(share({ infoHash: 'bb'.repeat(20), fileIdx: 0 })).toBe(0);
        expect(share({ infoHash: 'cc'.repeat(20), fileIdx: 0 })).toBe(0);
        expect(share({ url: 'https://example.com/a.mkv' })).toBe(0);
    });

    test('an unknown preset fails loud', () => {
        const curated = curateStreams([torrent('Show.S01E03.1080p.WEB-DL.H.264-GRP')], 'eng');
        expect(() => recommendStream(curated, 'fastest', SDR_SCREEN, 'eng')).toThrow(/unknown preset/);
    });
});
