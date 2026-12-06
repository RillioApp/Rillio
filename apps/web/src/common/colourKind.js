// Copyright (C) 2017-2026 Smart code 203358507

// THE answer to "what colour format is this stream": SDR, HDR10, HDR10+, HLG
// or Dolby Vision, together with where the answer came from. One quantity,
// one owner: the stream picker (tiers, Auto), the Cache window (release line,
// HDR filter) and anything else read it through `resolveColour`; nothing
// re-derives HDR from text on its own.
//
// The evidence, strongest first:
//   1. measured - mpv reported it while this very file played (the shell
//      records it, keyed by infohash + file index, in the streaming server's
//      colour store);
//   2. probed   - read from the file's own header before playing (the shell's
//      opt-in prober, same classifier, same store);
//   3. named    - the release text says so (`nameEvidence`, the ONE parser of
//      colour words in release names);
//   4. none     - nothing says anything. That is UNKNOWN, never SDR.
//
// What unknown means downstream (decided here, applied in streamQuality):
//   - tiers: an unknown stream fills the plain "4K" / "1080p" tier. Those
//     labels claim a resolution only, so nothing false is shown; it is never
//     put in an HDR tier without evidence.
//   - Auto on an HDR screen wants a stream KNOWN to be HDR; an unknown one is
//     not preferred over it. On an SDR screen an unknown one is acceptable
//     (SDR or not, the player tone maps), exactly as before.
//   - the prober (when the viewer turned it on) asks only about unknown
//     streams whose answer could move one of those decisions.
//
// Plain CommonJS so the jest suite can require it directly.

/** Every kind, strongest first. `hdr` is HDR named without its format. */
const KINDS = ['dv', 'hdr10plus', 'hdr10', 'hlg', 'hdr', 'sdr'];
const HDR_KINDS = new Set(['dv', 'hdr10plus', 'hdr10', 'hlg', 'hdr']);
/** The kinds the colour store holds (what mpv can tell apart). */
const STORED_KINDS = new Set(['dv', 'hdr10plus', 'hdr10', 'hlg', 'sdr']);
const STORED_SOURCES = new Set(['measured', 'probed']);

// Matched on a spaced copy of the text (see `spaced`), so `\b` works on
// dot-, dash-, underscore- and pipe-separated release names alike.
const NAME_WORDS = [
    // `DV` only as a word of its own: never DVD, DVDRip, DVB.
    ['dv', /\b(?:dv|dovi|dolby ?vision)\b/i],
    // HDR10+ in all its spellings. `+` is not a word character, so the end
    // is a space (or the end) rather than `\b`.
    ['hdr10plus', /\bhdr10(?:\+|plus\b|p\b)/i],
    ['hdr10', /\bhdr10\b(?!\+|plus\b|p\b)/i],
    ['hlg', /\bhlg(?:10)?\b/i],
    // HDR without a format; `HDRip` (an HD rip, SDR) is one word and never
    // matches, nor does HDTV. PQ alone is the HDR10 transfer named bare.
    ['hdr', /\b(?:hdr|pq)\b/i],
    ['sdr', /\bsdr\b/i],
];

const spaced = (text) => ` ${text.replace(/[._()[\]{}|/\\,:;-]+/g, ' ')} `;

/**
 * What release text says about the colour format: `{ kind, formats }`.
 * `formats` lists every format named, strongest first (a DV release names
 * its HDR10 base layer too: ['dv', 'hdr10']); `kind` is formats[0], or null
 * when the text names none. A generic `hdr` is dropped when a precise HDR10
 * or HDR10+ is named beside it. HDR and SDR named together contradict each
 * other: that is no evidence (null), never a guess either way.
 * REMUX, 10bit and BT2020 are NOT colour evidence (an SDR UHD remux exists,
 * BT.2020 is a gamut): they stay unknown.
 */
const nameEvidence = (text) => {
    const source = spaced(typeof text === 'string' ? text : '');
    let formats = NAME_WORDS.filter(([, re]) => re.test(source)).map(([kind]) => kind);
    if (formats.includes('hdr10') || formats.includes('hdr10plus')) {
        formats = formats.filter((kind) => kind !== 'hdr');
    }
    const hdr = formats.some((kind) => HDR_KINDS.has(kind));
    if (hdr && formats.includes('sdr')) {
        return { kind: null, formats: [] };
    }
    return { kind: formats.length > 0 ? formats[0] : null, formats };
};

/**
 * Every text field an addon stream carries that can name the format, in one
 * string: the name, the description (core folds the legacy `title` into it),
 * and the behaviour hints' filename and binge group (Torrentio puts its
 * quality words there: "torrentio|4k|DV|HDR10").
 */
