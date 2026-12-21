// Copyright (C) 2017-2026 Smart code 203358507

// The original audio language the stream ranking decided for each title
// (streamAudio.titleOriginalOf: Japanese for an anime title), remembered so
// the player, which sees only the one stream it plays and the title's id,
// picks the same track in Original mode. The ranking decides it over all of
// a title's releases (a Cinemeta anime is anime because most of its
// releases are); a "Dual Audio" release from a western tracker says nothing
// of it on its own.
//
// So a decision counts only over the full set (sampleSize: every addon in,
// no addon filter), and stands until a decision over as many streams or
// more replaces it: an addon that answers alone, or one that failed this
// time, never forgets (nor changes) what the full set decided. "No
// original" is a decision too, kept the same way.
//
// A derived cache, rebuilt by every visit to a title's streams: per profile
// (common/profileStorage, through common/wantedStreamAudio.ts), bounded to
// MAX_TITLES (the least recently decided goes first) and versioned. A store
// this build cannot read is reported once (the player then plays the file's
// default track); one of this version is then written fresh, one of a newer
// version is left for that build. It never stops playback.
//
// Plain CommonJS (jest requires it directly: tests/streamAudio.spec.js).

// The per-profile storage key (also cleared by "Clear data": core/Error).
const TITLE_ORIGINAL_KEY = 'rillio.titleOriginalAudio';
const VERSION = 1;
const MAX_TITLES = 500;
const LANG = /^[a-z]{3}$/;

const fail = (why, newer = false) => {
    const error = new Error(`titleOriginalAudio: ${why}`);
    error.newerVersion = newer;
    throw error;
};

/** The stored titles, { metaId: { lang, n, at } }; {} when nothing is stored. Throws on anything else. */
const readTitleOriginals = (raw) => {
    if (raw === null || raw === undefined) return {};
    let parsed;
    try {
        parsed = JSON.parse(raw);
    } catch (error) {
        return fail(`not JSON: ${String(error)}`);
    }
    if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) fail(`not an object: ${String(raw).slice(0, 80)}`);
    if (typeof parsed.version === 'number' && parsed.version > VERSION) fail(`version ${parsed.version} is newer than ${VERSION}`, true);
    if (parsed.version !== VERSION) fail(`unknown version ${JSON.stringify(parsed.version)}`);
    const titles = parsed.titles;
    if (titles === null || typeof titles !== 'object' || Array.isArray(titles)) fail('no titles');
    for (const [metaId, entry] of Object.entries(titles)) {
        const valid = entry !== null && typeof entry === 'object' &&
            (entry.lang === null || (typeof entry.lang === 'string' && LANG.test(entry.lang))) &&
            Number.isInteger(entry.n) && entry.n > 0 &&
            typeof entry.at === 'number' && Number.isFinite(entry.at);
        if (!valid) fail(`malformed entry for ${metaId}: ${JSON.stringify(entry)}`);
    }
    return titles;
};

/**
 * The titles with `metaId`'s decision `lang` (null: no original) over `n`
 * streams at `now`, unless a decision over more streams stands; at most
 * MAX_TITLES.
 */
const withTitleOriginal = (titles, metaId, lang, n, now) => {
    const stored = titles[metaId];
    if (stored !== undefined && stored.n > n) return titles;
    const next = { ...titles, [metaId]: { lang, n, at: now } };
    const ids = Object.keys(next);
    if (ids.length > MAX_TITLES) {
        ids.sort((a, b) => next[a].at - next[b].at)
            .slice(0, ids.length - MAX_TITLES)
            .forEach((id) => { delete next[id]; });
    }
    return next;
};

const writeTitleOriginals = (titles) => JSON.stringify({ version: VERSION, titles });

/**
 * How many streams a decision is made over: the streams shown, when they are
 * the full set (no addon still loading, no addon filter); null otherwise.
 */
const sampleSize = ({ streams, addonsLoading, allAddons }) =>
    (addonsLoading === 0 && allAddons && streams.length > 0 ? streams.length : null);

/**
 * The store over its storage: `load()` the raw text or null, `save(raw)`,
 * `report(message, error)` (said once per store), `now()`.
 */
const createTitleOriginals = ({ load, save, report, now }) => {
    let reported = false;
    // { titles, writable }: an unreadable store reads as empty; it is
    // written fresh unless a newer build wrote it.
    const open = () => {
        try {
            return { titles: readTitleOriginals(load()), writable: true };
        } catch (error) {
            if (!reported) {
                reported = true;
                report(error.newerVersion ?
                    'titleOriginalAudio: the remembered original languages are from a newer build; left as they are' :
                    'titleOriginalAudio: the remembered original languages could not be read; starting them afresh', error);
            }
            return { titles: {}, writable: !error.newerVersion };
        }
    };
    return {
        read: (metaId) => {
            const entry = open().titles[metaId];
            return entry === undefined ? null : entry.lang;
        },
        remember: (metaId, lang, n) => {
            const { titles, writable } = open();
            if (!writable) return;
            const next = withTitleOriginal(titles, metaId, lang, n, now());
            if (next !== titles) save(writeTitleOriginals(next));
        },
    };
};

module.exports = { TITLE_ORIGINAL_KEY, readTitleOriginals, withTitleOriginal, writeTitleOriginals, sampleSize, createTitleOriginals, MAX_TITLES, VERSION };
