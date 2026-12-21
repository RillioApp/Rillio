// Copyright (C) 2017-2026 Smart code 203358507

// What a release NAME says about its audio: the languages it carries, and
// whether it is a dub, the original version, or several languages at once.
// Read from the stream's name, description, title and file name, the way
// release names write it (scene and p2p tags, Torrentio's flag emojis).
// This is the weakest audio evidence there is: what a played file reported
// beats it (common/streamAudio.js), so the parser leans towards saying less.
//
// Plain CommonJS (jest requires it directly: tests/releaseAudio.spec.js).
//
// The rules, each from how release names are written:
// - A flag emoji is an audio language (Torrentio flags the audio languages
//   it detects in the name).
// - Language words (ITALIAN, FRENCH, Hindi) count in any case; three-letter
//   codes (ITA, iTA, GER, ENG) with a capital in them, and lowercase only
//   the ones that are no word ("ukr", "rus"), so prose words ("por", "spa")
//   stay prose. VF / VFF / VFQ / TRUEFRENCH are French dubs, LATINO and
//   CASTELLANO Spanish ones.
// - A language next to a subtitle word is a SUBTITLE language, not audio:
//   "SUB ITA", "Subs ENG FRE" (every language after the word), and the one
//   before it when none follows ("Eng Subs", "English Subtitles"). VOSTFR,
//   VOST, SUBFRENCH carry no audio language; ESub, MSubs, MultiSubs say
//   nothing about the audio at all; "Multi-Subs" is not multi audio.
// - "Dub" / "Dubbed" next to a language is that language's dub ("English
//   Dub", "Hindi Dubbed", "iTA DUB"); alone it is an English dub (the
//   English trackers' convention) only when nothing else names a language
//   (a Russian-flagged "| Dub |" is Russian). It marks the release as NOT
//   the original.
// - VO, VOST*, "Subbed" are the original version. "Dual Audio" is the
//   original plus English (anime's convention) unless it lists its
//   languages ("Dual Audio Hindi-English"). "MULTi" is several languages,
//   the original among them (the French scene's VF + VO), with only the
//   languages it lists known: without a list it matches no language for
//   sure (streamAudio ranks it as a weak match).
// - Words of the title itself are not tags: "The Italian Job" carries no
//   Italian, nor does "Italian.Job"; neither does an episode named "The
//   French Mistake". The names' words are cut out before reading
//   (`names`, see titleNames).
// - An anime release (an anime tracker, fansub naming "[Group] Title - 05",
//   a CRC32 tag "[1A2B3C4D]") is marked, for what an unmarked release
//   carries (streamAudio.presumedAudio).

// Country (from a flag emoji) -> ISO 639-2 language code. Torrentio marks
// audio languages with country flags; this maps the common ones. Unmapped
// flags are still shown, they just name no language.
const COUNTRY_LANG = {
    GB: 'eng', US: 'eng', AU: 'eng', CA: 'eng', IE: 'eng', NZ: 'eng',
    IT: 'ita', FR: 'fra', DE: 'deu', AT: 'deu', ES: 'spa', MX: 'spa', AR: 'spa',
    PT: 'por', BR: 'por', RU: 'rus', JP: 'jpn', KR: 'kor', CN: 'zho', TW: 'zho',
    IL: 'heb', NL: 'nld', PL: 'pol', SE: 'swe', NO: 'nor', DK: 'dan', FI: 'fin',
    GR: 'ell', TR: 'tur', SA: 'ara', AE: 'ara', EG: 'ara', IN: 'hin', TH: 'tha',
    VN: 'vie', CZ: 'ces', HU: 'hun', RO: 'ron', UA: 'ukr', ID: 'ind', RS: 'srp',
    HR: 'hrv', BG: 'bul', SK: 'slk',
};

