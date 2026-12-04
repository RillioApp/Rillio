// The stream info window's model: its states through a read, driven by the
// events the test hands it (no clocks), and what it shows for a stream given
// the shell's answer, including partial and missing data.

const { INITIAL, infoReducer, describeInfo, releaseName } = require('../src/routes/MetaDetails/StreamsList/streamInfoModel');
const { parseStream, fileResolution } = require('../src/routes/MetaDetails/StreamsList/streamQuality');

const IH = '0123456789abcdef0123456789abcdef01234567';
const stream = (name, extra = {}) => ({ infoHash: IH, fileIdx: 0, name: 'Torrentio', description: name, ...extra });

const FACTS = {
    container: 'mkv',
    duration: 6720,
    bitrate: 24_300_000,
    video: { width: 3840, height: 1600, codec: 'hevc', bitDepth: 10, fps: 23.976 },
    audio: [
        { lang: 'eng', codec: 'eac3', channels: 6, title: 'Atmos', default: true, forced: false },
        { codec: 'aac', channels: 2 },
    ],
    subtitles: [{ lang: 'eng', codec: 'subrip', forced: true }, { codec: 'hdmv_pgs_subtitle', title: 'SDH' }],
};
const probed = (record, files) => ({ outcome: 'probed', record, files: files || [] });

const run = (events) => events.reduce(infoReducer, INITIAL);

describe('the window moves through a read in order', () => {
    it('connecting, reading, done', () => {
        const answer = probed({ kind: 'sdr', source: 'probed', facts: FACTS });
        expect(INITIAL.phase).toBe('connecting');
        expect(run([{ type: 'stage', stage: 'reading' }]).phase).toBe('reading');
        const done = run([{ type: 'stage', stage: 'reading' }, { type: 'answer', answer }]);
        expect(done).toEqual({ phase: 'done', answer });
    });

    it('a stored answer opens straight to done', () => {
        const answer = { outcome: 'known', record: { kind: 'dv', source: 'measured', facts: FACTS }, files: [] };
        expect(run([{ type: 'answer', answer }]).phase).toBe('done');
    });

    it('a stage that arrives after the answer, or goes back, is ignored', () => {
        const answer = probed({ kind: 'sdr', source: 'probed', facts: FACTS });
        const done = run([{ type: 'answer', answer }, { type: 'stage', stage: 'reading' }]);
        expect(done.phase).toBe('done');
        expect(run([{ type: 'stage', stage: 'reading' }, { type: 'stage', stage: 'connecting' }]).phase).toBe('reading');
    });

    it('each failure is its own plain state', () => {
        for (const [outcome, phase] of [['noPeers', 'noPeers'], ['timeout', 'timeout'], ['notVideo', 'notVideo'], ['cancelled', 'cancelled'], ['failed', 'failed'], ['busy', 'failed']]) {
            expect(run([{ type: 'answer', answer: { outcome } }]).phase).toBe(phase);
        }
        expect(run([{ type: 'error' }]).phase).toBe('failed');
    });

    it('reading again keeps the last answer on screen until the new one lands', () => {
        const first = probed({ kind: 'sdr', source: 'probed', facts: FACTS });
        const again = run([{ type: 'answer', answer: first }, { type: 'refresh' }]);
        expect(again).toEqual({ phase: 'connecting', answer: first });
        expect(infoReducer(again, { type: 'answer', answer: { outcome: 'timeout' } })).toEqual({ phase: 'timeout', answer: first });
    });
});

