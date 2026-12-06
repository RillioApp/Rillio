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
    // mpv's report as the shell's read keeps it (the player panel's properties).
    stats: {
        'video-codec': 'HEVC (High Efficiency Video Coding)',
        'container-fps': 23.976,
        'file-format': 'matroska,webm',
        width: 3840,
        height: 1600,
        'video-params': { gamma: 'pq', primaries: 'bt.2020', pixelformat: 'yuv420p10', w: 3840, h: 1600, 'max-cll': 1000, 'max-luma': 1000.603271484375 },
        'track-list': [
            { id: 1, type: 'video', codec: 'hevc', 'demux-bitrate': 20_000_000, selected: true },
            { id: 1, type: 'audio', codec: 'eac3', 'demux-channels': '5.1', 'demux-samplerate': 48000, 'demux-bitrate': 768000 },
            { id: 2, type: 'audio', codec: 'aac', 'demux-channels': 'stereo', 'demux-samplerate': 44100 },
            { id: 1, type: 'sub', codec: 'subrip' },
        ],
    },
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
        for (const [outcome, phase] of [['noPeers', 'noPeers'], ['timeout', 'timeout'], ['capped', 'capped'], ['notVideo', 'notVideo'], ['cancelled', 'cancelled'], ['failed', 'failed'], ['busy', 'failed']]) {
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

    it('a read stopped at the byte limit shows the file list it learned, unless an earlier read showed more', () => {
        const files = [{ name: 'Movie.mkv', length: 2 * 1073741824, played: true }];
        const capped = { outcome: 'capped', record: null, files };
        expect(run([{ type: 'answer', answer: capped }])).toEqual({ phase: 'capped', answer: capped });
        const first = probed({ kind: 'sdr', source: 'probed', facts: FACTS });
        expect(run([{ type: 'answer', answer: first }, { type: 'refresh' }, { type: 'answer', answer: capped }])).toEqual({ phase: 'capped', answer: first });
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
        // The player panel's rows (one row model), essentials first.
        expect(info.essentials.map((r) => [r.label, r.value])).toEqual([
            ['Codec', 'HEVC (HIGH EFFICIENCY VIDEO CODING)'],
            ['Resolution', '3840 × 1600 (4K UHD)'],
            ['Dynamic range', 'Dolby Vision, profile 8'],
            ['Duration', '1 h 52 min'],
        ]);
        expect(info.advanced.map((r) => [r.label, r.value])).toEqual([
            ['Frame rate', '23.976 fps'],
            ['Bit depth', '10-bit'],
            ['Color primaries', 'BT.2020'],
            ['HDR mastering', 'MaxCLL 1000 · MaxLuma 1001 nits'],
            ['Pixel format', 'yuv420p10'],
            ['Bitrate', '20.00 Mbps'],
            ['Container', 'MATROSKA,WEBM'],
        ]);
        // Nothing about playing: no Decoding, no Downloaded.
        expect([...info.essentials, ...info.advanced].some((r) => r.tier === 'playback')).toBe(false);
        // The picker reads the same record the same way: the tile moves too.
        expect(parseStream(s, answer.record).resolution).toBe(2160);
        expect(parseStream(s, answer.record).hdr).toBe(true);
    });

    it('tracks as the file lists them; an unknown language stays unknown', () => {
        const info = describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: FACTS }));
        const brief = (t) => ({ language: t.language, heading: t.heading, title: t.title, detail: t.detail, default: t.default, forced: t.forced });
        expect(info.audio.map(brief)).toEqual([
            { language: 'eng', heading: null, title: 'Atmos', detail: 'E-AC-3 5.1', default: true, forced: false },
            // No language tag, no title: named by its format, not "Unknown language".
            { language: null, heading: 'AAC Stereo', title: null, detail: null, default: false, forced: false },
        ]);
        // Each audio track's detail is the player panel's audio rows.
        expect(info.audio.map((t) => t.rows.map((r) => r.value))).toEqual([
            ['EAC3', '5.1', '48.0 kHz', '768 kbps'],
            ['AAC', 'stereo', '44.1 kHz'],
        ]);
        expect(info.subtitles.map(brief)).toEqual([
            { language: 'eng', heading: null, title: null, detail: 'SRT', default: false, forced: true },
            // No language tag: named by its title, the format beside it.
            { language: null, heading: 'SDH', title: null, detail: 'PGS', default: false, forced: false },
        ]);
    });

    it('the files, with the played one marked', () => {
        const files = [{ name: 'Movie.mkv', length: 2 * 1073741824, played: true }, { name: 'sample.mkv', length: 50 * 1048576, played: false }];
        expect(describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: FACTS }, files)).files).toEqual([
            { name: 'Movie.mkv', size: '2.00 GB', played: true },
            { name: 'sample.mkv', size: '50.0 MB', played: false },
        ]);
    });

    it('nothing read yet: the name only, no sections', () => {
        const info = describeInfo(stream('Movie.2160p.HDR10.mkv'), null);
        expect(info.summary).toBe('4K HDR10');
        expect([info.essentials, info.advanced, info.audio, info.subtitles, info.files]).toEqual([null, null, null, null, null]);
    });

    it('partial and old-shape records: what is missing is left out, never invented', () => {
        // A record from before facts existed.
        const old = describeInfo(stream('Movie.1080p'), { outcome: 'known', record: { kind: 'hdr10', source: 'measured' } });
        expect(old.summary).toBe('1080p HDR10');
        expect(old.essentials).toBeNull();
        // Facts from before mpv's report was kept: the colour still reads.
        const noStats = describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: { video: { width: 1280, height: 720 } } }));
        expect(noStats.essentials.map((r) => [r.label, r.value])).toEqual([['Dynamic range', 'SDR']]);
        expect(noStats.advanced).toEqual([]);
        expect(noStats.audio).toEqual([]);
        expect(noStats.subtitles).toEqual([]);
        // A file with no video: no video rows, tracks still listed.
        const audioOnly = describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: { audio: [{ codec: 'flac', channels: 2 }] } }));
        expect(audioOnly.hasVideo).toBe(false);
        expect(audioOnly.essentials).toEqual([]);
        expect(audioOnly.audio).toHaveLength(1);
        expect(audioOnly.audio[0].rows).toEqual([]);
        // Garbage in a field is dropped, not shown.
        const odd = describeInfo(stream('x'), probed({ kind: 'sdr', source: 'probed', facts: { duration: 'long', bitrate: -1, audio: 'none', stats: 'x' } }));
        expect(odd.essentials).toEqual([]);
        expect(odd.audio).toEqual([]);
    });
});