// Whole words naming a language, any case. `dub`: the word itself says the
// audio is a dub into that language.
const LANGUAGE_WORDS = {
    english: { lang: 'eng' },
    french: { lang: 'fra' }, francais: { lang: 'fra' }, 'français': { lang: 'fra' },
    truefrench: { lang: 'fra', dub: true },
    vf: { lang: 'fra', dub: true }, vff: { lang: 'fra', dub: true }, vfq: { lang: 'fra', dub: true },
    vfi: { lang: 'fra', dub: true }, vf2: { lang: 'fra', dub: true },
    german: { lang: 'deu' }, deutsch: { lang: 'deu' },
    italian: { lang: 'ita' }, italiano: { lang: 'ita' },
    spanish: { lang: 'spa' }, espanol: { lang: 'spa' }, 'español': { lang: 'spa' },
    castellano: { lang: 'spa', dub: true }, castilian: { lang: 'spa', dub: true },
    latino: { lang: 'spa', dub: true },
    japanese: { lang: 'jpn' },
    korean: { lang: 'kor' },
    russian: { lang: 'rus' },
    hindi: { lang: 'hin' }, tamil: { lang: 'tam' }, telugu: { lang: 'tel' },
    malayalam: { lang: 'mal' }, kannada: { lang: 'kan' }, bengali: { lang: 'ben' },
    punjabi: { lang: 'pan' }, marathi: { lang: 'mar' }, urdu: { lang: 'urd' },
    portuguese: { lang: 'por' }, portugues: { lang: 'por' }, 'português': { lang: 'por' },
    brazilian: { lang: 'por' }, ptbr: { lang: 'por' },
    hebrew: { lang: 'heb' },
    chinese: { lang: 'zho' }, mandarin: { lang: 'zho' }, cantonese: { lang: 'zho' },
    arabic: { lang: 'ara' }, turkish: { lang: 'tur' }, polish: { lang: 'pol' },
    dutch: { lang: 'nld' }, swedish: { lang: 'swe' }, danish: { lang: 'dan' },
    norwegian: { lang: 'nor' }, finnish: { lang: 'fin' }, greek: { lang: 'ell' },
    czech: { lang: 'ces' }, hungarian: { lang: 'hun' }, romanian: { lang: 'ron' },
    ukrainian: { lang: 'ukr' }, thai: { lang: 'tha' }, vietnamese: { lang: 'vie' },
    indonesian: { lang: 'ind' }, persian: { lang: 'fas' }, farsi: { lang: 'fas' },
};

// Three-letter release codes: counted with a capital letter in them (ITA,
// iTA, Eng), and all lowercase only when the code is no word of its own
// (LOWERCASE_CODES: "Dub.ukr", "web.rus.eng"; not "por", "spa", "fra",
// "tel", "pol", which prose and other languages use).
const LANGUAGE_CODES = {
    eng: 'eng', ita: 'ita', ger: 'deu', fre: 'fra', fra: 'fra', spa: 'spa', esp: 'spa',
    rus: 'rus', kor: 'kor', jap: 'jpn', jpn: 'jpn', por: 'por', heb: 'heb', hin: 'hin',
    chi: 'zho', tur: 'tur', ukr: 'ukr', pol: 'pol', ara: 'ara', tam: 'tam', tel: 'tel',
};
const LOWERCASE_CODES = new Set(['eng', 'ita', 'ger', 'rus', 'ukr', 'kor', 'jpn', 'heb', 'hin']);

