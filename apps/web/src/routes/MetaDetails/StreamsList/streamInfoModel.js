// Copyright (C) 2017-2025 Smart code 203358507

// The stream info window's model, as pure functions (StreamInfoModal draws
// it). Two parts: the window's state through a read (infoReducer), and what
// it shows for a stream given the shell's answer (describeInfo).
//
// The answer is the shell's `stream_info` result: { outcome, record, files }.
// `record` is the colour store's record for the file: { kind, dvProfile,
// source, facts: { container, duration, bitrate, video, audio, subtitles } },
// every field of which may be absent (an older record, a file mpv could not
// time, a file with no video). Where the release name and the file disagree,
// the file's value is the one shown (parseStream reads the record first).

const { parseStream, formatSize } = require('./streamQuality');
const { colourLabel } = require('../../../common/colourKind');

// --- state ---------------------------------------------------------------

// Phases: connecting (finding peers, fetching the torrent's metadata),
// reading (mpv opening the file), done, and the plain failures.
const FAILURE_OF_OUTCOME = {
    noPeers: 'noPeers',
    timeout: 'timeout',
    notVideo: 'notVideo',
    cancelled: 'cancelled',
};

const INITIAL = { phase: 'connecting', answer: null };

// `events`: { type: 'stage', stage } from the shell while it reads,
// { type: 'answer', answer } when it is done, { type: 'error' } when the
// ask itself failed, { type: 'refresh' } when the viewer asks to read again.
const infoReducer = (state, event) => {
    switch (event.type) {
        case 'stage':
            // Stages only move a read forward; a late one (after the
            // answer) or one going back is ignored.
            if (event.stage === 'reading' && state.phase === 'connecting') return { ...state, phase: 'reading' };
            return state;
        case 'answer': {
            const outcome = event.answer && event.answer.outcome;
            if (outcome === 'known' || outcome === 'probed') return { phase: 'done', answer: event.answer };
            // A failed re-read keeps what an earlier read showed.
            return { phase: FAILURE_OF_OUTCOME[outcome] || 'failed', answer: state.answer };
        }
        case 'error':
            return { phase: 'failed', answer: state.answer };
        case 'refresh':
            return { phase: 'connecting', answer: state.answer };
        default:
            return state;
    }
};

// --- what it shows -------------------------------------------------------

// The release name as the addon gave it: the file name when it names one,
// else the stream's own title text.
const releaseName = (stream) => {
    const hints = stream.behaviorHints || {};
    const firstLine = (text) => (typeof text === 'string' ? text.split('\n')[0].trim() : '');
    return (typeof hints.filename === 'string' && hints.filename.trim())
        || firstLine(stream.title)
        || firstLine(stream.description)
        || firstLine(stream.name);
};

const CODECS = {
    hevc: 'HEVC', h264: 'H.264', av1: 'AV1', vp9: 'VP9', vp8: 'VP8', mpeg2video: 'MPEG-2', mpeg4: 'MPEG-4',
    eac3: 'E-AC-3', ac3: 'AC-3', truehd: 'TrueHD', dts: 'DTS', aac: 'AAC', opus: 'Opus', flac: 'FLAC', mp3: 'MP3', vorbis: 'Vorbis', pcm_s16le: 'PCM', pcm_s24le: 'PCM',
    subrip: 'SRT', ass: 'ASS', ssa: 'SSA', hdmv_pgs_subtitle: 'PGS', dvd_subtitle: 'VobSub', mov_text: 'MP4 text', webvtt: 'WebVTT',
};
const codecName = (codec) => (typeof codec === 'string' && codec ? (CODECS[codec] || codec.toUpperCase()) : null);

const CHANNEL_LAYOUTS = { 1: 'Mono', 2: 'Stereo', 6: '5.1', 8: '7.1' };
const channelsName = (n) => (Number.isInteger(n) && n > 0 ? (CHANNEL_LAYOUTS[n] || `${n} channels`) : null);

