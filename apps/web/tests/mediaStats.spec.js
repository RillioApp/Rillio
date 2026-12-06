// The one row model of a media file (player Statistics panel and the stream
// info window): what each row says from mpv's report, with fields missing,
// a file with no audio, HDR against SDR, and the rounding of mastering data.

const {
    DASH, bitDepth, bytes, mastering, dynamicRange, trackHeading, videoRows, audioRows, audioPlaying, audioTrack, transferRows, torrentNumbers,
} = require('../src/common/mediaStats');

const byKey = (rows) => Object.fromEntries(rows.map((r) => [r.key, r.value]));

// What shell_mpv_stats gave while Big Buck Bunny played (2026-12-04, dev shell).
const PLAYING = {
    'video-codec': 'H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10',
    'video-format': 'h264',
    'audio-codec': 'MP3 (MPEG audio layer 3)',
    'audio-codec-name': 'mp3',
    'audio-params': { 'channel-count': 2, channels: 'stereo', format: 'floatp', samplerate: 48000 },
    'audio-bitrate': 160000,
    'container-fps': 30,
    'estimated-vf-fps': 30.000000000000018,
    'file-format': 'mov,mp4,m4a,3gp,3g2,mj2',
    'hwdec-current': 'd3d11va-copy',
    width: 1920,
    height: 1080,
    'video-bitrate': 4790000,
    'video-params': { colormatrix: 'bt.709', gamma: 'bt.1886', primaries: 'bt.709', pixelformat: 'nv12', w: 1920, h: 1080 },
    'track-list': [
        { id: 1, type: 'video', codec: 'h264', 'demux-bitrate': 2998715, selected: true },
        { id: 1, type: 'audio', codec: 'mp3', 'demux-channels': 'stereo', 'demux-channel-count': 2, 'demux-samplerate': 48000, 'demux-bitrate': 160000 },
        { id: 2, type: 'audio', codec: 'ac3', 'demux-channels': '5.1(side)', 'demux-channel-count': 6, 'demux-samplerate': 48000, 'demux-bitrate': 320000 },
    ],
};
const MEASURED_SDR = { kind: 'sdr', source: 'measured' };

describe('the player panel reads as before', () => {
    it('video rows, in order, for a playing SDR file', () => {
        expect(videoRows(PLAYING, MEASURED_SDR).map((r) => [r.label, r.value])).toEqual([
            ['Codec', 'H.264 / AVC / MPEG-4 AVC / MPEG-4 PART 10'],
            ['Resolution', '1920 × 1080 (1080p)'],
            ['Frame rate', '30 fps'],
            // Was '12-bit': nv12 is 8-bit.
            ['Bit depth', '8-bit'],
            // Was 'SDR (bt.1886)': the one resolver's wording now.
            ['Dynamic range', 'SDR'],
            ['Color primaries', 'BT.709'],
            ['Pixel format', 'nv12'],
            ['Bitrate', '4.79 Mbps'],
            ['Decoding', 'Hardware (d3d11va-copy)'],
        ]);
    });

    it('audio and transfer rows', () => {
        expect(audioRows(audioPlaying(PLAYING)).map((r) => r.value)).toEqual(['MP3', 'stereo', '48.0 kHz', '160 kbps']);
        const net = { downloaded: 276300000, uploaded: 0, streamLen: 276134947 };
        expect(byKey(transferRows(net, PLAYING))).toEqual({
            downloaded: '263.5 MB', uploaded: '0 B', fileSize: '263.3 MB', container: 'MOV,MP4,M4A,3GP,3G2,MJ2',
        });
    });

    it('torrent numbers as the summary shows them', () => {
        expect(torrentNumbers({ peers: 7, downloadSpeed: 1234567, streamProgress: 0.123456 })).toEqual({ peers: 7, speed: 1.23, completed: 12.35 });
        expect(torrentNumbers(null)).toEqual({ peers: 0, speed: 0, completed: 0 });
    });
    it('sizes below 1 KB in bytes, never "0 KB"', () => {
        expect([0, 412, 1023, 1024, 5 * 1024 ** 2, 2 * 1024 ** 3].map(bytes)).toEqual(['0 B', '412 B', '1023 B', '1 KB', '5.0 MB', '2.00 GB']);
    });
});

describe('missing and partial data', () => {
    it('nothing reported: every row a dash, no mastering row', () => {
        const rows = videoRows({}, null);
        expect(rows.every((r) => r.value === DASH)).toBe(true);
        expect(rows.find((r) => r.key === 'mastering')).toBeUndefined();
        expect(videoRows(undefined, undefined).length).toBe(rows.length);
        expect(audioRows(audioPlaying(undefined)).every((r) => r.value === DASH)).toBe(true);
    });

    it('size from the container before the first frame', () => {
        const early = byKey(videoRows({ width: 3840, height: 2160 }, null));
        expect(early.resolution).toBe('3840 × 2160 (4K UHD)');
        expect(early.bitDepth).toBe(DASH);
    });

    it('a read of the file (paused, nothing measured): the declared bitrate', () => {
        const read = { ...PLAYING, 'video-bitrate': undefined, 'hwdec-current': undefined };
        expect(byKey(videoRows(read, MEASURED_SDR)).bitrate).toBe('3.00 Mbps');
    });

    it('a file with no audio: no tracks to describe', () => {
        const silent = { ...PLAYING, 'audio-params': undefined, 'audio-codec-name': undefined, 'audio-codec': undefined, 'audio-bitrate': undefined };
        expect(audioRows(audioPlaying(silent)).every((r) => r.value === DASH)).toBe(true);
    });

    it('a track of a file as the rows read it', () => {
        expect(audioRows(audioTrack(PLAYING['track-list'][2])).map((r) => r.value)).toEqual(['AC3', '5.1(side)', '48.0 kHz', '320 kbps']);
        expect(audioRows(audioTrack({ type: 'audio', codec: 'eac3', 'demux-channel-count': 6 })).map((r) => r.value))
            .toEqual(['EAC3', 6, DASH, DASH]);
    });
});