// Words that make the language next to them a subtitle language.
const SUBTITLE_WORDS = new Set([
    'sub', 'subs', 'subbed', 'subtitle', 'subtitles', 'subtitled', 'subt',
    'subtitulado', 'subtitulada', 'subtitulos', 'legendado', 'legendas', 'legenda',
]);
// Tokens that are subtitle tags on their own: they carry no audio language.
// The VOST family also says the audio is the original version.
const SUBTITLE_TAGS = new Set([
    'esub', 'esubs', 'msub', 'msubs', 'multisub', 'multisubs', 'hardsub', 'hardsubs',
    'hardsubbed', 'softsub', 'softsubs',
]);
const ORIGINAL_SUBTITLE_TAGS = /^(vost[a-z]*|subfrench|stfr)$/;
// The subtitle language those tags name (VOSTFR: French subtitles, so the
// audio is not French).
const SUBTITLE_TAG_LANG = { vostfr: 'fra', vostf: 'fra', subfrench: 'fra', stfr: 'fra', vosta: 'eng', vosten: 'eng', vosteng: 'eng', vostit: 'ita', vostita: 'ita' };
// The original version, said outright. Not "RAW": it is also in group
// names ("Erai-raws" releases English dubs too).
const ORIGINAL_WORDS = new Set(['vo', 'subbed']);
// Dub words; the ones in a language of their own name it.
const DUB_WORDS = { dub: null, dubs: null, dubbed: null, dubbing: null, dublado: 'por', dublagem: 'por', doblado: 'spa', doblaje: 'spa' };

// Trackers whose releases are anime (Torrentio names its source after ⚙️).
const ANIME_TRACKERS = new Set([
    'nyaasi', 'nyaa', 'nyaapantsu', 'tokyotosho', 'anidex', 'animetosho', 'anirena',
    'horriblesubs', 'subsplease', 'erairaws',
]);
// Fansub naming: a line "[Group] Title - 05 ...", and the CRC32 tag
// "[1A2B3C4D]". Read one line at a time with no multiline anchors (a
// `^\s*` under the m flag rescans every following newline: quadratic on a
// description of blank lines). A group with a domain in it is a site's tag
// ("[ Torrent911.com ]", "[YTS.MX]"), and a 19xx/20xx after " - " is a
// year ("Oppenheimer - 2023"), not an episode.
const FANSUB_LINE = /^\[([^\]]+)\](.*)$/;
const FANSUB_NUMBER = /\s-\s(\d{1,4})(?:v\d)?\b/g;
const SITE_TAG = /\.[a-z]{2,}\b|\bwww\b/i;
const YEAR = /^(19|20)\d\d$/;
const CRC32_TAG = /\[[0-9A-F]{8}\]/i;
// Each part of the text read is cut to this many characters: release names
// and Torrentio's descriptions are a few hundred; nothing past this is a tag.
const MAX_PART = 2048;

const tokenize = (text) => text.split(/[^\p{L}\p{N}]+/u).filter((token) => token.length > 0);

// Articles a release may leave off a title ("Italian.Job" for "The Italian
// Job").
const ARTICLES = new Set(['the', 'a', 'an', 'le', 'la', 'les', 'l', 'il', 'lo', 'el', 'los', 'las', 'der', 'die', 'das']);

// The word runs to cut for a list of names (the title's, the episode's):
// each name's words, and the same without a leading article, longest first.
const cutRuns = (names) => {
    const runs = [];
    for (const name of names) {
        const words = tokenize(name).map((word) => word.toLowerCase());
        if (words.length === 0) continue;
        runs.push(words);
        if (words.length > 1 && ARTICLES.has(words[0])) runs.push(words.slice(1));
    }
    return runs.sort((a, b) => b.length - a.length);
};

// The tokens with every run of the names' words cut out. `names` is one
// name or a list of them.
const withoutTitle = (tokens, names) => {
    const runs = cutRuns((Array.isArray(names) ? names : [names]).filter((name) => typeof name === 'string'));
    if (runs.length === 0) return tokens;
    const out = [];
    for (let i = 0; i < tokens.length;) {
        const run = runs.find((words) => words.every((word, k) => tokens[i + k] !== undefined && tokens[i + k].toLowerCase() === word));
        if (run) {
            i += run.length;
        } else {
            out.push(tokens[i]);
            i += 1;
        }
    }
    return out;
};

/**
 * The names whose words are not tags in a title's releases: the title's,
 * and the episode's when it has two words or more (a one-word episode name,
 * "French", would cut the very tag it shares).
 */
