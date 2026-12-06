// Copyright (C) 2017-2025 Smart code 203358507

// The stream info window's model, as pure functions (StreamInfoModal draws
// it). Two parts: the window's state through a read (infoReducer), and what
// it shows for a stream given the shell's answer (describeInfo).
//
// The answer is the shell's `stream_info` result: { outcome, record, files }.
// `record` is the colour store's record for the file: { kind, dvProfile,
// source, facts: { container, duration, bitrate, video, audio, subtitles,
// stats } }, every field of which may be absent (an older record, a file mpv
// could not time, a file with no video). `facts.stats` is mpv's report, which
// the rows (common/mediaStats, the player's Statistics panel's) read. Where
// the release name and the file disagree, the file's value is the one shown
// (parseStream reads the record first).

const { parseStream } = require('./streamQuality');
const { colourName } = require('../../../common/colourKind');
const {
    DASH, bytes, videoRows, audioRows, audioTrack, transferRows, tracksOf, codecName, channelsName, durationLabel, trackHeading,
} = require('../../../common/mediaStats');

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
            // Stopped at the byte limit: the torrent's file list is real (its
            // metadata arrived), the file's details are not (mpv reports them
            // only with a first frame). Shown unless an earlier read showed more.
            if (outcome === 'capped') return { phase: 'capped', answer: state.answer || event.answer };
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

const RESOLUTION_NAMES = { 2160: '4K', 1440: '1440p', 1080: '1080p', 720: '720p', 480: '480p' };

// The window lists rows it has a value for (the player's panel shows a dash
// for a value not in yet; a read file has what it has).
const known = (rows) => rows.filter((r) => r.value !== DASH);
// The window's rows are the player's, less what is about playing.
const ofFile = (rows) => known(rows).filter((r) => r.tier !== 'playback');

const trackOf = (track, raw, audio, index) => {
    const t = track && typeof track === 'object' ? track : {};
    return {
        // Named by what the file says of it (mediaStats.trackHeading): never
        // a guessed language.
        ...trackHeading({
            lang: t.lang,
            title: t.title,
            detail: [codecName(t.codec), audio ? channelsName(t.channels) : null].filter(Boolean).join(' '),
        }, index + 1),
        default: t.default === true,
        forced: t.forced === true,
        // The track's own detail, the player panel's audio rows (Show more).
        rows: audio && raw ? known(audioRows(audioTrack(raw))) : [],
    };
};

// The window's content for `stream` given the shell's `answer` (null while
// nothing is known yet). Sections are absent, not empty, when nothing was read.
// `essentials` always show; `advanced` behind Show more.
const describeInfo = (stream, answer) => {
    const record = answer && answer.record && typeof answer.record === 'object' ? answer.record : undefined;
    const quality = parseStream(stream, record);
    const facts = record && record.facts && typeof record.facts === 'object' ? record.facts : null;
    const stats = facts && facts.stats && typeof facts.stats === 'object' ? facts.stats : {};
    const hasVideo = facts !== null && facts.video !== null && typeof facts.video === 'object';
    const resolution = RESOLUTION_NAMES[quality.resolution] || null;
    const video = facts === null || !hasVideo ? [] : ofFile(videoRows(stats, record));
    const duration = facts === null ? DASH : durationLabel(facts.duration);
    const rawAudio = tracksOf(stats, 'audio');
    return {
        releaseName: releaseName(stream),
        // The headline: the file's resolution and colour when read, the
        // name's otherwise.
        summary: [resolution, quality.colour.kind ? colourName(quality.colour) : null].filter(Boolean).join(' '),
        hasVideo: facts === null ? null : hasVideo,
        essentials: facts === null ? null : [
            ...video.filter((r) => r.tier === 'essential'),
            ...(duration === DASH ? [] : [{ key: 'duration', label: 'Duration', value: duration, tier: 'essential' }]),
        ],
        advanced: facts === null ? null : [
            ...video.filter((r) => r.tier === 'advanced'),
            ...ofFile(transferRows(null, stats)),
        ],
        audio: facts === null ? null : (Array.isArray(facts.audio) ? facts.audio : []).map((t, i) => trackOf(t, rawAudio[i], true, i)),
        subtitles: facts === null ? null : (Array.isArray(facts.subtitles) ? facts.subtitles : []).map((t, i) => trackOf(t, null, false, i)),
        files: answer && Array.isArray(answer.files) && answer.files.length
            ? answer.files.map((f) => ({ name: String(f.name), size: Number.isFinite(f.length) ? bytes(f.length) : null, played: f.played === true }))
            : null,
    };
};

module.exports = { INITIAL, infoReducer, describeInfo, releaseName };