describe('a file resolution is the standard frame it was cut from', () => {
    it.each([
        // A standard short edge names the class, however wide the frame:
        // ultrawide frames keep the height (3440x1440 is 1440p, 2560x1080
        // is 1080p), 4:3 frames too.
        [{ width: 3440, height: 1440 }, 1440],
        [{ width: 2560, height: 1080 }, 1080],
        [{ width: 3840, height: 2160 }, 2160],
        [{ width: 1440, height: 1080 }, 1080],
        [{ width: 960, height: 720 }, 720],
        // Portrait classes like its landscape twin.
        [{ width: 1080, height: 1920 }, 1080],
        // A scope crop keeps a standard long edge: 1920x800 is 1080p,
        // 3840x1600 is 4K (their short edges are near 720 and 1440).
        [{ width: 1920, height: 800 }, 1080],
        [{ width: 3840, height: 1600 }, 2160],
        [{ width: 1280, height: 534 }, 720],
        // An encode a few pixels off a standard edge still matches it.
        [{ width: 1916, height: 796 }, 1080],
        // Neither edge standard (DCI scope, PAL SD): the larger of the
        // nearest classes.
        [{ width: 4096, height: 1716 }, 2160],
        [{ width: 720, height: 576 }, 480],
        [{ height: 1080 }, 1080],
        [{ width: 1920 }, 1080],
        [{}, null],
        [null, null],
        [{ width: 'wide' }, null],
    ])('%j -> %s', (video, resolution) => {
        expect(fileResolution(video)).toBe(resolution);
    });
});
