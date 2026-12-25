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
// - A flag emoji is an audio language. On an addon's language line that
//   says nothing but subtitles ("Multi Subs / <flags>") it is a subtitle
//   language when the name lists it as one or the release is anime (the
//   original audio, many subtitles). Otherwise it stays audio: Torrentio
//   builds the line from the languages it detects in the name, and the
//   flag may be all that is left of a tag not read here ("HUN", "PL").
// - Language words (ITALIAN, FRENCH, Hindi) count in any case; three-letter
//   codes (ITA, iTA, GER, ENG) with a capital in them, and lowercase only
//   the ones that are no word ("ukr", "rus"), so prose words ("por", "spa")
//   stay prose. VF / VFF / VFQ / TRUEFRENCH are French dubs, LATINO and
//   CASTELLANO Spanish ones.
// - A language next to a subtitle word is a SUBTITLE language, not audio:
//   "SUB ITA", "Subs ENG FRE" (every language after the word), and the one
//   before it when none follows ("Eng Subs", "English Subtitles"; "Eng Sub
//   Ita Sub" is two such pairs). A region after a language is part of it
//   ("Subs POR-BR SPA-LA ITA" is one list). VOSTFR,
//   VOST, SUBFRENCH carry no audio language; ESub, MSubs, MultiSubs say
//   nothing about the audio at all; "Multi-Subs" is not multi audio.
// - "Dub" / "Dubbed" next to a language is that language's dub ("English
//   Dub", "Hindi Dubbed", "iTA DUB"); alone, with nothing else naming a
//   language (a Russian-flagged "| Dub |" is Russian), it is the Russian
//   dub on Rutor and RuTracker, an English dub in a name written in Latin
//   letters only (the English trackers' convention; an anime release's
//   Japanese, Chinese or Korean title aside), and no language named in any
//   other script. "Dublado", "Doblaje" name their own language and take no
//   other. It marks the release as NOT the original.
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
// "tel", "pol", "heb", "hin", "kor", which prose and other languages use:
// Dutch "ik heb", German "hin und zurück", Hungarian "kor").
const LANGUAGE_CODES = {
    eng: 'eng', ita: 'ita', ger: 'deu', fre: 'fra', fra: 'fra', spa: 'spa', esp: 'spa',
    rus: 'rus', kor: 'kor', jap: 'jpn', jpn: 'jpn', por: 'por', heb: 'heb', hin: 'hin',
    chi: 'zho', tur: 'tur', ukr: 'ukr', pol: 'pol', ara: 'ara', tam: 'tam', tel: 'tel',
};
const LOWERCASE_CODES = new Set(['eng', 'ita', 'ger', 'rus', 'ukr', 'jpn']);

