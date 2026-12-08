// Copyright (C) 2017-2026 Smart code 203358507

// THE layout of AI subtitles: the one place recognized sentences become cues
// (which words go on screen together, where a cue's lines break, how long it
// stays up). The shell sends sentences with their timing evidence (the
// speech span the recognizer heard them in, where speech resumed inside it,
// transcribe.rs `Sentence`) and stores them raw; layout happens here, where
// the language shown and the viewer's settings are known, so a settings
// change re-lays-out a cached transcript with no re-recognition, and a
// translated sentence (a later release) is laid out in ITS language.
//
// The rules and every number are the published standards', read for this
// (docs/subtitles/standards-research.md, "Recommended Rillio defaults"):
// - at most `lines` lines of `lineLength` characters (Netflix English 42;
//   CJK 16 at 42, scaled with the viewer's choice), each no wider than the
//   box on screen in the font shown (so the browser never wraps a line into
//   a third), never over 7 s;
// - a long sentence splits into cues at the best places: sentence ends,
//   then clause punctuation, then before a conjunction or a preposition;
//   never inside a pair the rules tables protect (subtitleLayoutRules.js);
// - a cue's lines: one if it fits, else two, broken by the same grammar
//   first and then by shape (bottom-heavy, never one or two words alone on
//   top);
// - a cue starts with its speech and ends at the latest of its speech end
//   + 500 ms, its start + its reading time at the viewer's speed, and its
//   start + 1 s; but no later than its speech end + 1.5 s and its start +
//   7 s, and the next cue's start minus two frames; a gap under 500 ms to
//   the next cue is closed to two frames (standards-research.md 5.1
//   Lead-out, 5.2 Step 4). The parts of one sentence so cover its speech.
// - a speech span far longer than its text could take to say (music the
//   voice detector kept) is split and its parts timed as if the text took
//   at most the slowest speech, never less than up to the place speech last
//   resumes in it; but its last cue stays up to the span's own end: where in
//   the span the words are is not known, and a cue never leaves while its
//   speech may still be going.
// - CJK text is broken at guessed word edges (no word segmenter): a run of
//   hiragana can still break inside a word (standards-research.md 5.2).
//
// TIMING INSIDE A SENTENCE IS AN ESTIMATE until word-level timing exists:
// the recognizer gives none, so a part of a sentence is timed by its share
// of the sentence's characters (the practice of subtitle tools without word
// times, Subtitle Edit's SplitLongLinesHelper), moved to a place speech
// resumes inside the sentence when that place is nearer its share than any
// other part's. Speech rate varies and short pauses are invisible to it.
// Because every part of a sentence gets the same characters per second, the
// reading speed cannot change WHERE a sentence splits, only how long its
// cues stay up.

const { rulesFor, scriptOfLanguage } = require('./subtitleLayoutRules');

/** Characters per second a viewer reads (Latin script), per setting. */
const READING_SPEEDS = Object.freeze({ slow: 13, standard: 17, fast: 20 });
/** The viewer's line length in Latin characters. */
const LINE_LENGTH = Object.freeze({ min: 32, max: 50 });
/** How many lines a cue may have. */
const LINE_COUNTS = Object.freeze([1, 2]);
/** The standard Latin line (Netflix English), the default line length. */
const STANDARD_LINE = 42;
/**
 * What is done with a sentence heard in another language than the track's
 * (transcribe.rs `Sentence::language`: a song in Japanese over an English
 * film): shown in its language, or hidden. Michael 2026-12-08: "lets make it
 * a setting, lets show them its interesting".
 */
const OTHER_LANGUAGES = Object.freeze(['show', 'hide']);
/**
 * `showFillers`: whether sentences the shell marked fillers alone ("Hmm.",
 * "嗯。", transcribe.rs `Sentence::filler`, fillers.rs) are shown. On by
 * default (Michael 2026-12-08: "Show sounds like hmm and uh").
 * `otherLanguages`: one of OTHER_LANGUAGES.
 */
const DEFAULT_LAYOUT = Object.freeze({ readingSpeed: 'standard', lineLength: STANDARD_LINE, lines: 2, showFillers: true, otherLanguages: 'show' });

