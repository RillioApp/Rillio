// Copyright (C) 2017-2026 Smart code 203358507

// THE rows of what a media file is, from mpv's own report: the player's
// Statistics panel (while it plays) and the stream info window (from the
// shell's read of the file) both draw these. `stats` is mpv's property values
// by mpv's names, the shape of `shell_mpv_stats` and of a stored read's
// `facts.stats` (the shell observes one list of properties for both:
// file_facts::STATS_PROPS). Every field may be missing; a missing value reads
// as DASH (a plain hyphen, the app's empty cell, as in the Cache list), never
// a guess.
//
// Each row has a tier: 'essential' (the window always shows it), 'advanced'
// (behind the window's Show more), 'playback' (about the player playing, not
// the file: the player's panel only).

const { resolveColour, colourName } = require('./colourKind');

const DASH = '-';

const object = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : null);
const finite = (v) => typeof v === 'number' && Number.isFinite(v);

// --- formatters (the player panel's, moved here unchanged unless noted) ---

function resolutionLabel(w, h) {
    if (!w || !h) return DASH;
    let tier = '';
    if (w >= 7680) tier = ' (8K)';
    else if (w >= 3840) tier = ' (4K UHD)';
    else if (w >= 2560) tier = ' (1440p)';
    else if (w >= 1920) tier = ' (1080p)';
    else if (w >= 1280) tier = ' (720p)';
    else if (w >= 640) tier = ' (SD)';
    return `${w} × ${h}${tier}`;
}

// mpv's pixel format names: `yuv420p10` (and `...le`/`...be`), `p010`,
// `p016`, the 8-bit ones (`yuv420p`, `nv12`). Fixed here: the old test
// matched a bare trailing `12`, so `nv12` (8-bit) read as 12-bit. A format
// none of these names is unknown (DASH), never assumed 8-bit.
const EIGHT_BIT_FORMATS = /^(?:yuvj?4[0-4][0-4]p|nv12|nv21|nv16|gray|rgb24|bgr24|rgba|bgra|argb|abgr|rgb0|bgr0|0rgb|0bgr)$/;
function bitDepth(pixelformat) {
    if (typeof pixelformat !== 'string') return DASH;
    if (/p016|p12(le|be)?$/.test(pixelformat)) return '12-bit';
    if (/p010|p10(le|be)?$/.test(pixelformat)) return '10-bit';
    if (EIGHT_BIT_FORMATS.test(pixelformat)) return '8-bit';
    return DASH;
}

function fpsLabel(stats) {
    const fps = stats['container-fps'] || stats['estimated-vf-fps'];
    return finite(fps) ? `${fps.toFixed(3).replace(/\.?0+$/, '')} fps` : DASH;
}

function bitrate(v, unit) {
    if (!finite(v) || v <= 0) return DASH;
    const div = unit === 'Mbps' ? 1e6 : 1e3;
    return `${(v / div).toFixed(unit === 'Mbps' ? 2 : 0)} ${unit}`;
}

function hwdecLabel(v) {
    if (typeof v !== 'string' || v === '') return DASH;
    if (v === 'no') return 'Software';
    return `Hardware (${v})`;
}

function bytes(v) {
    if (!finite(v) || v < 0) return DASH;
    if (v >= 1024 ** 3) return `${(v / 1024 ** 3).toFixed(2)} GB`;
    if (v >= 1024 ** 2) return `${(v / 1024 ** 2).toFixed(1)} MB`;
    // Below 1 KB in bytes, so a small file never reads "0 KB".
    if (v >= 1024) return `${(v / 1024).toFixed(0)} KB`;
    return `${Math.round(v)} B`;
}

function upper(v) {
    return typeof v === 'string' && v.length ? v.toUpperCase() : DASH;
}

// Rounded (mpv gives the mastering luminance as a float: 1000.603271484375).
function mastering(vp) {
    const nits = (v) => (finite(v) ? Math.round(v) : DASH);
    return `MaxCLL ${nits(vp['max-cll'])} · MaxLuma ${nits(vp['max-luma'])} nits`;
}