// Codes read only inside a subtitle word's list ("[Multiple Subtitle][ENG]
// [DUT][NOB][ITA]"), all capitals, so the list goes on past them. Not
// LANGUAGE_CODES: alone in a name they are other things (FIN, MAY, DAN).
const SUBTITLE_LIST_CODES = {
    dut: 'nld', nld: 'nld', swe: 'swe', dan: 'dan', nor: 'nor', nob: 'nor', fin: 'fin',
    gre: 'ell', ell: 'ell', cze: 'ces', ces: 'ces', hun: 'hun', rum: 'ron', ron: 'ron',
    slo: 'slk', slk: 'slk', slv: 'slv', bul: 'bul', hrv: 'hrv', cro: 'hrv', srp: 'srp',
    ind: 'ind', may: 'msa', msa: 'msa', fil: 'fil', tha: 'tha', vie: 'vie', zho: 'zho',
    deu: 'deu', per: 'fas', fas: 'fas', cat: 'cat', baq: 'eus', eus: 'eus', glg: 'glg',
};
// What a release writes after a language to say which kind of it: "POR-BR",
// "SPA-LA", "SPA-419", "Spanish (Latin America)", "Chinese Simplified". Part
// of the language before it (joinRegions), and only of its own: in "ITA ES
// Sub" the ES is Spanish. The two-letter ones only with a capital ("la",
// "es" and "us" are words).
const REGIONS = {
    por: new Set(['br', 'pt', 'brazil', 'brasil', 'portugal', 'eu', 'european']),
    spa: new Set(['la', '419', 'mx', 'es', 'latam', 'latin', 'america', 'american', 'spain', 'ar', 'eu', 'european']),
    eng: new Set(['us', 'gb', 'uk', 'ca', 'au']),
    fra: new Set(['ca']),
    zho: new Set(['cn', 'tw', 'hk', 'sg', 'hans', 'hant', 'simplified', 'traditional']),
};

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
// Trackers whose bare "Dub" is the Russian dub (bareDubLang).
const RUSSIAN_TRACKERS = new Set(['rutor', 'rutracker']);
// A letter of a script other than Latin (letters of no script of their own,
// Common and Inherited, do not count: "Hawaiʻi", "µ"). On an anime release
// the Japanese, Chinese and Korean scripts do not count either: its
// original title is written in them ("Frieren (葬送のフリーレン) [Dub]").
const OTHER_SCRIPT = /[^\P{L}\p{Script=Latin}\p{Script=Common}\p{Script=Inherited}]/u;
const OTHER_SCRIPT_ANIME = /[^\P{L}\p{Script=Latin}\p{Script=Common}\p{Script=Inherited}\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u;
// Fansub naming: a line "[Group] Title - 05 ...", and the CRC32 tag
// "[1A2B3C4D]". Read one line at a time with no multiline anchors (a
// `^\s*` under the m flag rescans every following newline: quadratic on a
// description of blank lines). A group with a domain in it is a site's tag
// ("[ Torrent911.com ]", "[YTS.MX]", "[ OxTorrent.sbs ]"): a top-level
// domain those sites use, so a dotted group name ("[Some.Group]") is still
// a group. A 19xx/20xx after " - " is a year ("Movie - 2023"), not an
// episode: no numbered fansub series is near episode 1900 (Detective Conan
// and One Piece, the longest, are under 1300 in 2026).
const FANSUB_LINE = /^\[([^\]]+)\](.*)$/;
const FANSUB_NUMBER = /\s-\s(\d{1,4})(?:v\d)?\b/g;
const SITE_TAG = /\.(?:com|net|org|info|biz|io|co|me|tv|cc|to|ws|mx|ph|sbs|gg|vc|re|fm|nz|ch|si|se|is|ag|li|lol|xyz|top|site|club|pw|ru|fr|eu|uk|de|it|es|pt|br|in|am|la|ms|cx|sx|unblocked)(?![a-z])|\bwww\b/i;
const YEAR = /^(19|20)\d\d$/;
const CRC32_TAG = /\[[0-9A-F]{8}\]/i;
// Each part of the text read is cut to this many characters: release names
// and Torrentio's descriptions are a few hundred; nothing past this is a tag
// except the last lines (the tracker, the flags), so the cut keeps the last
// TAIL characters and drops the middle (cutPart).
const MAX_PART = 2048;
const TAIL = 512;

const tokenize = (text) => text.split(/[^\p{L}\p{N}]+/u).filter((token) => token.length > 0);

// Articles a release may leave off a title ("Italian.Job" for "The Italian
// Job").
const ARTICLES = new Set(['the', 'a', 'an', 'le', 'la', 'les', 'l', 'il', 'lo', 'el', 'los', 'las', 'der', 'die', 'das']);