const titleNames = (titleName, episodeName) => [
    ...(typeof titleName === 'string' && titleName.length > 0 ? [titleName] : []),
    ...(typeof episodeName === 'string' && tokenize(episodeName).length > 1 ? [episodeName] : []),
];

const hasCapital = (token) => token !== token.toLowerCase();

// One token's meaning.
const classify = (token) => {
    const word = token.toLowerCase();
    if (LANGUAGE_WORDS[word]) return { kind: 'lang', ...LANGUAGE_WORDS[word] };
    if (LANGUAGE_CODES[word] && (hasCapital(token) || LOWERCASE_CODES.has(word))) return { kind: 'lang', lang: LANGUAGE_CODES[word] };
    if (SUBTITLE_WORDS.has(word)) return { kind: 'subWord', original: word === 'subbed' };
    // ESub, MSubs, hardsub: subtitles are there, which says nothing about
    // the audio (an English film with English subtitles is still English).
    if (SUBTITLE_TAGS.has(word)) return { kind: 'subTag', lang: null };
    if (ORIGINAL_SUBTITLE_TAGS.test(word)) return { kind: 'subTag', original: true, lang: SUBTITLE_TAG_LANG[word] ?? null };
    if (ORIGINAL_WORDS.has(word)) return { kind: 'original' };
    if (Object.prototype.hasOwnProperty.call(DUB_WORDS, word)) return { kind: 'dub', lang: DUB_WORDS[word] };
    if (word === 'dual' || word === 'dualaudio') return { kind: 'dual' };
    if (word === 'multi' || word === 'multiaudio') return { kind: 'multi' };
    return { kind: 'other' };
};

// "PT-BR" / "PT BR": two tokens, one language.
const joinPairs = (tokens) => {
    const out = [];
    for (let i = 0; i < tokens.length; i++) {
        if (/^pt$/i.test(tokens[i]) && tokens[i + 1] !== undefined && /^br$/i.test(tokens[i + 1]) && hasCapital(tokens[i])) {
            out.push('PTBR');
            i += 1;
        } else {
            out.push(tokens[i]);
        }
    }
    return out;
};

const flagsOf = (text) => {
    const flags = [];
    const langs = new Set();
    const re = /[\u{1F1E6}-\u{1F1FF}]{2}/gu;
    let m;
    while ((m = re.exec(text)) !== null) {
        const flag = m[0];
        if (!flags.includes(flag)) flags.push(flag);
        const country = String.fromCharCode(flag.codePointAt(0) - 0x1F1E6 + 65, flag.codePointAt(2) - 0x1F1E6 + 65);
        if (COUNTRY_LANG[country]) langs.add(COUNTRY_LANG[country]);
    }
    return { flags, langs };
};

const isFansubLine = (line) => {
    const match = FANSUB_LINE.exec(line.trimStart());
    if (match === null || SITE_TAG.test(match[1])) return false;
    FANSUB_NUMBER.lastIndex = 0;
    for (let number = FANSUB_NUMBER.exec(match[2]); number !== null; number = FANSUB_NUMBER.exec(match[2])) {
        if (!YEAR.test(number[1])) return true;
    }
    return false;
};

const isAnimeRelease = (text, description) => {
    const provider = /\u2699\uFE0F?\s*([^\n]+)/.exec(description);
    if (provider && ANIME_TRACKERS.has(provider[1].toLowerCase().replace(/[^a-z0-9]/g, ''))) return true;
    return text.split('\n').some(isFansubLine) || CRC32_TAG.test(text);
};

// The text a stream's audio is read from, each part cut to MAX_PART.
const releaseText = (stream) => {
    if (!stream || typeof stream !== 'object') return '';
    const hints = stream.behaviorHints && typeof stream.behaviorHints === 'object' ? stream.behaviorHints : {};
    return [stream.name, stream.description, stream.title, hints.filename]
        .filter((part) => typeof part === 'string' && part.length > 0)
        .map((part) => part.slice(0, MAX_PART))
        .join('\n');
};