// The colour through the app's one resolver: `colour` is a colour store
// record or the player's measurement ({ kind, dvProfile, source }).
function dynamicRange(colour) {
    if (!object(colour)) return DASH;
    return colourName(resolveColour({ remembered: colour, text: '' })) || DASH;
}

const CODECS = {
    hevc: 'HEVC', h264: 'H.264', av1: 'AV1', vp9: 'VP9', vp8: 'VP8', mpeg2video: 'MPEG-2', mpeg4: 'MPEG-4',
    eac3: 'E-AC-3', ac3: 'AC-3', truehd: 'TrueHD', dts: 'DTS', aac: 'AAC', opus: 'Opus', flac: 'FLAC', mp3: 'MP3', vorbis: 'Vorbis', pcm_s16le: 'PCM', pcm_s24le: 'PCM',
    subrip: 'SRT', ass: 'ASS', ssa: 'SSA', hdmv_pgs_subtitle: 'PGS', dvd_subtitle: 'VobSub', mov_text: 'MP4 text', webvtt: 'WebVTT',
};
// A track's codec in a track list line (mpv's short codec name).
const codecName = (codec) => (typeof codec === 'string' && codec ? (CODECS[codec] || codec.toUpperCase()) : null);

const CHANNEL_LAYOUTS = { 1: 'Mono', 2: 'Stereo', 6: '5.1', 8: '7.1' };
const channelsName = (n) => (Number.isInteger(n) && n > 0 ? (CHANNEL_LAYOUTS[n] || `${n} channels`) : null);

const SECONDS_PER_MINUTE = 60;
const MINUTES_PER_HOUR = 60;
const durationLabel = (seconds) => {
    if (!finite(seconds) || seconds <= 0) return DASH;
    const minutes = Math.round(seconds / SECONDS_PER_MINUTE);
    const hours = Math.floor(minutes / MINUTES_PER_HOUR);
    return hours > 0 ? `${hours} h ${minutes % MINUTES_PER_HOUR} min` : `${minutes} min`;
};

// How a track is named in a list. By what the file says of it: its language
// tag; without one, its title; without either, its format (`detail`, e.g.
// 'MP3 Stereo'); with nothing at all, its place ('Track 2'). Never "Unknown
// language" in front of every track of a file that tags none. Returns
// `{ language, heading, detail, title }`: `language` is the tag to show as a
// language name (or null), else `heading` is the text; `detail` and `title`
// are what is left to show beside it.
function trackHeading({ lang, title, detail }, number) {
    const text = (v) => (typeof v === 'string' && v.trim() ? v.trim() : null);
    const [l, t, d] = [text(lang), text(title), text(detail)];
    if (l) return { language: l, heading: null, detail: d, title: t };
    if (t) return { language: null, heading: t, detail: d, title: null };
    if (d) return { language: null, heading: d, detail: null, title: null };
    return { language: null, heading: `Track ${number}`, detail: null, title: null };
}

// --- rows ----------------------------------------------------------------

const row = (key, label, value, tier) => ({ key, label, value, tier });

const tracksOf = (stats, type) => (Array.isArray(stats['track-list']) ? stats['track-list'] : [])
    .filter((t) => object(t) && t.type === type);

const selectedVideo = (stats) => {
    const tracks = tracksOf(stats, 'video').filter((t) => t.albumart !== true);
    return tracks.find((t) => t.selected === true) || tracks[0] || null;
};

