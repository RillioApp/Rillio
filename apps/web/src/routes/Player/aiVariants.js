// Copyright (C) 2017-2026 Smart code 203358507

// AI subtitles' variants: one transcript per audio track of the file.
//
// A transcript is of ONE audio track (the shell keys it by stream and mpv
// track id, src-tauri transcribe.rs), and which track it is made from is the
// viewer's choice, separate from the track they hear: hear Japanese while
// reading the transcript of the English track. So the AI entry of the
// subtitles menu has variants, one per audio track added, each labelled by
// its track ("From English audio"); the selected variant is the one shown and
// the one generating (one engine run at a time, the others keep their lines).
//
// The rules, each pinned in tests/aiVariants.spec.js:
//   1. Picking AI with no variant yet adds the PLAYING audio track and
//      selects it; picking it again comes back to the selected variant.
//   2. Selecting a variant never changes the audio heard.
//   3. The "+" picker offers the tracks not added yet.
//   4. Switching the playing audio track changes NOTHING here: the selected
//      variant stays (what is on screen does not change under the viewer's
//      eyes because of an unrelated menu), and the new playing track is
//      offered by the "+" picker.
//   5. The series remembers "AI" and the variant's audio language; the next
//      episode starts from its track in that language, or from the playing
//      track when it has none.
//
// Plain CommonJS so jest requires it directly; language equivalence is
// injected (smartTracks.langMatches in the app).

const { trackLanguage } = require('./subtitleChoice');

/**
 * mpv's audio track id from the player's selected audio track id (ShellVideo
 * reports `EMBEDDED_<aid>`); null when there is none, or mpv has not picked
 * one yet ("auto", "no").
 * @param {unknown} id
 * @returns {number | null}
 */
const audioTrackAid = (id) => {
    const match = typeof id === 'string' ? /^EMBEDDED_(\d+)$/.exec(id) : null;
    const aid = match ? Number(match[1]) : null;
    return aid !== null && aid > 0 ? aid : null;
};

const EMPTY = Object.freeze({ variants: Object.freeze([]), selected: null });

/**
 * The variants after an action.
 *   { type: 'pick-ai', playing }: the AI language row (rule 1);
 *   { type: 'select', aid }: a variant row;
 *   { type: 'add', aid }: a track from the "+" picker, added and selected;
 *   { type: 'playing-changed', aid }: the audio heard changed (rule 4);
 *   { type: 'reset' }: another stream.
 * Returns the same object when nothing changes.
 */
const reduceVariants = (state, action) => {
    switch (action.type) {
        case 'pick-ai': {
            if (state.selected !== null) return state;
            if (action.playing === null || action.playing === undefined) return state;
            return {
                variants: state.variants.includes(action.playing) ? state.variants : [...state.variants, action.playing],
                selected: action.playing,
            };
        }
        case 'select': {
            if (!state.variants.includes(action.aid) || state.selected === action.aid) return state;
            return { ...state, selected: action.aid };
        }
        case 'add': {
            if (typeof action.aid !== 'number') return state;
            const variants = state.variants.includes(action.aid) ? state.variants : [...state.variants, action.aid];
            return variants === state.variants && state.selected === action.aid ? state : { variants, selected: action.aid };
        }
        case 'playing-changed':
            return state;
        case 'reset':
            return EMPTY;
        default:
            throw new Error(`aiVariants: unknown action ${JSON.stringify(action)}`);
    }
};

/**
 * How a variant reads: its audio track's language, or its position among
 * the audio tracks when it carries none ("From audio track 2").
 * @returns {{ aid: number, language: string | null, number: number }}
 */
const describeVariant = (audioTracks, aid) => {
    const tracks = Array.isArray(audioTracks) ? audioTracks : [];
    const index = tracks.findIndex((track) => audioTrackAid(track.id) === aid);
    return {
        aid,
        language: index === -1 ? null : trackLanguage(tracks[index]),
        number: index === -1 ? aid : index + 1,
    };
};

/** The variant rows, in the order they were added. */
const variantRows = (audioTracks, variants) => variants.map((aid) => describeVariant(audioTracks, aid));