/** Never longer on screen (Netflix, Prime Video, ESIST). */
const MAX_CUE_MS = 7000;
/** At least this long when the next cue allows (ESIST, Subtitle Edit). */
const MIN_CUE_MS = 1000;
/** The floor of the floor (Netflix's 20 frames at 24 fps): splitting avoids parts shorter than this. */
const SHORTEST_PART_MS = 833;
/** Out-time after the speech ends (Netflix: at least half a second). */
const LEAD_OUT_MS = 500;
/** The longest a line hangs past its speech, to be read or to reach the minimum (BBC: at most 1.5 s). */
const LONGEST_HANG_MS = 1500;
/**
 * The slowest a sentence is said, per script, in that script's characters a
 * second (widthOf). A speech span longer than its text takes at this rate
 * holds something else the voice detector kept (music, noise): the
 * sentence's parts are split and timed inside that time from the span's
 * start, though never short of the word said where speech last resumes in
 * it (`onsets`, SHORTEST_WORD_MS). So a short line whose saying time, and
 * the time up to its last onset, fit a cue's 7 s is one cue, not fragments
 * spread over the music; one whose last onset is further in is still split
 * there (Tomb Raider 18:37.92, あったぞ。 with onsets up to 9.6 s into an
 * 11.4 s span: あった / ぞ。). An estimate, like all timing inside a span,
 * until word-level timing exists.
 *
 * It does NOT end the sentence's speech: the last part stays up to the
 * span's end (layoutSentence). Michael on 0.1.56: "now sometimes they
 * disappear before a sentence was finished". Where in a span the words are
 * is not known: the other sound is before them as often as after (0.1.55,
 * Tomb Raider: 41 cues began on music or noise, 20 held on after the voice
 * at the region's end, docs/subtitles/timing-findings-0155.md). Ending the
 * speech here cut 11 of Tomb Raider's 359 cues more than 200 ms before
 * their span's end, 5 of them with the dialogue stem still voiced 300 ms+
 * after the cue left; in そんな。 and あったぞ。 the line itself was said
 * after its cue had gone (measured 2026-12-08: this layout over the two
 * films' replayed sentences, against the dialogue references below). Holding to the
 * span's end (within 7 s and 1.5 s past it) costs 2 cues up over 1.5 s
 * after the voice (17 to 19) and 7 s more on screen without voice over the
 * 22-minute episode; Sintel is unchanged.
 *
 * Measured, not guessed (review round 2: the earlier 5 Latin, a third of
 * conversational English, cut 19 of Sintel's 61 sentences and 25 of Tomb
 * Raider's 356 while the voice was still going). Over the two films the
 * AI subtitles were replayed on, each sentence the dialogue audio confirms
 * as voiced (the centre channel of Sintel's 5.1 mix, 8 dB over the others;
 * the vocals stem of Tomb Raider; voiced for at least half the time from
 * the sentence's start to its last voiced moment), its width over that
 * time, 2nd percentile:
 * - Latin, Sintel: 2.12 over 57 sentences (the slowest: "Skills." 1.97,
 *   "Scales." 2.08, "A dragon." 2.41, single words drawn out), rounded down
 *   to 2. It rests on 57 sentences of one film: its 2nd percentile is about
 *   the second slowest, so one more film could move it.
 * - Japanese, Tomb Raider: 1.61 over 331 sentences (every sentence of the
 *   Japanese track, Latin text in it counted the Japanese way as the layout
 *   does), rounded down to 1.6.
 * - Chinese, Korean: not measured; provisionally the Latin 2 scaled by
 *   their reading scale, like their reading speed.
 * At these the time they allow ends before the voice in 14 of the 388
 * voiced sentences, 5 of them by 100 ms or more (which is why it no longer
 * ends a cue).
 */
const SLOWEST_SPEECH_CPS = Object.freeze({ latin: 2, japanese: 1.6, chinese: 2 * 11 / 20, korean: 2 * 11 / 20 });
/**
 * The time a word said at a place speech resumes (an onset) takes, at the
 * least: the trim keeps the time its parts are split for this long past the
 * last onset, so a part can start there (review round 3: 哇！ ended on its
 * onset and had only the lead-out, back when the trim also ended the
 * speech). Measured on the same two films:
 * the sentences of one word (Latin) or at most three letters (Japanese)
 * the dialogue audio confirms as voiced, 52 of them, take 330 ms from their
 * start to their last voiced moment at the 10th percentile (median 650; the
 * shortest are あ。 210 and Ah. 230).
 */
const SHORTEST_WORD_MS = 330;
/** A gap to the next cue shorter than this is closed to the minimum gap (Netflix). */
const CHAIN_UNDER_MS = 500;
/** The minimum gap is two frames; 24 fps (83 ms) when the frame rate is unknown. */
const GAP_FRAMES = 2;
const DEFAULT_FRAME_RATE = 24;
/** A part starts at a place speech resumes only when that is this near its share. */
const ONSET_SNAP_MS = 2500;
/**
 * The CJK line at the standard Latin line (Netflix Simplified Chinese;
 * Japanese SDH); the viewer's line length scales it by the same ratio.
 */
const CJK_LINE_AT_STANDARD = 16;

// Per script: CJK counting and reading speed against Latin's. Japanese is
// read at 7 characters per second where English is read at 20 (Netflix
// Japanese SDH against English: "as spoken" subtitles are intralingual,
// closer to SDH), Chinese at 11 (Simplified Chinese SDH). Korean: Netflix's
// Korean page was not read; provisionally as Chinese.
const SCRIPTS = Object.freeze({
    latin: { cjk: false, readingScale: 1 },
    japanese: { cjk: true, readingScale: 7 / 20 },
    chinese: { cjk: true, readingScale: 11 / 20 },
    korean: { cjk: true, readingScale: 11 / 20 },
});

// Break costs, lower is better. Grammar outweighs shape (BBC 3.10; viewers
// prefer syntactic breaks, Gerber-Moron and Szarkowska 2018).
const COST = Object.freeze({
    sentence: 0,
    clause: 1,
    beforeConjunction: 4,
    beforePreposition: 5,
    // CJK, written without spaces: after a particle, before a function
    // word, at a change of script (subtitleLayoutRules.js), likely between
    // two words; anywhere else perhaps inside one.
    wordEdge: 3,
    cjk: 6,
    plain: 8,
    // A line starting with the particle of the word before (君のこと / を):
    // dearer than a break anywhere else in CJK text.
    beforeParticle: 10,
    leans: 14,
    // After a hyphen or a slash inside one word (tokenize): for a word wider
    // than the line; dearer than every other break but a protected pair
    // (binds), the last place to break.
    insideWord: 20,
    binds: 40,
});
/**
 * A break between two cues costs this many times the same break between two
 * lines of one cue: the viewer loses the first half before reading the
 * second, so where a sentence splits into cues matters most (BBC 3.9: each
 * subtitle "an integrated linguistic unit").
 */
