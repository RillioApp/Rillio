// Copyright (C) 2017-2026 Smart code 203358507

// The viewer's subtitle choice, remembered per series and matched against the
// next episode's tracks "as best as we can".
//
// The record lives in the core's per-stream state (StreamItemState
// .subtitleChoice, crates/core types/streams/streams_item.rs), which carries
// it to every later episode of the series whatever source that episode plays
// from. This module owns its shape and the matching; useSubtitles owns WHEN
// to record (only an explicit pick in the menu or the toggle shortcut) and
// when to apply.
//
// A choice is { kind: 'off' }, { kind: 'ai', audioLanguage } (AI subtitles
// from the audio track in that language, see aiVariants.js), or
// { kind: 'track', language, embedded, forced, hearingImpaired, titleWords }:
// the track described by its traits, never by its id (ids are per file, the
// next episode's file has its own).
//
// Plain CommonJS so jest requires it directly (tests/subtitleChoice.spec.js);
// language equivalence is injected (smartTracks.langMatches in the app) so
// there is one owner of "is 'en' the same language as 'eng'".

// The bridge's stand-in language for an embedded track that carries none
// (packages/video ShellVideo: 'Track 3'). It names a position, not a language.
const PSEUDO_LANGUAGE = /^track\s*\d+$/i;

// Title words that are traits, not names: recorded as flags, so they are not
// also counted as distinguishing words.
const FORCED_WORDS = /\bforced\b/i;
const HEARING_IMPAIRED_WORDS = /\b(sdh|cc|hearing[\s-]?impaired)\b/i;
// "HI" is the common short tag for hearing impaired, but lowercase "hi" is
// Hindi's language code; only the uppercase tag counts.
const HEARING_IMPAIRED_TAG = /\bHI\b/;
const TRAIT_WORDS = new Set(['forced', 'sdh', 'cc', 'hi', 'hearing', 'impaired']);

const isUrl = (text) => /^[a-z][a-z0-9+.-]*:\/\//i.test(text);

// The language a track really carries, or null.
const trackLanguage = (track) => {
    const lang = track !== null && typeof track === 'object' ? track.lang : null;
    return typeof lang === 'string' && lang.trim().length > 0 && !PSEUDO_LANGUAGE.test(lang.trim()) ? lang.trim() : null;
};

// The human text a track carries: mpv's title (ShellVideo `title`) and the
// label, never a url (addon tracks fall back to their url as a label).
const trackText = (track) => [track.title, track.label]
    .filter((text) => typeof text === 'string' && text.length > 0 && !isUrl(text))
    .join(' ');

const titleWordsOf = (text) => [...new Set(text.toLowerCase().split(/[^\p{L}\p{N}]+/u)
    .filter((word) => word.length > 1 && !TRAIT_WORDS.has(word)))];

/** The traits of a track, as a choice record (what is persisted). */
const describeTrack = (track, embedded) => {
    const text = trackText(track);
    return {
        kind: 'track',
        language: trackLanguage(track),
        embedded: embedded === true,
        forced: track.forced === true || FORCED_WORDS.test(text),
        hearingImpaired: track.hearingImpaired === true || HEARING_IMPAIRED_WORDS.test(text) || HEARING_IMPAIRED_TAG.test(text),
        titleWords: titleWordsOf(text),
    };
};

const OFF = Object.freeze({ kind: 'off' });

/**
 * A stored choice, checked. Returns { choice, problem }: choice is null when
 * nothing usable was stored (no choice yet, or an unreadable one); problem
 * says why an unreadable one was dropped, for the caller to log.
 */
