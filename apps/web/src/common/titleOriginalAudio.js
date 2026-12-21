// Copyright (C) 2017-2026 Smart code 203358507

// The original audio language the stream ranking decided for each title
// (streamAudio.titleOriginalOf: Japanese for an anime title), remembered so
// the player, which sees only the one stream it plays and the title's id,
// picks the same track in Original mode. The ranking decides it over all of
// a title's releases (a Cinemeta anime is anime because most of its
// releases are); a "Dual Audio" release from a western tracker says nothing
// of it on its own.
//
// A derived cache, rebuilt by every visit to a title's streams: per profile
// (common/profileStorage, through common/wantedStreamAudio.ts), bounded to
// MAX_TITLES (the oldest goes first) and versioned. A stored value this
// build cannot read throws (the caller logs it, plays the file's default
// track, and leaves the value for a newer build); it never stops playback.
//
// Plain CommonJS (jest requires it directly: tests/streamAudio.spec.js).

const VERSION = 1;
const MAX_TITLES = 500;
const LANG = /^[a-z]{3}$/;

const fail = (why) => {
    throw new Error(`titleOriginalAudio: ${why}`);
};

/** The stored titles, { metaId: { lang, at } }; {} when nothing is stored. Throws on anything else. */
const readTitleOriginals = (raw) => {
    if (raw === null || raw === undefined) return {};
    let parsed;
    try {
        parsed = JSON.parse(raw);
    } catch (error) {
        return fail(`not JSON: ${String(error)}`);
    }
    if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) fail(`not an object: ${String(raw).slice(0, 80)}`);
    if (parsed.version !== VERSION) fail(`unknown version ${JSON.stringify(parsed.version)}`);
    const titles = parsed.titles;
    if (titles === null || typeof titles !== 'object' || Array.isArray(titles)) fail('no titles');
    for (const [metaId, entry] of Object.entries(titles)) {
        const valid = entry !== null && typeof entry === 'object' && typeof entry.lang === 'string' && LANG.test(entry.lang) &&
            typeof entry.at === 'number' && Number.isFinite(entry.at);
        if (!valid) fail(`malformed entry for ${metaId}: ${JSON.stringify(entry)}`);
    }
    return titles;
};

/** The titles with `metaId`'s original set to `lang` at `now` (null forgets it), at most MAX_TITLES. */
const withTitleOriginal = (titles, metaId, lang, now) => {
    const next = { ...titles };
    delete next[metaId];
    if (lang !== null) next[metaId] = { lang, at: now };
    const ids = Object.keys(next);
    if (ids.length > MAX_TITLES) {
        ids.sort((a, b) => next[a].at - next[b].at)
            .slice(0, ids.length - MAX_TITLES)
            .forEach((id) => { delete next[id]; });
    }
    return next;
};

const writeTitleOriginals = (titles) => JSON.stringify({ version: VERSION, titles });

module.exports = { readTitleOriginals, withTitleOriginal, writeTitleOriginals, MAX_TITLES, VERSION };