const SECONDS_PER_MINUTE = 60;
const MINUTES_PER_HOUR = 60;
const durationName = (seconds) => {
    if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds <= 0) return null;
    const minutes = Math.round(seconds / SECONDS_PER_MINUTE);
    const hours = Math.floor(minutes / MINUTES_PER_HOUR);
    return hours > 0 ? `${hours} h ${minutes % MINUTES_PER_HOUR} min` : `${minutes} min`;
};

const BITS_PER_MEGABIT = 1e6;
const bitrateName = (bps) => (typeof bps === 'number' && Number.isFinite(bps) && bps > 0
    ? `${(bps / BITS_PER_MEGABIT).toFixed(1)} Mb/s` : null);

const RESOLUTION_NAMES = { 2160: '4K', 1440: '1440p', 1080: '1080p', 720: '720p', 480: '480p' };

const colourName = (colour) => {
    if (colour.kind === 'sdr') return 'SDR';
    if (colour.kind === 'dv' && Number.isInteger(colour.dvProfile)) return `Dolby Vision, profile ${colour.dvProfile}`;
    return colourLabel(colour);
};

const row = (label, value) => (value ? { label, value } : null);
const rows = (...list) => list.filter(Boolean);

const trackOf = (track, audio) => {
    const t = track && typeof track === 'object' ? track : {};
    return {
        // The file's language tag, or null when it has none (the window
        // says "Unknown language"; never a guess).
        lang: typeof t.lang === 'string' && t.lang ? t.lang : null,
        title: typeof t.title === 'string' && t.title ? t.title : null,
        detail: [codecName(t.codec), audio ? channelsName(t.channels) : null].filter(Boolean).join(' '),
        default: t.default === true,
        forced: t.forced === true,
    };
};

// The window's content for `stream` given the shell's `answer` (null while
// nothing is known yet). Sections are absent, not empty, when nothing was read.
const describeInfo = (stream, answer) => {
    const record = answer && answer.record && typeof answer.record === 'object' ? answer.record : undefined;
    const quality = parseStream(stream, record);
    const facts = record && record.facts && typeof record.facts === 'object' ? record.facts : null;
    const video = facts && facts.video && typeof facts.video === 'object' ? facts.video : null;
    const size = video && Number.isFinite(video.width) && Number.isFinite(video.height)
        ? `${video.width} x ${video.height}` : null;
    const resolution = RESOLUTION_NAMES[quality.resolution] || null;
    const read = quality.colour.source === 'measured' || quality.colour.source === 'probed';
    return {
        releaseName: releaseName(stream),
        // The headline: the file's resolution and colour when read, the
        // name's otherwise.
        summary: [resolution, quality.colour.kind ? colourName(quality.colour) : null].filter(Boolean).join(' '),
        video: facts === null ? null : (video === null ? [] : rows(
            row('Resolution', size && resolution ? `${size} (${resolution})` : size),
            row('Codec', codecName(video.codec)),
            row('Bit depth', Number.isInteger(video.bitDepth) ? `${video.bitDepth}-bit` : null),
            row('Frame rate', Number.isFinite(video.fps) ? `${Number(video.fps.toFixed(3))} fps` : null),
            row('Colour', read ? colourName(quality.colour) : null),
        )),
        general: facts === null ? null : rows(
            row('Duration', durationName(facts.duration)),
            row('Bitrate', bitrateName(facts.bitrate)),
            row('Container', typeof facts.container === 'string' && facts.container ? facts.container.toUpperCase() : null),
        ),
        audio: facts === null ? null : (Array.isArray(facts.audio) ? facts.audio : []).map((t) => trackOf(t, true)),
        subtitles: facts === null ? null : (Array.isArray(facts.subtitles) ? facts.subtitles : []).map((t) => trackOf(t, false)),
        files: answer && Array.isArray(answer.files) && answer.files.length
            ? answer.files.map((f) => ({ name: String(f.name), size: formatSize(f.length), played: f.played === true }))
            : null,
    };
};

module.exports = { INITIAL, infoReducer, describeInfo, releaseName, codecName, channelsName };