const readChoice = (raw) => {
    if (raw === null || raw === undefined) return { choice: null, problem: null };
    if (typeof raw !== 'object') return { choice: null, problem: `not an object: ${JSON.stringify(raw)}` };
    if (raw.kind === 'off') return { choice: OFF, problem: null };
    if (raw.kind === 'ai') {
        // AI subtitles from the audio track in this language (aiVariants.js).
        const audioLanguage = typeof raw.audioLanguage === 'string' && raw.audioLanguage.length > 0 ? raw.audioLanguage : null;
        return { choice: { kind: 'ai', audioLanguage }, problem: null };
    }
    if (raw.kind !== 'track') return { choice: null, problem: `unknown kind: ${JSON.stringify(raw.kind)}` };
    const language = typeof raw.language === 'string' && raw.language.length > 0 ? raw.language : null;
    const titleWords = Array.isArray(raw.titleWords) ? raw.titleWords.filter((word) => typeof word === 'string') : [];
    if (language === null && titleWords.length === 0) {
        return { choice: null, problem: 'a track choice with neither a language nor title words' };
    }
    return {
        choice: {
            kind: 'track',
            language,
            embedded: raw.embedded === true,
            forced: raw.forced === true,
            hearingImpaired: raw.hearingImpaired === true,
            titleWords,
        },
        problem: null,
    };
};

const overlap = (a, b) => a.filter((word) => b.includes(word)).length;

// How well a candidate fits the choice, as a tuple compared left to right
// (lexicographic, so no weight can let a lesser trait outvote a greater one):
//   language: 2 = the same language code, 1 = a code missing on one side but
//             a title word in common (a title-only track), else not a
//             candidate;
//   then each trait equal: forced first (partial vs full subtitles changes
//   what is on screen the most), hearing impaired, embedded vs addon;
//   then how many title words the two share.
const fitOf = (choice, candidate, langEquals) => {
    const traits = describeTrack(candidate.track, candidate.embedded);
    let language = 0;
    if (traits.language !== null && choice.language !== null) {
        language = langEquals(traits.language, choice.language) ? 2 : 0;
    } else if (overlap(traits.titleWords, choice.titleWords) > 0) {
        // One side has no language code: a title word in common ("English")
        // is the only evidence there is.
        language = 1;
    }
    if (language === 0) return null;
    return {
        exact: traits.forced === choice.forced &&
            traits.hearingImpaired === choice.hearingImpaired &&
            traits.embedded === choice.embedded,
        key: [
            language,
            traits.forced === choice.forced ? 1 : 0,
            traits.hearingImpaired === choice.hearingImpaired ? 1 : 0,
            traits.embedded === choice.embedded ? 1 : 0,
            overlap(traits.titleWords, choice.titleWords),
        ],
    };
};

const compareKeys = (a, b) => {
    for (let i = 0; i < a.length; i += 1) {
        if (a[i] !== b[i]) return a[i] - b[i];
    }
    return 0;
};

/**
 * The best track for a remembered choice.
 *
 * candidates: [{ track, embedded }] (embedded tracks first, then addon ones;
 * on a tie the earlier wins, so the container's own order is the last word).
 * Returns { kind: 'off' } | { kind: 'track', track, embedded, exact } |
 * { kind: 'none' } (nothing in this episode fits: the global default applies).
 */
const matchChoice = (choice, candidates, langEquals) => {
    if (choice === null) return { kind: 'none' };
    if (choice.kind === 'off') return { kind: 'off' };
    let best = null;
    for (const candidate of candidates) {
        const fit = fitOf(choice, candidate, langEquals);
        if (fit !== null && (best === null || compareKeys(fit.key, best.fit.key) > 0)) {
            best = { candidate, fit };
        }
    }
    return best === null ?
        { kind: 'none' }
        :
        { kind: 'track', track: best.candidate.track, embedded: best.candidate.embedded, exact: best.fit.exact };
};

/**
 * What the player should show by default for a freshly loaded stream, in
 * order of authority:
 *   1. the track saved for THIS source (savedTrack, by id: the core keeps it
 *      only for the same stream, or an embedded one in the same binge group);
 *   2. the series choice (choice): off, or the closest track;
 *   3. the global subtitles language (globalLang, null = subtitles off), via
 *      pickByLanguage (smartTracks.pickSubtitlesTrack in the app).
 *
 * Returns { action: 'off' } | { action: 'select', embedded, id } |
 * { action: 'ai', audioLanguage } | { action: 'wait' }, each with `final`:
 * whether this answer can no longer improve as more tracks arrive (addon
 * tracks load after the embedded ones). A non-final answer is applied and
 * re-decided on the next track change. 'ai' is final here; the caller
 * starts it once the audio tracks are known.
 */