/**
 * What a stream's name says about its audio. `names` is the title's own
 * name, or a list of names (titleNames: the title's and the episode's),
 * whose words are not tags. Returns { flags, named, subs, dub, original,
 * multi, dual, anime }: `named` the audio languages it names (ISO 639-2),
 * `subs` the subtitle languages it names, `dub` it says it is a dub,
 * `original` it says it carries the original audio (VO, VOST*, Subbed, RAW,
 * Dual Audio, MULTi), `multi` it carries more languages than it may list,
 * `anime` it is an anime release; `flags` the flag emojis, for display.
 */
const parseReleaseAudio = (stream, names) => {
    const text = releaseText(stream);
    const { flags, langs: flagLangs } = flagsOf(text);
    const items = joinPairs(withoutTitle(tokenize(text), names)).map(classify);
    const named = new Set(flagLangs);
    const subs = new Set();
    let dub = false;
    let original = false;
    let multi = false;
    let dual = false;
    const isLang = (i) => items[i] !== undefined && items[i].kind === 'lang';
    const isSubWord = (i) => items[i] !== undefined && items[i].kind === 'subWord';
    // A subtitle word takes every language after it ("Sub ITA ENG"); only
    // when none follows does it take the one before ("Eng Subs"), so
    // "ITA.ENG.Sub.ITA.ENG" keeps its audio.
    const subtitle = new Set();
    items.forEach((item, i) => {
        if (item.kind !== 'subWord') return;
        let j = i + 1;
        for (; isLang(j); j++) subtitle.add(j);
        if (j === i + 1 && isLang(i - 1)) subtitle.add(i - 1);
    });
    // A dub word that names no language of its own and sits next to none.
    let bareDub = false;
    items.forEach((item, i) => {
        switch (item.kind) {
            case 'lang':
                if (subtitle.has(i)) {
                    subs.add(item.lang);
                } else {
                    named.add(item.lang);
                    if (item.dub) dub = true;
                }
                break;
            case 'subWord':
            case 'subTag':
                if (item.original) original = true;
                if (item.lang) subs.add(item.lang);
                break;
            case 'original':
                original = true;
                break;
            case 'dub': {
                dub = true;
                const next = isLang(i - 1) && !subtitle.has(i - 1) ? i - 1 : (isLang(i + 1) && !subtitle.has(i + 1) ? i + 1 : null);
                if (next === null) {
                    if (item.lang !== null) named.add(item.lang);
                    else bareDub = true;
                }
                break;
            }
            case 'dual':
                if (!isSubWord(i + 1)) {
                    dual = true;
                    original = true;
                }
                break;
            case 'multi':
                if (!isSubWord(i + 1)) {
                    multi = true;
                    original = true;
                }
                break;
            default:
                break;
        }
    });
    // A bare "Dub" is English (the English trackers' convention) only when
    // nothing else names the language: a Rutor release flagged Russian with
    // "| Dub |" is the Russian dub.
    if (bareDub && named.size === 0) named.add('eng');
    // "Dual Audio" that lists no language: English plus the original.
    if (dual && named.size === 0) named.add('eng');
    // A dual release is one more language than it may list.
    if (dual) multi = multi || named.size < 2;
    return { flags, named, subs, dub, original, multi, dual, anime: isAnimeRelease(text, typeof stream.description === 'string' ? stream.description.slice(0, MAX_PART) : '') };
};

/** Every audio language a list of streams names (the picker's "In these streams"). */
const namedLanguages = (streams, names) => {
    const out = new Set();
    for (const stream of streams) parseReleaseAudio(stream, names).named.forEach((lang) => out.add(lang));
    return [...out];
};

module.exports = { parseReleaseAudio, namedLanguages, releaseText, flagsOf, titleNames, COUNTRY_LANG };