// The word runs to cut for a list of names (the title's, the episode's):
// each name's words, and the same without a leading article when two words
// or more remain ("Italian Job"; "The English" would leave "English", the
// very tag a one-word cut takes, see titleNames), longest first.
const cutRuns = (names) => {
    const runs = [];
    for (const name of names) {
        const words = tokenize(name).map((word) => word.toLowerCase());
        if (words.length === 0) continue;
        runs.push(words);
        if (words.length > 2 && ARTICLES.has(words[0])) runs.push(words.slice(1));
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
    // Read as a language only inside a subtitle list.
    if (SUBTITLE_LIST_CODES[word] && token === token.toUpperCase()) return { kind: 'other', listLang: SUBTITLE_LIST_CODES[word] };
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

// "POR-BR", "SPA-LA": the region goes with the language before it, so it
// does not end a list of languages.
const isRegionOf = (lang, token) => REGIONS[lang] !== undefined && REGIONS[lang].has(token.toLowerCase()) &&
    (token.length > 2 || hasCapital(token));
const joinRegions = (tokens) => {
    const out = [];
    for (const token of tokens) {
        const before = out.length > 0 ? classify(out[out.length - 1]) : null;
        if (before === null || before.kind !== 'lang' || !isRegionOf(before.lang, token)) out.push(token);
    }
    return out;
};

// "[ENG JP]", "JP-ENG": JP is Japanese next to another language; anywhere
// else it is a country or part of a group's name.
const readJP = (tokens) => {
    const isLang = (token) => token !== undefined && classify(token).kind === 'lang';
    return tokens.map((token, i) => (token === 'JP' && (isLang(tokens[i - 1]) || isLang(tokens[i + 1])) ? 'JPN' : token));
};

// The addon's language line when it speaks of subtitles alone: flags and
// subtitle words ("Multi Subs / <flags>", "Subs"). Any other word ("Dual
// Audio", "Multi Audio", "Dubbed", a release name) makes the flags audio, as
// does no word at all.
const isSubtitleFlagLine = (line) => {
    const items = tokenize(line).map(classify);
    return items.length > 0 && items.every((item, i) => item.kind === 'subWord' || item.kind === 'subTag' ||
        (item.kind === 'multi' && items[i + 1] !== undefined && items[i + 1].kind === 'subWord'));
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
// The languages the flags name: { audio, subtitleLine }, the second on a line
// that speaks of subtitles alone (what they are is parseReleaseAudio's to say).
const flagLanguages = (text) => {
    const audio = new Set();
    const subtitleLine = new Set();
    for (const line of text.split('\n')) {
        const { langs } = flagsOf(line);
        if (langs.size === 0) continue;
        const into = isSubtitleFlagLine(line) ? subtitleLine : audio;
        langs.forEach((lang) => into.add(lang));
    }
    return { audio, subtitleLine };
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

// The tracker Torrentio names after ⚙️, lowercased to its letters and
// digits ("Nyaa.si" -> "nyaasi"); null when it names none.
const providerOf = (description) => {
    const match = /\u2699\uFE0F?\s*([^\n]+)/.exec(description);
    return match === null ? null : match[1].toLowerCase().replace(/[^a-z0-9]/g, '');
};

const isAnimeRelease = (text, provider) => ANIME_TRACKERS.has(provider) ||
    text.split('\n').some(isFansubLine) || CRC32_TAG.test(text);

// A bare "Dub" (no language named anywhere in the release). Rutor and
// RuTracker write it for the Russian full dub (their Ukrainian dubs say
// "Ukr"). Elsewhere it is English (the English trackers' convention) only
// in a name written in Latin letters alone: a name with Cyrillic, Greek,
// Arabic or any other script comes from a tracker whose bare "Dub" is its
// own language, and the script does not say which (Cyrillic is Russian,
// Ukrainian, Bulgarian, Serbian...), so it names none. An anime release's
// Japanese, Chinese or Korean title is no such sign (OTHER_SCRIPT_ANIME).
const bareDubLang = (text, provider, anime) => {
    if (RUSSIAN_TRACKERS.has(provider)) return 'rus';
    return (anime ? OTHER_SCRIPT_ANIME : OTHER_SCRIPT).test(text) ? null : 'eng';
};

// One part of the text, at most MAX_PART: its head and its last TAIL
// characters, where Torrentio puts its tracker and flag lines.
const cutPart = (part) => (part.length <= MAX_PART ? part :
    `${part.slice(0, MAX_PART - TAIL)}\n${part.slice(part.length - TAIL)}`);

// The text a stream's audio is read from, each part cut to MAX_PART.
const releaseText = (stream) => {
    if (!stream || typeof stream !== 'object') return '';
    const hints = stream.behaviorHints && typeof stream.behaviorHints === 'object' ? stream.behaviorHints : {};
    return [stream.name, stream.description, stream.title, hints.filename]
        .filter((part) => typeof part === 'string' && part.length > 0)
        .map(cutPart)
        .join('\n');
};

/**
 * What a stream's name says about its audio. `names` is the title's own
 * name, or a list of names (titleNames: the title's and the episode's),
 * whose words are not tags; `animeTitle` that the title is anime, whatever
 * tracker the release comes from. Returns { flags, named, subs, dub, original,
 * multi, dual, anime }: `named` the audio languages it names (ISO 639-2),
 * `subs` the subtitle languages it names, `dub` it says it is a dub,
 * `original` it says it carries the original audio (VO, VOST*, Subbed, RAW,
 * Dual Audio, MULTi), `multi` it carries more languages than it may list,
 * `anime` it is an anime release; `flags` the flag emojis, for display.
 */
const parseReleaseAudio = (stream, names, animeTitle = false) => {
    const text = releaseText(stream);
    const provider = providerOf(stream && typeof stream.description === 'string' ? cutPart(stream.description) : '');
    const { flags } = flagsOf(text);
    const flagLangs = flagLanguages(text);
    const items = readJP(joinRegions(joinPairs(withoutTitle(tokenize(text), names)))).map(classify);
    const named = new Set(flagLangs.audio);
    const subs = new Set();
    let dub = false;
    let original = false;
    let multi = false;
    let dual = false;
    const isLang = (i) => items[i] !== undefined && items[i].kind === 'lang';
    const isListed = (i) => isLang(i) || (items[i] !== undefined && items[i].listLang !== undefined);
    const isSubWord = (i) => items[i] !== undefined && items[i].kind === 'subWord';
    // A subtitle word takes every language after it ("Sub ITA ENG"); only
    // when none follows does it take the one before ("Eng Subs"), so
    // "ITA.ENG.Sub.ITA.ENG" keeps its audio.
    // A language right before a Dub word, or before a subtitle word that
    // has no languages after it, is that word's pair ("Eng Sub Ita Sub",
    // "Eng Sub Ita Dub") and ends the run of the subtitle word before it.
    // Read right to left, so each subtitle word's own run is known when the
    // one before it reaches it.
    const subtitle = new Set();
    const runsAfter = new Map();
    // A dub word in a language of its own ("Dublado", "Doblaje") takes no
    // language: "Legendas ENG Dublado" is English subtitles, Portuguese dub.
    const ownsBefore = (k) => items[k] !== undefined &&
        ((items[k].kind === 'dub' && items[k].lang === null) || (items[k].kind === 'subWord' && runsAfter.get(k) === 0));
    for (let i = items.length - 1; i >= 0; i--) {
        if (items[i].kind !== 'subWord') continue;
        let j = i + 1;
        for (; isListed(j) && !ownsBefore(j + 1); j++) subtitle.add(j);
        runsAfter.set(i, j - (i + 1));
        if (j === i + 1 && isLang(i - 1)) subtitle.add(i - 1);
    }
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
                // "Dublado" names Portuguese, whatever stands next to it.
                if (item.lang !== null) named.add(item.lang);
                else if (![i - 1, i + 1].some((k) => isLang(k) && !subtitle.has(k))) bareDub = true;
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
                if (subtitle.has(i)) subs.add(item.listLang);
                break;
        }
    });
    const anime = isAnimeRelease(text, provider);
    const ofAnime = anime || animeTitle;
    // The flags of a "Multi Subs" line the name says nothing of: audio, or
    // on anime subtitles, but for the language of a bare Dub: the one the
    // tracker or the name's script says (bareDubLang), else the flags' that
    // is neither the original nor, where the script rules it out, English.
    const unsaid = [...flagLangs.subtitleLine].filter((lang) => !named.has(lang) && !subs.has(lang));
    const dubLang = bareDub && named.size === 0 ? bareDubLang(text, provider, ofAnime) : null;
    const dubbed = ofAnime && bareDub && named.size === 0 ? unsaid.filter((lang) => lang !== 'jpn' && lang !== 'eng') : [];
    const audioFlags = !ofAnime ? unsaid : (dubLang === 'rus' || (dubLang === 'eng' && unsaid.includes('eng')) ? [dubLang] : dubbed);
    unsaid.forEach((lang) => (audioFlags.includes(lang) ? named : subs).add(lang));
    // A bare "Dub" when nothing else names the language (a Rutor release
    // flagged Russian with "| Dub |" is the Russian dub): see bareDubLang.
    if (dubLang !== null && named.size === 0) named.add(dubLang);
    // "Dual Audio" that lists no language: English plus the original.
    if (dual && named.size === 0) named.add('eng');
    // A dual release is one more language than it may list.
    if (dual) multi = multi || named.size < 2;
    return { flags, named, subs, dub, original, multi, dual, anime };
};

/** Every audio language a list of streams names; `names` and `animeTitle` as in parseReleaseAudio. */
const namedLanguages = (streams, names, animeTitle = false) => {
    const out = new Set();
    for (const stream of streams) parseReleaseAudio(stream, names, animeTitle).named.forEach((lang) => out.add(lang));
    return [...out];
};

module.exports = { parseReleaseAudio, namedLanguages, releaseText, flagsOf, titleNames, COUNTRY_LANG };