const decideDefault = ({ savedTrack, choice, globalLang, embeddedTracks, extraTracks, langEquals, pickByLanguage }) => {
    if (savedTrack && typeof savedTrack.id === 'string') {
        const list = savedTrack.embedded ? embeddedTracks : extraTracks;
        const track = list.find((candidate) => candidate.id === savedTrack.id);
        if (track !== undefined) {
            return { action: 'select', embedded: savedTrack.embedded === true, id: track.id, final: true };
        }
    }
    // The saved track may still be on its way (addon tracks load late): then
    // nothing below is final.
    const awaitingSaved = Boolean(savedTrack && typeof savedTrack.id === 'string');

    // An explicit AI pick outranks the tracks the file offers, as Off does.
    if (choice !== null && choice.kind === 'ai' && !awaitingSaved) {
        return { action: 'ai', audioLanguage: choice.audioLanguage, final: true };
    }

    const candidates = embeddedTracks.map((track) => ({ track, embedded: true }))
        .concat(extraTracks.map((track) => ({ track, embedded: false })));
    const matched = matchChoice(choice, candidates, langEquals);
    if (matched.kind === 'off') {
        return { action: 'off', final: !awaitingSaved };
    }
    if (matched.kind === 'track') {
        return { action: 'select', embedded: matched.embedded, id: matched.track.id, final: matched.exact && !awaitingSaved };
    }

    const hasChoice = choice !== null;
    if (globalLang === null) {
        return { action: 'off', final: !hasChoice && !awaitingSaved };
    }
    const embedded = pickByLanguage(embeddedTracks, globalLang);
    if (embedded) {
        return { action: 'select', embedded: true, id: embedded.id, final: !hasChoice && !awaitingSaved };
    }
    const extra = pickByLanguage(extraTracks, globalLang);
    if (extra) {
        return { action: 'select', embedded: false, id: extra.id, final: false };
    }
    return { action: 'wait', final: false };
};

/**
 * Whether AI subtitles may start on their own for a stream: only when it
 * offers no track at all, the viewer wants subtitles (a global language),
 * and the series choice is not "Off" (an explicit Off outranks the global
 * language here exactly as it does for the default track). A series choice
 * of AI starts through decideDefault instead (from its remembered audio
 * language), so not here as well.
 */
const mayAutoGenerate = ({ hasTracks, globalLang, choice }) =>
    !hasTracks && globalLang !== null && !(choice !== null && (choice.kind === 'off' || choice.kind === 'ai'));

// The audio side of the series memory is the picked track's language
// (StreamItemState.audioLanguage). A track that carries no language is still
// an explicit pick: it is recorded as ISO 639-2 "und" (undetermined), so the
// series' older language does not come back on the next episode (the core
// carries the newest recorded value; a missing one would let an older pick
// win). "und" asks for nothing: the global audio language applies.
const AUDIO_UNDETERMINED = 'und';

/** What an explicit audio pick records for the series. */
const audioLanguageRecord = (track) => trackLanguage(track) ?? AUDIO_UNDETERMINED;

/**
 * The series audio language to prefer, from the stored record: null when
 * there is none, it is unreadable (logged by the caller via `problem`), or
 * the last pick carried no language.
 */
const readAudioLanguage = (raw) => {
    if (raw === null || raw === undefined) return { language: null, problem: null };
    if (typeof raw !== 'string' || raw.trim().length === 0) return { language: null, problem: `not a language: ${JSON.stringify(raw)}` };
    return { language: raw === AUDIO_UNDETERMINED ? null : raw, problem: null };
};

module.exports = {
    describeTrack,
    readChoice,
    matchChoice,
    decideDefault,
    mayAutoGenerate,
    trackLanguage,
    audioLanguageRecord,
    readAudioLanguage,
    AUDIO_UNDETERMINED,
    OFF,
};
