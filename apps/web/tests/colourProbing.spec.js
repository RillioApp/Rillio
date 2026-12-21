// The picker's probing rules: which stream goes next (one at a time, within
// the title's budget), and that an answer never moves a tile while the
// pointer is over the streams.

const { nextProbe, heldColours } = require('../src/routes/MetaDetails/StreamsList/colourProbing');
const { curateStreams, recommendStream, probeCandidates, PROBES_PER_TITLE } = require('../src/routes/MetaDetails/StreamsList/streamQuality');
const { colourKey } = require('../src/common/colourKind');
const { audioContext } = require('../src/common/streamAudio');
const ENG = audioContext({ want: { lang: 'eng', original: false } });

const ih = (n) => String(n).repeat(40).slice(0, 40);
const torrent = (n, description) => ({ infoHash: ih(n), fileIdx: 0, name: 'Torrentio', description });

const STREAMS = [
    torrent(1, 'Movie.2160p.WEB-DL\n💾 20 GB 👤 50'),
    torrent(2, 'Movie.2160p.BluRay\n💾 15 GB 👤 40'),
    torrent(3, 'Movie.1080p.WEB-DL\n💾 8 GB 👤 90'),
];
const SDR_SCREEN = { hdr: false, resolutionHeight: 2160 };

const picksWith = (colours) => {
    const curated = curateStreams(STREAMS, ENG, (s) => colours[colourKey(s)]);
    return curated.picks.map((p) => `${p.tierKey}:${p.entry.stream.infoHash[0]}`);
};

describe('nextProbe', () => {
    it('takes the first candidate not asked about, while the budget lasts', () => {
        const curated = curateStreams(STREAMS, ENG);
        const rec = recommendStream(curated, 'auto', SDR_SCREEN, ENG);
        const candidates = probeCandidates(curated, rec, PROBES_PER_TITLE);
        const attempted = new Set();
        const first = nextProbe(candidates, attempted, 0, PROBES_PER_TITLE);
        expect(first).toBe(candidates[0]);
        attempted.add(colourKey(first.stream));
        const second = nextProbe(candidates, attempted, 1, PROBES_PER_TITLE);
        expect(second).toBe(candidates[1]);
        expect(nextProbe(candidates, attempted, PROBES_PER_TITLE, PROBES_PER_TITLE)).toBeNull();
        for (const c of candidates) attempted.add(colourKey(c.stream));
        expect(nextProbe(candidates, attempted, 2, PROBES_PER_TITLE)).toBeNull();
    });
});

describe('an answer never moves a tile under the pointer', () => {
    const dv = { kind: 'dv', dvProfile: 8, source: 'probed' };
    const before = {};
    const after = { [`${ih(1)}/0`]: dv };

    it('an answer that re-tiers a stream does move tiles (the hazard is real)', () => {
        expect(picksWith(before)).not.toEqual(picksWith(after));
    });

    it('held while the pointer is over the streams, applied when it leaves', () => {
        // The pointer entered with `before` drawn; the answer lands meanwhile.
        const drawn = before;
        expect(picksWith(heldColours(drawn, after, true))).toEqual(picksWith(before));
        // It leaves: the answer applies.
        expect(picksWith(heldColours(drawn, after, false))).toEqual(picksWith(after));
    });
});