// The video rows, in the player panel's order.
function videoRows(stats, colour) {
    const s = object(stats) || {};
    const vp = object(s['video-params']);
    const width = (vp && vp.w) || s.width;
    const height = (vp && vp.h) || s.height;
    const track = selectedVideo(s);
    // Measured while playing; before that (and in a read of the file, which
    // decodes one frame) the container's declared rate.
    const rate = finite(s['video-bitrate']) ? s['video-bitrate'] : track && track['demux-bitrate'];
    return [
        row('codec', 'Codec', upper(s['video-codec']), 'essential'),
        row('resolution', 'Resolution', resolutionLabel(width, height), 'essential'),
        row('frameRate', 'Frame rate', fpsLabel(s), 'advanced'),
        row('bitDepth', 'Bit depth', vp ? bitDepth(vp.pixelformat) : DASH, 'advanced'),
        row('dynamicRange', 'Dynamic range', dynamicRange(colour), 'essential'),
        row('primaries', 'Color primaries', vp && vp.primaries ? vp.primaries.toUpperCase() : DASH, 'advanced'),
        ...(vp && (vp['max-cll'] || vp['max-luma']) ? [row('mastering', 'HDR mastering', mastering(vp), 'advanced')] : []),
        row('pixelFormat', 'Pixel format', vp && vp.pixelformat ? vp.pixelformat : DASH, 'advanced'),
        row('bitrate', 'Bitrate', bitrate(rate, 'Mbps'), 'advanced'),
        row('decoding', 'Decoding', hwdecLabel(s['hwdec-current']), 'playback'),
    ];
}

// One audio stream as the rows read it: { codec, channels, samplerate, bitrate }.
// The player's is the one it plays (audioPlaying); a file's tracks come from
// its track list (audioTrack).
const audioPlaying = (stats) => {
    const s = object(stats) || {};
    const ap = object(s['audio-params']);
    return {
        codec: s['audio-codec-name'] || s['audio-codec'],
        channels: ap ? (ap.channels || ap['channel-count']) : undefined,
        samplerate: ap ? ap.samplerate : undefined,
        bitrate: s['audio-bitrate'],
    };
};

const audioTrack = (track) => {
    const t = object(track) || {};
    return {
        codec: t.codec,
        channels: t['demux-channels'] || t['demux-channel-count'],
        samplerate: t['demux-samplerate'],
        bitrate: t['demux-bitrate'],
    };
};

function audioRows(audio) {
    const a = object(audio) || {};
    return [
        row('codec', 'Codec', upper(a.codec), 'advanced'),
        row('channels', 'Channels', a.channels || DASH, 'advanced'),
        row('sampleRate', 'Sample rate', finite(a.samplerate) && a.samplerate ? `${(a.samplerate / 1000).toFixed(1)} kHz` : DASH, 'advanced'),
        row('bitrate', 'Bitrate', bitrate(a.bitrate, 'kbps'), 'advanced'),
    ];
}

// The player's Transfer section: what this playback has moved (playback
// rows), and the container (a fact of the file).
function transferRows(net, stats) {
    const n = object(net) || {};
    const s = object(stats) || {};
    return [
        row('downloaded', 'Downloaded', bytes(n.downloaded), 'playback'),
        row('uploaded', 'Uploaded', bytes(n.uploaded), 'playback'),
        row('fileSize', 'File size', bytes(n.streamLen), 'playback'),
        row('container', 'Container', upper(s['file-format']), 'advanced'),
    ];
}

// The streaming server's statistics for a torrent file, as the player's
// summary shows them: peers, speed in MB/s (two decimals), how much of the
// file is in (percent).
const BYTES_PER_MB = 1000 * 1000;
const PERCENT = 100;
function torrentNumbers(statistics) {
    const s = object(statistics);
    return {
        peers: s && s.peers ? s.peers : 0,
        speed: s && s.downloadSpeed ? parseFloat((s.downloadSpeed / BYTES_PER_MB).toFixed(2)) : 0,
        completed: s && s.streamProgress ? parseFloat((s.streamProgress * PERCENT).toFixed(2)) : 0,
    };
}

module.exports = {
    DASH,
    resolutionLabel,
    bitDepth,
    bitrate,
    bytes,
    mastering,
    dynamicRange,
    codecName,
    channelsName,
    durationLabel,
    trackHeading,
    videoRows,
    audioPlaying,
    audioTrack,
    audioRows,
    transferRows,
    torrentNumbers,
    tracksOf,
};