const streamText = (stream) => {
    if (!stream || typeof stream !== 'object') return '';
    const hints = stream.behaviorHints && typeof stream.behaviorHints === 'object' ? stream.behaviorHints : {};
    return [stream.name, stream.description, stream.title, hints.filename, hints.bingeGroup]
        .filter((part) => typeof part === 'string' && part.length > 0)
        .join(' ');
};

/**
 * A remembered answer from the colour store, checked. Missing is null; a
 * record of a shape this code does not know (an older or newer store, a
 * partial write) is reported once and treated as missing, never guessed at.
 */
const reported = new Set();
const checkRemembered = (record) => {
    if (record === null || record === undefined) return null;
    const ok = typeof record === 'object' &&
        STORED_KINDS.has(record.kind) &&
        STORED_SOURCES.has(record.source) &&
        (record.dvProfile === undefined || record.dvProfile === null || Number.isInteger(record.dvProfile));
    if (!ok) {
        const key = JSON.stringify(record);
        if (!reported.has(key)) {
            reported.add(key);
            console.error('colourKind: ignoring a colour record of unknown shape', record);
        }
        return null;
    }
    return record;
};

/**
 * THE resolver: the colour answer for a stream from the best evidence there
 * is. `remembered` is the store's record for this file (measured or probed),
 * `text` the release text. Returns
 * `{ kind, formats, dvProfile, source, hdr }` where `hdr` is true / false /
 * null (unknown).
 */
const resolveColour = ({ remembered, text }) => {
    const record = checkRemembered(remembered);
    if (record !== null) {
        return {
            kind: record.kind,
            formats: [record.kind],
            dvProfile: record.kind === 'dv' && Number.isInteger(record.dvProfile) ? record.dvProfile : null,
            source: record.source,
            hdr: HDR_KINDS.has(record.kind),
        };
    }
    const named = nameEvidence(text);
    if (named.kind === null) {
        return { kind: null, formats: [], dvProfile: null, source: 'none', hdr: null };
    }
    return {
        kind: named.kind,
        formats: named.formats,
        dvProfile: null,
        source: 'named',
        hdr: HDR_KINDS.has(named.kind),
    };
};

const SHORT = { dv: 'DV', hdr10plus: 'HDR10+', hdr10: 'HDR10', hlg: 'HLG', hdr: 'HDR' };

/**
 * How the format reads in a release line: 'Dolby Vision', 'DV / HDR10',
 * 'HDR10+', 'HLG', ... SDR and unknown have no label (the line shows the
 * codec instead).
 */
const colourLabel = (answer) => {
    const formats = (answer && Array.isArray(answer.formats) ? answer.formats : []).filter((kind) => kind !== 'sdr');
    if (formats.length === 0) return null;
    if (formats.length === 1) return formats[0] === 'dv' ? 'Dolby Vision' : SHORT[formats[0]];
    return formats.map((kind) => SHORT[kind]).join(' / ');
};

/**
 * The colour as a line of its own says it (the stream info window, the
 * player's stats): 'SDR', 'HDR10', 'Dolby Vision, profile 8', ... Null when
 * the answer knows no kind.
 */
const colourName = (answer) => {
    if (!answer || !answer.kind) return null;
    if (answer.kind === 'sdr') return 'SDR';
    if (answer.kind === 'dv' && Number.isInteger(answer.dvProfile)) return `Dolby Vision, profile ${answer.dvProfile}`;
    return colourLabel(answer);
};

/**
 * The colour store's key for a torrent file: `<infohash>/<fileIdx>`, with
 * -1 for a stream that names no file (the player opens it as `/<ih>/-1`, the
 * engine's main-file pick, and the store records that alias too). Null for a
 * stream that is not a torrent: a URL is not a stable identity of content
 * (debrid links are signed per request; one URL can serve other bytes), so
 * direct streams rely on their name alone.
 */
const colourKey = (stream) => {
    if (!stream || typeof stream.infoHash !== 'string' || !/^[0-9a-f]{40}$/i.test(stream.infoHash)) {
        return null;
    }
    const idx = stream.fileIdx;
    const file = typeof idx === 'number' && Number.isInteger(idx) && idx >= 0 ? idx : -1;
    return `${stream.infoHash.toLowerCase()}/${file}`;
};

/**
 * A torrent stream's own trackers, as its play would announce to them: the
 * addon's `sources` (the core serializes them as `announce`), `tracker:`
 * prefix dropped, `dht:` entries left out (they name no tracker). A probe
 * of the stream passes these on so it finds the peers the play would.
 */
const streamTrackers = (stream) => {
    const sources = stream && Array.isArray(stream.announce) ? stream.announce : [];
    return sources
        .filter((source) => typeof source === 'string' && !source.startsWith('dht:'))
        .map((source) => (source.startsWith('tracker:') ? source.slice('tracker:'.length) : source));
};

module.exports = { KINDS, nameEvidence, streamText, resolveColour, colourLabel, colourName, colourKey, streamTrackers };