const CUE_BREAK_WEIGHT = 3;
/** Each cue a sentence is split into (fewer cues when otherwise equal). */
const CUE_COST = 2;
/** A cue cut from a longer sentence with one or two words (CJK: under a third of a line). */
const FRAGMENT_COST = 6;
/** A part shorter than SHORTEST_PART_MS, and one shorter than MIN_CUE_MS. */
const FLASH_COST = 25;
const SHORT_COST = 8;
/** One or two words alone on a top line (Netflix: avoid). */
const LONELY_TOP_COST = 20;
/** Shape: a top line longer than the bottom, and one much shorter, per line length of difference. */
const TOP_HEAVY_COST = 6;
const BOTTOM_HEAVY_COST = 2;

const HAN = /\p{Script=Han}/u;
const KANA = /[\p{Script=Hiragana}\p{Script=Katakana}]/u;
const HANGUL = /\p{Script=Hangul}/u;
const LETTER = /\p{L}/u;
// A character a CJK line counts as 1 (Netflix Japanese: full-width 1,
// half-width 0.5): the CJK scripts and the full-width forms and punctuation.
const WIDE = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}　-〿！-｠￠-￦]/u;
// A character that is a word of its own: CJK writes no spaces between words.
const SOLO = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}]/u;
// CJK and full-width punctuation (、。「」 ！？ and the like).
const WIDE_MARK = /[、-〿！-｠]/u;
// Never at the start of a line: closing punctuation joins what it closes.
// (The full Japanese line-start rules, kinsoku, were not read for this,
// standards-research.md section 6: only punctuation is kept off a line's
// start here; small kana are not.)
const CLOSING = /[、。，．！？：；）」』】〕〉》…‥・ー,.!?:;)\]}”’%]/u;
// Never at the end of a line: an opening bracket or quote joins what follows.
const OPENING = /[（「『【〔〈《([{“‘]/u;
const SENTENCE_END = /[.?!。！？…‥]["'”’」』)）\]]*$/u;
const CLAUSE_END = /[,;:、，；：]["'”’」』)）\]]*$/u;
const DASH = /^[-‐–—]+$/u;
// After a hyphen or a slash between two letters or digits: inside a word.
const WORD_JOINT = /(?<=[\p{L}\p{N}][-‐/])(?=[\p{L}\p{N}])/u;
const ENDS_IN_JOINT = /[\p{L}\p{N}][-‐/]$/u;

const isString = (value) => typeof value === 'string';
const isTime = (value) => typeof value === 'number' && Number.isFinite(value);

const checkSettings = (settings) => {
    if (!settings || !Object.prototype.hasOwnProperty.call(READING_SPEEDS, settings.readingSpeed)) {
        throw new Error(`subtitleLayout: unknown reading speed ${JSON.stringify(settings && settings.readingSpeed)}`);
    }
    const { lineLength, lines } = settings;
    if (!Number.isInteger(lineLength) || lineLength < LINE_LENGTH.min || lineLength > LINE_LENGTH.max) {
        throw new Error(`subtitleLayout: line length ${JSON.stringify(lineLength)} is outside ${LINE_LENGTH.min}-${LINE_LENGTH.max}`);
    }
    if (!LINE_COUNTS.includes(lines)) {
        throw new Error(`subtitleLayout: ${JSON.stringify(lines)} lines is not one of ${LINE_COUNTS.join(', ')}`);
    }
    if (typeof settings.showFillers !== 'boolean') {
        throw new Error(`subtitleLayout: show fillers ${JSON.stringify(settings.showFillers)} is not true or false`);
    }
    if (!OTHER_LANGUAGES.includes(settings.otherLanguages)) {
        throw new Error(`subtitleLayout: other languages ${JSON.stringify(settings.otherLanguages)} is not one of ${OTHER_LANGUAGES.join(', ')}`);
    }
};

// The box on screen: the width a line may take and the cue's font to
// measure a text in, both px (withHTMLSubtitles' `extraSubtitlesFit`).
const checkFit = (fit) => {
    const ok = fit && isTime(fit.room) && fit.room >= 0 && typeof fit.measure === 'function';
    if (!ok) {
        throw new Error(`subtitleLayout: not a box to fit: ${JSON.stringify(fit)}`);
    }
    return fit;
};

// `filler` and `language` (a code, or null when the model named none) are
// required: a sentence without the marks is not guessed at.
const isSentence = (sentence) => Boolean(sentence) && isTime(sentence.startMs) && isTime(sentence.endMs) &&
    isString(sentence.text) && Array.isArray(sentence.onsets) && sentence.onsets.every(isTime) &&
    typeof sentence.filler === 'boolean' && (sentence.language === null || isString(sentence.language));

/**
 * Whether the viewer's settings show a sentence: fillers alone only while
 * `showFillers`; one heard in another language than the track's only while
 * `otherLanguages` is 'show'. A track or a sentence of no known language is
 * not compared.
 */
const isShown = (sentence, settings, language) => {
    if (sentence.filler && !settings.showFillers) return false;
    const other = language !== null && sentence.language !== null && sentence.language !== language;
    return !(other && settings.otherLanguages === 'hide');
};

/**
 * The script a sentence is laid out in (SCRIPTS' keys): a track whose
 * language names a CJK script lays every sentence out in it, whatever the
 * sentence is written in. Japanese written all in kanji would otherwise read
 * as Chinese, at Chinese reading speed; and a Latin "OK。" in a Japanese
 * track, laid out as Latin, could share no cue with the Japanese around it
 * and flashed (review round 2). CJK subtitles count Latin text in them as
 * half-width (Netflix Japanese), so this is how they lay it out too. A track
 * of any other language, or none, takes the script its text is mostly in.
 */
const scriptOf = (text, language) => {
    const named = scriptOfLanguage(language);
    return named !== null && SCRIPTS[named].cjk ? named : scriptOfText(text);
};

const scriptOfText = (text) => {
    let letters = 0, han = 0, kana = 0, hangul = 0;
    for (const ch of text) {
        if (!LETTER.test(ch)) continue;
        letters += 1;
        if (HAN.test(ch)) han += 1;
        else if (KANA.test(ch)) kana += 1;
        else if (HANGUL.test(ch)) hangul += 1;
    }
    const half = letters / 2;
    if (kana > 0 && han + kana >= half) return 'japanese';
    if (hangul > 0 && hangul >= half) return 'korean';
    if (han > 0 && han >= half) return 'chinese';
    return 'latin';
};

/**
 * A line's width in characters: every character 1 in Latin script; in CJK,
 * full-width 1 and half-width 0.5 (Netflix Japanese). A line break is not
 * counted.
 * @param {string} text
 * @param {boolean} cjk
 */
const widthOf = (text, cjk) => {
    let width = 0;
    for (const ch of text) {
        if (ch === '\n') continue;
        width += !cjk || WIDE.test(ch) ? 1 : 0.5;
    }
    return width;
};

/**
 * The text as tokens, the units a line or a cue may break between: words in
 * spaced scripts, single characters in CJK. `space`: a space stood before
 * the token. Punctuation sticks to the token it closes or opens.
 */
const tokenize = (text) => {
    const tokens = [];
    let space = false;
    let building = false;
    let glue = false;
    for (const ch of text) {
        if (/\s/u.test(ch)) {
            space = true;
            building = false;
            glue = false;
            continue;
        }
        const last = tokens[tokens.length - 1];
        if (last && !space && (glue || CLOSING.test(ch))) {
            last.text += ch;
            building = building || !SOLO.test(ch);
        } else if (SOLO.test(ch)) {
            tokens.push({ text: ch, space });
            building = false;
        } else if (last && building && !space) {
            last.text += ch;
        } else {
            tokens.push({ text: ch, space });
            building = true;
        }
        glue = OPENING.test(ch);
        space = false;
    }
    // A hyphenated word or a path is broken after its hyphens and slashes,
    // which are where a browser would break it (white-space: pre-wrap): the
    // layout owns every break, so a word wider than the line is broken
    // there by the layout, counted, and never by the browser (review round
    // 2). The pieces join with no space.
    return tokens.flatMap((token) => token.text.split(WORD_JOINT).map((text, k) => ({ text, space: k === 0 ? token.space : false })));
};

const bare = (word) => word.toLowerCase().replace(/’/g, '\'').replace(/^[^\p{L}\p{N}']+|[^\p{L}\p{N}']+$/gu, '');
const capitalized = (word) => {
    const letters = word.replace(/^[^\p{L}]+/u, '');
    return letters.length > 1 && /^\p{Lu}/u.test(letters) && /\p{Ll}/u.test(letters);
};

const HIRAGANA = /\p{Script=Hiragana}/u;
// With the long vowel mark, which is written in katakana words (カー).
const KATAKANA = /[\p{Script=Katakana}ー]/u;
const LETTER_OR_DIGIT = /[\p{L}\p{N}]/u;
/** The script of a character, for a change of script (subtitleLayoutRules.js `scriptChange`). */
const classOf = (ch) => {
    if (HAN.test(ch)) return 'han';
    if (HIRAGANA.test(ch)) return 'hiragana';
    if (KATAKANA.test(ch)) return 'katakana';
    if (HANGUL.test(ch)) return 'hangul';
    return 'other';
};
/** A token's last and first letter or digit (its punctuation aside), or null. */
const lastLetter = (text) => [...text].filter((ch) => LETTER_OR_DIGIT.test(ch)).pop() || null;
const firstLetter = (text) => [...text].find((ch) => LETTER_OR_DIGIT.test(ch)) || null;

/**
 * What breaking between two CJK tokens written with no space between them
 * costs: cheap where a word likely ends (subtitleLayoutRules.js
 * `breakAfter`, `breakBefore`, `scriptChange`), dear elsewhere.
 */
const unspacedCost = (a, b, rules) => {
    const end = lastLetter(a.text), start = firstLetter(b.text);
    if (end === null || start === null) return COST.cjk;
    // A particle belongs to the word before it: first, since the word before
    // may end in a character that is a particle elsewhere (こと|を).
    if (rules.breakAfter.has(start)) return COST.beforeParticle;
    if (rules.breakAfter.has(end) || rules.breakBefore.has(start)) return COST.wordEdge;
    const from = classOf(end), to = classOf(start);
    if (rules.scriptChange && from !== to && !rules.sameWord.has(`${from}>${to}`)) return COST.wordEdge;
    return COST.cjk;
};

/**
 * What breaking between token `i` and the next costs (COST).
 */
const breakCost = (tokens, i, rules, cjk) => {
    const a = tokens[i], b = tokens[i + 1];
    const wordA = bare(a.text), wordB = bare(b.text);
    if (rules.abbreviations.has(wordA) && /\.$/.test(a.text)) return COST.binds;
    if (SENTENCE_END.test(a.text)) return COST.sentence;
    if (CLAUSE_END.test(a.text) || DASH.test(a.text) || DASH.test(b.text)) return COST.clause;
    if (!b.space && ENDS_IN_JOINT.test(a.text)) return COST.insideWord;
    if (!b.space) return unspacedCost(a, b, rules);
    if (rules.bindsNext.has(wordA) || rules.titles.has(wordA)) return COST.binds;
    // Two capitalized words in a row are a name, unless the first is
    // capitalized only because it starts the sentence.
    const startsSentence = i === 0 || SENTENCE_END.test(tokens[i - 1].text);
    if (rules.namesByCapitals && !startsSentence && capitalized(a.text) && capitalized(b.text)) return COST.binds;
    if (rules.leansNext.has(wordA)) return COST.leans;
    if (rules.conjunctions.has(wordB)) return COST.beforeConjunction;
    if (rules.prepositions.has(wordB)) return COST.beforePreposition;
    // A space between two characters of a script written without spaces
    // stands for punctuation (Netflix Japanese and Chinese replace 、。，
    // with one). Elsewhere (Korean, Latin words in CJK text) it is a word
    // space.
    const solo = cjk && SOLO.test([...a.text].pop()) && SOLO.test([...b.text][0]);
    return solo ? COST.clause : COST.plain;
};

/**
 * One sentence's tokens with their widths and break costs, for the
 * splitting and line breaking below.
 */
const prepare = (text, rules, limits) => {
    const { cjk, fit } = limits;
    const tokens = tokenize(text);
    const space = cjk ? 0.5 : 1;
    const spacePx = fit === null ? 0 : fit.measure(' ');
    // offset[k]: width of tokens 0..k-1 with the spaces between them.
    const offset = [0];
    // offsetPx[k]: the same on screen, in the cue's font (with a fit).
    const offsetPx = [0];
    // chars[k]: width of tokens 0..k-1 without spaces (the timing share).
    const chars = [0];
    tokens.forEach((token, k) => {
        const width = widthOf(token.text, cjk);
        const gap = k > 0 && token.space;
        offset.push(offset[k] + width + (gap ? space : 0));
        offsetPx.push(fit === null ? 0 : offsetPx[k] + fit.measure(token.text) + (gap ? spacePx : 0));
        chars.push(chars[k] + width);
    });
    const costs = tokens.slice(0, -1).map((_, k) => breakCost(tokens, k, rules, cjk));
    const width = (i, j) => offset[j] - offset[i] - (i > 0 && tokens[i].space ? space : 0);
    const widthPx = (i, j) => offsetPx[j] - offsetPx[i] - (i > 0 && tokens[i].space ? spacePx : 0);
    return {
        tokens,
        costs,
        chars,
        width,
        // Tokens i..j-1 fit one line: the viewer's characters, and the box on
        // screen. A single token always does (a word is never cut).
        fitsLine: (i, j) => j - i === 1 || (width(i, j) <= limits.chars && (fit === null || widthPx(i, j) <= fit.room)),
        join: (i, j) => tokens.slice(i, j).map((token, k) => (k > 0 && token.space ? ' ' : '') + token.text).join(''),
    };
};

/**
 * The lines of tokens i..j-1 as one cue: one line if it fits, else two
 * (when allowed) at the break of least cost; null when they do not fit.
 * A single token wider than a line is let through as a line of its own (a
 * word is never cut), alone or as one of the two lines, so the words around
 * it are not left as a fragment cue.
 */
const breakLines = (sentence, i, j, limits) => {
    const { width, join, costs, tokens, fitsLine } = sentence;
    if (fitsLine(i, j)) {
        return { lines: [join(i, j)], cost: 0 };
    }
    if (limits.lines < 2) return null;
    let best = null;
    for (let k = i + 1; k < j; k += 1) {
        const top = width(i, k), bottom = width(k, j);
        if (!fitsLine(i, k) || !fitsLine(k, j)) continue;
        const difference = (top - bottom) / limits.chars;
        let cost = costs[k - 1] + (difference > 0 ? difference * TOP_HEAVY_COST : -difference * BOTTOM_HEAVY_COST);
        const topWords = tokens.slice(i, k).filter((token, n) => n === 0 || token.space).length;
        if (!limits.cjk && topWords <= 2) cost += LONELY_TOP_COST;
        if (best === null || cost < best.cost) best = { lines: [join(i, k), join(k, j)], cost };
    }
    return best;
};

/**
 * Split one sentence into cue-sized parts (dynamic programming over the
 * token boundaries, the least total cost): each part fits the lines, and its
 * estimated speech (its share of the sentence's span) is at most 7 s unless
 * it is a single token. Returns [{ from, to, lines }] over token indices.
 */
const splitSentence = (sentence, spanMs, limits) => {
    const { tokens, costs, chars, width } = sentence;
    const n = tokens.length;
    const total = chars[n] || 1;
    const timeAt = (k) => spanMs * chars[k] / total;
    // The widest a cue's text can be: its lines full, one of them a single
    // token wider than a line (breakLines).
    const widestToken = Math.max(...tokens.map((_, k) => width(k, k + 1)));
    const widestCue = limits.chars * (limits.lines - 1) + Math.max(limits.chars, widestToken) + 1;
    const best = new Array(n + 1).fill(null);
    best[0] = { cost: 0, from: -1, lines: null };
    for (let j = 1; j <= n; j += 1) {
        for (let i = j - 1; i >= 0; i -= 1) {
            if (best[i] === null) continue;
            if (j - i > 1 && width(i, j) > widestCue) break;
            const span = timeAt(j) - timeAt(i);
            if (j - i > 1 && span > MAX_CUE_MS) break;
            const broken = breakLines(sentence, i, j, limits);
            if (broken === null) continue;
            let cost = best[i].cost + CUE_COST + broken.cost + (j < n ? CUE_BREAK_WEIGHT * costs[j - 1] : 0);
            const whole = i === 0 && j === n;
            if (!whole) {
                if (span < SHORTEST_PART_MS) cost += FLASH_COST;
                else if (span < MIN_CUE_MS) cost += SHORT_COST;
                const fragment = limits.cjk
                    ? width(i, j) < limits.chars / 3
                    : tokens.slice(i, j).filter((token, k) => k === 0 || token.space).length <= 2;
                if (fragment) cost += FRAGMENT_COST;
            }
            if (best[j] === null || cost < best[j].cost) best[j] = { cost, from: i, lines: broken.lines };
        }
    }
    const parts = [];
    for (let j = n; j > 0; j = best[j].from) {
        parts.unshift({ from: best[j].from, to: j, lines: best[j].lines });
    }
    return parts;
};

/**
 * One sentence's parts in video time: { startMs, speechEndMs, text, width,
 * cps }. The first part starts with the sentence; each later one at its
 * share of the characters, or at the place speech resumes (`onsets`) that
 * is nearest its share, when that place is nearer its share than any other
 * part's and within ONSET_SNAP_MS. Its speech ends where the next part's
 * starts, the last part's where the sentence's does.
 */
const layoutSentence = (input, settings, language, fit) => {
    const scriptName = scriptOf(input.text, language);
    const script = SCRIPTS[scriptName];
    const rules = rulesFor(language, scriptName);
    const limits = {
        cjk: script.cjk,
        chars: script.cjk ? Math.round(CJK_LINE_AT_STANDARD * settings.lineLength / STANDARD_LINE) : settings.lineLength,
        lines: settings.lines,
        // No line wider than the box on screen: the browser must not wrap one.
        fit,
    };
    const cps = READING_SPEEDS[settings.readingSpeed] * script.readingScale;
    const sentence = prepare(input.text, rules, limits);
    if (sentence.tokens.length === 0) return { parts: [], untilMatters: false };
    const startMs = input.startMs;
    // Trimmed here, not in the shell: the span is the voice detector's
    // evidence and is stored as heard; how long a text can take to say is a
    // display estimate, and changing it must not need recognition again.
    // The trimmed `endMs` splits and times the parts; the last part's speech
    // still ends at `heardEndMs` (SLOWEST_SPEECH_CPS).
    const longestSayMs = Math.round(sentence.width(0, sentence.tokens.length) / SLOWEST_SPEECH_CPS[scriptName] * 1000);
    const heardEndMs = Math.max(input.endMs, startMs);
    // Speech resuming inside the span is speech: never trimmed before the
    // word said there is (SHORTEST_WORD_MS after the last onset).
    const onsets = input.onsets.filter((onset) => onset > startMs && onset < heardEndMs);
    const lastWordEndMs = onsets.length === 0 ? startMs : Math.max(...onsets) + SHORTEST_WORD_MS;
    let endMs = Math.min(heardEndMs, Math.max(startMs + longestSayMs, lastWordEndMs));
    let parts = splitSentence(sentence, endMs - startMs, limits);
    // A sentence too long for one cue heard in (almost) no time: its parts
    // would follow one another 1 ms apart, each up for 1 ms (review round
    // 2). It is given the 833 ms floor for each part, up to the next
    // sentence's start (`untilMs`), and split again for that time.
    const floorMs = parts.length * SHORTEST_PART_MS;
    const stretched = parts.length > 1 && endMs - startMs < floorMs;
    if (stretched) {
        endMs = Math.max(endMs, Math.min(startMs + floorMs, input.untilMs === null ? Infinity : input.untilMs));
        parts = splitSentence(sentence, endMs - startMs, limits);
    }
    const total = sentence.chars[sentence.tokens.length] || 1;
    const shares = parts.map((part) => startMs + Math.round((endMs - startMs) * sentence.chars[part.from] / total));
    const starts = shares.slice();
    const snapped = new Array(parts.length).fill(null);
    for (const onset of input.onsets) {
        if (onset <= startMs || onset >= endMs) continue;
        let nearest = 0;
        shares.forEach((share, k) => {
            if (Math.abs(onset - share) < Math.abs(onset - shares[nearest])) nearest = k;
        });
        const distance = Math.abs(onset - shares[nearest]);
        if (nearest === 0 || distance > ONSET_SNAP_MS) continue;
        if (snapped[nearest] === null || distance < Math.abs(snapped[nearest] - shares[nearest])) snapped[nearest] = onset;
    }
    snapped.forEach((onset, k) => {
        if (onset !== null) starts[k] = onset;
    });
    // A snap that leaves a part (the one before it, or its own) more than
    // 7 s of speech is undone: that part could not stay up for all of it,
    // and the sentence would show a blank. The shares themselves keep every
    // part within 7 s (splitSentence), so undoing converges.
    const spanOf = (k) => (k + 1 < starts.length ? starts[k + 1] : endMs) - starts[k];
    for (let changed = true; changed;) {
        changed = false;
        for (let k = 1; k < starts.length; k += 1) {
            if (starts[k] !== shares[k] && (spanOf(k - 1) > MAX_CUE_MS || spanOf(k) > MAX_CUE_MS)) {
                starts[k] = shares[k];
                changed = true;
            }
        }
    }
    // Strictly in order, even for a span far shorter than its text.
    for (let k = 1; k < starts.length; k += 1) starts[k] = Math.max(starts[k], starts[k - 1] + 1);
    const laid = parts.map((part, k) => {
        const text = part.lines.join('\n');
        return {
            startMs: starts[k],
            // The last part's speech ends where the span does: the words may
            // be anywhere in it, so the cue does not leave before it ends.
            speechEndMs: k + 1 < parts.length ? starts[k + 1] : Math.max(endMs, heardEndMs, starts[k]),
            text,
            width: widthOf(text, script.cjk),
            cps,
            // For a merge with a neighbour (mergeParts).
            plain: sentence.join(part.from, part.to),
            limits,
            rules,
        };
    });
    // `untilMatters`: the parts depend on the next sentence's start (the
    // cache keeps them only while it stays).
    return { parts: laid, untilMatters: stretched };
};

/**
 * Two texts as one: a space between them unless both sides are written
 * without one (Chinese and Japanese characters and their full-width
 * punctuation: 。え？, not 。 え？).
 */
const unspaced = (ch) => SOLO.test(ch) || WIDE_MARK.test(ch);
const joinText = (a, b) => (unspaced([...a].pop()) && unspaced([...b][0]) ? a + b : `${a} ${b}`);

/**
 * Parts `a` and `b` (in that order) as one cue, or null when that cue
 * would not fit the lines or 7 s of speech.
 */
const mergeParts = (a, b) => {
    // One script's rules and limits (the same table means the same script).
    if (a.rules !== b.rules || a.limits.cjk !== b.limits.cjk) return null;
    if (b.speechEndMs - a.startMs > MAX_CUE_MS) return null;
    const plain = joinText(a.plain, b.plain);
    const sentence = prepare(plain, a.rules, a.limits);
    const broken = breakLines(sentence, 0, sentence.tokens.length, a.limits);
    if (broken === null) return null;
    const text = broken.lines.join('\n');
    return { ...a, speechEndMs: b.speechEndMs, text, width: widthOf(text, a.limits.cjk), plain };
};

/**
 * The cues of a whole AI track.
 * @param {Iterable<{ startMs: number, endMs: number, text: string, onsets: number[], filler: boolean, language: string | null }>} sentences
 *   what the shell recognized (transcribe.rs `Sentence`), in any order
 * @param {{ readingSpeed: 'slow' | 'standard' | 'fast', lineLength: number, lines: number, showFillers: boolean, otherLanguages: 'show' | 'hide' }} settings
 * @param {{ language?: string | null, frameRate?: number | null, fit?: { room: number, measure: (text: string) => number } | null, cache?: object | null, onDropped?: (sentence: unknown) => void }} [options]
 *   the language shown (its break rules), the video's frame rate (the gap),
 *   the box on screen: the width a line may take and a text's width in the
 *   cue's font, px (a line of two or more words is never wider; null: the
 *   viewer's line length alone); `cache`: a createLayoutCache() kept
 *   between layouts of a growing track; `onDropped`: called with each
 *   malformed sentence left out
 * @returns {{ startMs: number, endMs: number, text: string }[]} in order, never overlapping
 */
const layoutTrack = (sentences, settings, options = {}) => {
    checkSettings(settings);
    const language = isString(options.language) ? options.language : null;
    const fit = options.fit === undefined || options.fit === null ? null : checkFit(options.fit);
    const frameRate = isTime(options.frameRate) && options.frameRate > 0 ? options.frameRate : DEFAULT_FRAME_RATE;
    const gapMs = Math.round(GAP_FRAMES * 1000 / frameRate);
    // A malformed sentence is dropped, loudly (console.error naming it, and
    // `onDropped` for the caller to count and show), and the rest are laid
    // out: one bad sentence must not stop every one after it from showing
    // (review round 4).
    // Sentences the viewer hides (isShown) are left out here, before
    // anything is timed or merged: the track is laid out as if they were
    // never heard, so a hidden one neither cuts the line before it short nor
    // joins a shown line's cue.
    const sorted = [...sentences].filter((sentence) => {
        if (isSentence(sentence)) return isShown(sentence, settings, language);
        console.error(`subtitleLayout: dropped a malformed sentence: ${JSON.stringify(sentence)}`);
        if (typeof options.onDropped === 'function') options.onDropped(sentence);
        return false;
    });
    sorted.sort((a, b) => a.startMs - b.startMs);
    // A sentence's speech ends no later than the next one's starts: one
    // said over another (the recognizer heard two voices, or two regions
    // overlap) is shown after it, never before it nor over it.
    const spans = sorted.map((sentence, k) => {
        const next = sorted[k + 1];
        const endMs = Math.max(sentence.endMs, sentence.startMs);
        return { ...sentence, endMs: next ? Math.min(endMs, next.startMs) : endMs, untilMs: next ? next.startMs : null };
    });
    const cache = options.cache === undefined || options.cache === null ? null : forContext(options.cache, { settings, language, fit });
    const used = new Map();
    const parts = spans.flatMap((sentence) => {
        if (cache === null) return layoutSentence(sentence, settings, language, fit).parts;
        const key = `${sentence.startMs}:${sentence.endMs}:${sentence.onsets.join(',')}:${sentence.text}`;
        const known = cache.parts.get(key);
        const fresh = known === undefined || (known.untilMatters && known.untilMs !== sentence.untilMs);
        const laid = fresh ? { ...layoutSentence(sentence, settings, language, fit), untilMs: sentence.untilMs } : known;
        used.set(key, laid);
        return laid.parts;
    });
    // Only this track's sentences are kept (a sentence whose span changed
    // is a new key; its old one goes).
    if (cache !== null) cache.parts = used;
    // Strictly in order across sentences too: two sentences heard from the
    // same moment, or a sentence heard in no time, follow one another.
    for (let k = 1; k < parts.length; k += 1) {
        const startMs = Math.max(parts[k].startMs, parts[k - 1].startMs + 1);
        parts[k] = { ...parts[k], startMs, speechEndMs: Math.max(parts[k].speechEndMs, startMs) };
    }
    // A cue that could be up less than the 833 ms floor (the next one comes
    // too soon) shares a cue with the next, or else with the one before when
    // it follows that one's speech closely, when the merged cue still fits
    // the lines and 7 s of speech (standards-research
    // 5.2 Step 4.5; BBC 3.8: two short sentences in one cue). When neither
    // fits, the short cue stays: the recognized words win over the floor,
    // since dropping or cutting text is worse than a brief cue.
    for (let k = 0; k < parts.length;) {
        // A cue's time depends only on the next one's start.
        const [cue] = timeParts(parts.slice(k, k + 2), gapMs);
        if (cue.endMs - cue.startMs >= SHORTEST_PART_MS) {
            k += 1;
            continue;
        }
        const withNext = k + 1 < parts.length ? mergeParts(parts[k], parts[k + 1]) : null;
        // The cue before takes it only when it was said right after that
        // one's speech (a gap the timing would close anyway): a merged cue
        // starts with the earlier part, so a line said seconds later would
        // be shown seconds before it is said (review round 2).
        const follows = k > 0 && parts[k].startMs - parts[k - 1].speechEndMs < CHAIN_UNDER_MS;
        const withPrevious = withNext === null && follows ? mergeParts(parts[k - 1], parts[k]) : null;
        if (withNext !== null) {
            // Looked at again: the merged cue may still be short.
            parts.splice(k, 2, withNext);
        } else if (withPrevious !== null) {
            parts.splice(k - 1, 2, withPrevious);
            k -= 1;
        } else {
            k += 1;
        }
    }
    return timeParts(parts, gapMs);
};

/**
 * A cache for layoutTrack (`options.cache`): the AI track grows a batch at a
 * time and is laid out again after each, and a sentence laid out before
 * (same text, span and onsets) is reused. A sentence's parts depend only on
 * it, the settings, the language and the box, so the cache holds for one of
 * each and starts over when any changes.
 */
const createLayoutCache = () => ({ context: null, parts: new Map() });

// Compared by value, and kept as a copy: a box or settings object changed in
// place is a change (review round 2). A box is the same when its room and
// its measure are (textMeasure gives one measure per font).
const sameFit = (a, b) => (a === null || b === null ? a === b : a.room === b.room && a.measure === b.measure);
const forContext = (cache, context) => {
    const known = cache.context;
    const same = known !== null && known.language === context.language && sameFit(known.fit, context.fit) &&
        known.settings.readingSpeed === context.settings.readingSpeed &&
        known.settings.lineLength === context.settings.lineLength &&
        known.settings.lines === context.settings.lines &&
        known.settings.showFillers === context.settings.showFillers &&
        known.settings.otherLanguages === context.settings.otherLanguages;
    if (!same) {
        const fit = context.fit === null ? null : { room: context.fit.room, measure: context.fit.measure };
        cache.context = { language: context.language, fit, settings: { ...context.settings } };
        cache.parts = new Map();
    }
    return cache;
};

/** The parts' cues in video time (the out-time rule in the header). */
const timeParts = (parts, gapMs) => {
    return parts.map((part, k) => {
        const start = part.startMs;
        const readingMs = Math.round(part.width / part.cps * 1000);
        // Up for its speech and 500 ms more, longer to be read and to make
        // 1 s, but no more than 1.5 s past the speech nor 7 s in all.
        let end = Math.max(part.speechEndMs + LEAD_OUT_MS, start + readingMs, start + MIN_CUE_MS);
        end = Math.min(end, part.speechEndMs + LONGEST_HANG_MS, start + MAX_CUE_MS);
        const next = parts[k + 1];
        if (next) {
            const latest = next.startMs - gapMs;
            // Past the next one's start, or closer than CHAIN_UNDER_MS: end
            // the minimum gap before it. The parts of one sentence end where
            // the next part starts, so they cover the speech with no blank.
            if (latest - end < CHAIN_UNDER_MS) end = Math.min(latest, start + MAX_CUE_MS);
            // The next one starts within the gap: touch it, never overlap.
            if (end <= start) end = Math.max(next.startMs, start + 1);
        }
        return { startMs: start, endMs: end, text: part.text };
    });
};

module.exports = {
    layoutTrack,
    createLayoutCache,
    widthOf,
    tokenize,
    READING_SPEEDS,
    LINE_LENGTH,
    LINE_COUNTS,
    OTHER_LANGUAGES,
    DEFAULT_LAYOUT,
    MAX_CUE_MS,
    MIN_CUE_MS,
    SHORTEST_PART_MS,
};