/** What the "+" picker offers: the audio tracks not added yet (rule 3). */
const addableTracks = (audioTracks, variants) => (Array.isArray(audioTracks) ? audioTracks : [])
    .map((track) => audioTrackAid(track.id))
    .filter((aid) => aid !== null && !variants.includes(aid))
    .map((aid) => describeVariant(audioTracks, aid));

/** The series record for an AI variant (rule 5; core SubtitleChoice::Ai). */
const aiChoice = (audioTracks, aid) => ({ kind: 'ai', audioLanguage: describeVariant(audioTracks, aid).language });

/**
 * The track a remembered AI choice generates from on a new episode: its
 * audio track in the remembered language, else the playing one (rule 5).
 * null while neither is known yet.
 */
const variantForChoice = ({ audioTracks, audioLanguage, playing, langEquals }) => {
    if (typeof audioLanguage === 'string') {
        const match = (Array.isArray(audioTracks) ? audioTracks : [])
            .find((track) => audioTrackAid(track.id) !== null && trackLanguage(track) !== null && langEquals(trackLanguage(track), audioLanguage));
        if (match) return audioTrackAid(match.id);
    }
    return playing ?? null;
};

/**
 * The subtitles menu's Languages column, top to bottom: AI pinned first
 * (where the shell can run it), then Off, then the file's languages.
 * @returns {Array<{ kind: 'ai' } | { kind: 'off' } | { kind: 'lang', lang: string }>}
 */
const languageColumn = (languages, aiSupported) => [
    ...(aiSupported ? [{ kind: 'ai' }] : []),
    { kind: 'off' },
    ...languages.map((lang) => ({ kind: 'lang', lang })),
];

/**
 * The spoken language each variant's lines are labelled with, after one
 * batch of lines. Every batch carries the shell's CURRENT word on it (the
 * language's code), or null while it has none: an untagged track before its
 * vote, or a track whose tag its regions overruled, until the vote locks.
 * So null clears the label: keeping the last one kept a dropped tag's
 * language on lines that were not in it (review 0.1.55 round 2 P3-3).
 * @param {Map<number, string>} labels by audio track
 * @param {number} aid the batch's audio track
 * @param {string | null} language the batch's language
 * @returns {Map<number, string>}
 */
const withSpokenLanguage = (labels, aid, language) => {
    const next = new Map(labels);
    if (typeof language === 'string') next.set(aid, language);
    else next.delete(aid);
    return next;
};

// Where translation plugs in (not built: recognition only). A target here
// would become a "Translate to:" section of the "+" picker and a variant of
// its own; until a translator exists the list is empty and the picker shows
// no dead option.
const TRANSLATION_TARGETS = Object.freeze([]);

/**
 * How a variant's last layout went, shown next to it in the menu (review
 * round 4: a layout error that repeats must not freeze the track behind one
 * toast, nor a dropped sentence stay in the console): `error`, the message
 * while its layout fails (its last good layout stays shown), null once one
 * succeeds; `dropped`, the malformed sentences its layout leaves out.
 */
const LAYOUT_OK = Object.freeze({ error: null, dropped: 0 });

/**
 * The layout state after a layout of variant `aid`: `error` its message or
 * null; `dropped` the count it left out, or null when it could not count (a
 * failed layout), keeping the last one. The same Map when nothing changed.
 */
const withLayoutResult = (state, aid, { error, dropped }) => {
    const known = state.get(aid) || LAYOUT_OK;
    const next = { error, dropped: dropped === null ? known.dropped : dropped };
    if (next.error === known.error && next.dropped === known.dropped) return state;
    return new Map(state).set(aid, next.error === null && next.dropped === 0 ? LAYOUT_OK : next);
};

/** The variant rows with their layout state (`layout`). */
const withLayoutState = (rows, state) => rows.map((row) => ({ ...row, layout: state.get(row.aid) || LAYOUT_OK }));

module.exports = {
    withLayoutResult,
    withLayoutState,
    LAYOUT_OK,
    audioTrackAid,
    reduceVariants,
    variantRows,
    addableTracks,
    aiChoice,
    variantForChoice,
    languageColumn,
    withSpokenLanguage,
    EMPTY_VARIANTS: EMPTY,
    TRANSLATION_TARGETS,
};
