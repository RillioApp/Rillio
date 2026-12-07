// Copyright (C) 2017-2026 Smart code 203358507

// Where a subtitle may break, per language: DATA for subtitleLayout.js, not
// code. The rules are Netflix's English style guide's (break after
// punctuation, before conjunctions, before prepositions; never separate an
// article and its noun, an adjective and its noun, a first and last name, a
// subject pronoun and its verb, an auxiliary or negation and its verb) and the
// BBC's (do not split a preposition or a conjunction from what follows),
// docs/subtitles/standards-research.md 1.1 and 1.3.
//
// Without a part-of-speech tagger the open classes are approximated: the
// articles, determiners, pronouns, auxiliaries, prepositions and
// conjunctions are closed lists and complete enough; ADJECTIVES are an open
// class, so `bindsNext` holds only the commonest ones, and a first and last
// name is read from two capitalized words in a row (`namesByCapitals`).
//
// Per language:
// - `bindsNext`: a word never left at the end of a line or a cue (its next
//   word belongs to it).
// - `leansNext`: a word that usually belongs with the next one but is
//   ambiguous (object "you", relative "that"): breaking after it costs less
//   than a `bindsNext` word.
// - `conjunctions`, `prepositions`: breaking BEFORE them is a good break.
// - `abbreviations`: "Mr.", "Dr.": a full stop after them is not a sentence
//   end, and they are never left at a line's end.
// - `titles`: "Captain", "Mr.": never left before the name that follows
//   (unless they end a sentence: "Yes, Captain.").
// - `namesByCapitals`: two capitalized words in a row are a name.
//
// Only English has tables so far. Any other language breaks by punctuation,
// shape and (CJK) character only, which is safe but plainer.

const words = (text) => text.trim().split(/\s+/);

const ENGLISH = {
    bindsNext: words(`
        a an the
        this these those every each either neither some any no many much more most few several all both another such
        my your his her its our their whose
        i he she we they
        am is are was were be been being have has had do does did
        will would shall should can could may might must
        won't wouldn't shan't shouldn't can't cannot couldn't mightn't mustn't
        isn't aren't wasn't weren't haven't hasn't hadn't don't doesn't didn't
        not never to
        one two three four five six seven eight nine ten hundred thousand million
        first second third last next other same own only
        good bad new old big small little great long short young high low large early late
        right wrong real true whole full best better worst worse dear poor
        black white red blue green dark bright strong weak hard easy free
        happy sad nice fine beautiful pretty ugly huge tiny entire perfect strange
        important different possible special certain clear dead alive human
        `),
    leansNext: words(`
        you it that which who what where when how why
        me him us them
        `),
    conjunctions: words(`
        and but or nor so yet for because although though unless until while whereas
        if than that which who whom whose where when whether since after before once as
        `),
    prepositions: words(`
        about above across against along among around at behind below beneath beside between beyond
        by despite down during except from in inside into near of off on onto out outside over
        past through throughout to toward towards under underneath unlike up upon with within without
        `),
    abbreviations: words(`
        mr mrs ms dr prof st mt jr sr
        `),
    titles: words(`
        mr mrs ms miss dr prof sir madam lady lord king queen prince princess captain
        general sergeant lieutenant colonel major officer saint uncle aunt
        `),
    namesByCapitals: true,
};

// No word tables: punctuation, shape and (CJK) characters only.
const NONE = {
    bindsNext: [],
    leansNext: [],
    conjunctions: [],
    prepositions: [],
    abbreviations: [],
    titles: [],
    namesByCapitals: false,
};

const toSets = (table) => ({
    bindsNext: new Set(table.bindsNext),
    leansNext: new Set(table.leansNext),
    conjunctions: new Set(table.conjunctions),
    prepositions: new Set(table.prepositions),
    abbreviations: new Set(table.abbreviations),
    titles: new Set(table.titles),
    namesByCapitals: table.namesByCapitals,
});

// ISO 639-1 and 639-2 codes, as the AI track and mpv name a language.
const BY_LANGUAGE = {
    en: toSets(ENGLISH),
    eng: toSets(ENGLISH),
};
const PLAIN = toSets(NONE);

/**
 * The break rules for a language code (null or unknown: punctuation only).
 * @param {string | null | undefined} language
 */
const rulesFor = (language) => {
    if (typeof language !== 'string') return PLAIN;
    return BY_LANGUAGE[language.toLowerCase().split(/[-_]/)[0]] || PLAIN;
};

module.exports = { rulesFor };