describe('HDR and SDR', () => {
    const HDR = {
        ...PLAYING,
        'video-params': { gamma: 'pq', primaries: 'bt.2020', pixelformat: 'yuv420p10', w: 3840, h: 2160, 'max-cll': 1000, 'max-luma': 1000.603271484375 },
    };

    it('dynamic range is the resolver wording, from the measured or read kind', () => {
        expect(dynamicRange({ kind: 'hdr10', source: 'probed' })).toBe('HDR10');
        expect(dynamicRange({ kind: 'hdr10plus', source: 'measured' })).toBe('HDR10+');
        expect(dynamicRange({ kind: 'hlg', source: 'measured' })).toBe('HLG');
        expect(dynamicRange({ kind: 'dv', dvProfile: 8, source: 'measured' })).toBe('Dolby Vision, profile 8');
        expect(dynamicRange({ kind: 'dv', source: 'probed' })).toBe('Dolby Vision');
        expect(dynamicRange(MEASURED_SDR)).toBe('SDR');
        // Nothing measured yet, or a record of unknown shape: no answer.
        expect(dynamicRange(null)).toBe(DASH);
        expect(dynamicRange({ kind: 'bogus', source: 'measured' })).toBe(DASH);
    });

    it('an HDR10 file: its rows, with mastering rounded', () => {
        const rows = byKey(videoRows(HDR, { kind: 'hdr10', source: 'measured' }));
        expect(rows.dynamicRange).toBe('HDR10');
        expect(rows.bitDepth).toBe('10-bit');
        expect(rows.primaries).toBe('BT.2020');
        expect(rows.mastering).toBe('MaxCLL 1000 · MaxLuma 1001 nits');
        expect(rows.resolution).toBe('3840 × 2160 (4K UHD)');
    });

    it('mastering with one value missing', () => {
        expect(mastering({ 'max-luma': 4000 })).toBe(`MaxCLL ${DASH} · MaxLuma 4000 nits`);
    });

    it('bit depth of mpv pixel formats', () => {
        for (const [name, depth] of [['nv12', '8-bit'], ['yuv420p', '8-bit'], ['yuv420p10', '10-bit'], ['yuv420p10le', '10-bit'], ['p010', '10-bit'], ['yuv420p12le', '12-bit'], ['p016', '12-bit']]) {
            expect([name, bitDepth(name)]).toEqual([name, depth]);
        }
        expect(bitDepth(undefined)).toBe(DASH);
    });

    it('an unrecognised pixel format reads as unknown, never 8-bit', () => {
        for (const name of ['vulkan', 'yuv420p14le', 'xyz12le-ish', '']) {
            expect([name, bitDepth(name)]).toEqual([name, DASH]);
        }
    });

    it('the empty cell is a plain hyphen, no em dash on screen', () => {
        expect(DASH).toBe('-');
    });
});

describe('how a track is named', () => {
    it('by its language, else its title, else its format, else its place', () => {
        expect(trackHeading({ lang: 'eng', title: 'Commentary', detail: 'AAC Stereo' }, 1))
            .toEqual({ language: 'eng', heading: null, detail: 'AAC Stereo', title: 'Commentary' });
        expect(trackHeading({ lang: null, title: 'Commentary', detail: 'AAC Stereo' }, 1))
            .toEqual({ language: null, heading: 'Commentary', detail: 'AAC Stereo', title: null });
        expect(trackHeading({ lang: '', title: ' ', detail: 'MP3 Stereo' }, 1))
            .toEqual({ language: null, heading: 'MP3 Stereo', detail: null, title: null });
        expect(trackHeading({}, 2)).toEqual({ language: null, heading: 'Track 2', detail: null, title: null });
    });
});

describe('tiers', () => {
    it('what is about playing is never a fact of the file', () => {
        const playback = [...videoRows(PLAYING, MEASURED_SDR), ...transferRows({}, PLAYING)].filter((r) => r.tier === 'playback').map((r) => r.key);
        expect(playback).toEqual(['decoding', 'downloaded', 'uploaded', 'fileSize']);
    });

    it('the essentials: codec, resolution, dynamic range', () => {
        expect(videoRows(PLAYING, MEASURED_SDR).filter((r) => r.tier === 'essential').map((r) => r.key)).toEqual(['codec', 'resolution', 'dynamicRange']);
    });
});