describe('what the window shows', () => {
    it('the release name as given', () => {
        expect(releaseName(stream('Movie.2023.1080p.WEB-DL.x264\n👤 12 💾 2 GB'))).toBe('Movie.2023.1080p.WEB-DL.x264');
        expect(releaseName(stream('Whatever', { behaviorHints: { filename: 'movie.mkv' } }))).toBe('movie.mkv');
    });

    it('the file wins where the name disagrees: 1080p named, 2160p read; no HDR word, Dolby Vision read', () => {
        const s = stream('Movie.2023.1080p.WEB-DL');
        const answer = probed({ kind: 'dv', dvProfile: 8, source: 'probed', facts: FACTS });
        const info = describeInfo(s, answer);
        expect(info.summary).toBe('4K Dolby Vision, profile 8');
        expect(info.video).toEqual([
            { label: 'Resolution', value: '3840 x 1600 (4K)' },
            { label: 'Codec', value: 'HEVC' },
            { label: 'Bit depth', value: '10-bit' },
            { label: 'Frame rate', value: '23.976 fps' },
            { label: 'Colour', value: 'Dolby Vision, profile 8' },
        ]);
        expect(info.general).toEqual([
            { label: 'Duration', value: '1 h 52 min' },
            { label: 'Bitrate', value: '24.3 Mb/s' },
            { label: 'Container', value: 'MKV' },
        ]);
        // The picker reads the same record the same way: the tile moves too.
        expect(parseStream(s, answer.record).resolution).toBe(2160);
        expect(parseStream(s, answer.record).hdr).toBe(true);
    });

    it('tracks as the file lists them; an unknown language stays unknown', () => {
        const info = describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: FACTS }));
        expect(info.audio).toEqual([
            { lang: 'eng', title: 'Atmos', detail: 'E-AC-3 5.1', default: true, forced: false },
            { lang: null, title: null, detail: 'AAC Stereo', default: false, forced: false },
        ]);
        expect(info.subtitles).toEqual([
            { lang: 'eng', title: null, detail: 'SRT', default: false, forced: true },
            { lang: null, title: 'SDH', detail: 'PGS', default: false, forced: false },
        ]);
    });

    it('the files, with the played one marked', () => {
        const files = [{ name: 'Movie.mkv', length: 2 * 1073741824, played: true }, { name: 'sample.mkv', length: 50 * 1048576, played: false }];
        expect(describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: FACTS }, files)).files).toEqual([
            { name: 'Movie.mkv', size: '2.0 GB', played: true },
            { name: 'sample.mkv', size: '50 MB', played: false },
        ]);
    });

    it('nothing read yet: the name only, no sections', () => {
        const info = describeInfo(stream('Movie.2160p.HDR10.mkv'), null);
        expect(info.summary).toBe('4K HDR10');
        expect([info.video, info.general, info.audio, info.subtitles, info.files]).toEqual([null, null, null, null, null]);
    });

    it('partial and old-shape records: what is missing is left out, never invented', () => {
        // A record from before facts existed.
        const old = describeInfo(stream('Movie.1080p'), { outcome: 'known', record: { kind: 'hdr10', source: 'measured' } });
        expect(old.summary).toBe('1080p HDR10');
        expect(old.video).toBeNull();
        // No audio tracks, an untimed file, no container.
        const bare = describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: { video: { width: 1280, height: 720 } } }));
        expect(bare.video).toEqual([{ label: 'Resolution', value: '1280 x 720 (720p)' }, { label: 'Colour', value: 'SDR' }]);
        expect(bare.general).toEqual([]);
        expect(bare.audio).toEqual([]);
        expect(bare.subtitles).toEqual([]);
        // A file with no video: an empty video section, tracks still listed.
        const audioOnly = describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: { audio: [{ codec: 'flac', channels: 2 }] } }));
        expect(audioOnly.video).toEqual([]);
        expect(audioOnly.audio).toHaveLength(1);
        // Garbage in a field is dropped, not shown.
        const odd = describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: { duration: 'long', bitrate: -1, audio: 'none' } }));
        expect(odd.general).toEqual([]);
        expect(odd.audio).toEqual([]);
    });
});

describe('a file resolution is the standard frame nearest its width', () => {
    it.each([
        [{ width: 3840, height: 2160 }, 2160],
        [{ width: 3840, height: 1600 }, 2160],
        [{ width: 1920, height: 800 }, 1080],
        [{ width: 1280, height: 534 }, 720],
        [{ height: 1080 }, 1080],
        [{}, null],
        [null, null],
        [{ width: 'wide' }, null],
    ])('%j -> %s', (video, resolution) => {
        expect(fileResolution(video)).toBe(resolution);
    });
});
