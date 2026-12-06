// Parse an addon stream's title text into quality facets, then curate the best
// pick per quality tier. Addons (Torrentio chiefly) encode resolution, size and
// seeders in the name/description strings, so this is best-effort text parsing:
// anything we can't classify falls through to the "all streams" bucket rather than
// being mis-tiered. Bitrate is not reported by addons; since every stream here is
// the SAME title (same runtime), file SIZE is a faithful proxy for bitrate, so we
// rank "highest bitrate / quality" by size within a tier. The colour format (HDR
// or not, which kind) is NOT parsed here: it is common/colourKind's answer, from
// the best evidence there is (measured, probed, then the name).

// Plain CommonJS (jest requires it directly: tests/streamQuality.spec.js).
//
// Shapes. A stream is the addon's object (the UI attaches onClick, deep links,
// etc.). A quality is { resolution, hdr, colour, size, seeders, flags, langs }. A pick
// is { tierKey, label, entry, candidates }: `candidates` is the tier's OWN
// ranked list and `entry` is always candidates[0], so consumers that only read
// `entry` keep the exact pre-candidates behavior; the tiles use the tail to
// offer "switch to the next source in this tier". A screen is
// { hdr, resolutionHeight }.

const { resolveColour, streamText, colourKey } = require('../../../common/colourKind');
const { isSameTorrent, namesEpisodeFile } = require('./cachedEpisodeMatch');

const SIZE_UNITS = { tb: 1099511627776, tib: 1099511627776, gb: 1073741824, gib: 1073741824, mb: 1048576, mib: 1048576 };

// Human-readable size for a byte count (the display counterpart of parseSize).
const formatSize = (bytes) => {
    if (!bytes) return null;
    const gb = bytes / SIZE_UNITS.gb;
    if (gb >= 1) return `${gb.toFixed(1)} GB`;
    return `${Math.round(bytes / SIZE_UNITS.mb)} MB`;
};

const parseSize = (text) => {
    const m = /([\d.]+)\s*(tib|tb|gib|gb|mib|mb)/i.exec(text);
    if (!m) return null;
    const n = parseFloat(m[1]);
    const unit = SIZE_UNITS[m[2].toLowerCase()];
    return (isNaN(n) || !unit) ? null : Math.round(n * unit);
};

const parseSeeders = (text) => {
    // Torrentio: "👤 16". Others: "Seeders: 16" / "16 seeds".
    const m = /👤\s*(\d+)/.exec(text) || /(?:seeders?|seeds)\D{0,3}(\d+)/i.exec(text) || /(\d+)\s*(?:seeders?|seeds)/i.exec(text);
    return m ? parseInt(m[1], 10) : null;
};

const parseResolution = (text) => {
    if (/\b(4k|2160p?|uhd)\b/i.test(text)) return 2160;
    if (/\b1440p?\b/i.test(text)) return 1440;
    if (/\b1080p?\b|\bfhd\b/i.test(text)) return 1080;
    if (/\b720p?\b|\bhd\b/i.test(text)) return 720;
    if (/\b480p?\b|\bsd\b/i.test(text)) return 480;
    return null;
};

// The standard frame sizes the tiers name.
const STANDARD_FRAMES = [
    { resolution: 2160, width: 3840, height: 2160 },
    { resolution: 1440, width: 2560, height: 1440 },
    { resolution: 1080, width: 1920, height: 1080 },
    { resolution: 720, width: 1280, height: 720 },
    { resolution: 480, width: 854, height: 480 },
];

// The resolution class of a file mpv read (the store's facts.video): the
// standard frame it was cut from. A frame other than 16:9 keeps ONE edge of
// its source frame and changes the other, so the edge that is still standard
// names the class:
// - the SHORT edge, first: ultrawide and 4:3 frames keep the height
//   (3440x1440 is 1440p, 2560x1080 is 1080p, 1440x1080 is 1080p);
// - else the LONG edge: a scope crop keeps the width (1920x800 is 1080p,
//   3840x1600 is 4K, though their short edges are near 720 and 1440).
// "Standard" allows an encode a few pixels off (STANDARD_SLACK). With
// neither edge standard (DCI 4096x1716, PAL 720x576) it is the larger of the
// classes each edge is nearest. Edges, not width and height, so a portrait
// frame (1080x1920) classes like its landscape twin. With one side read, it
// is taken as that side (width or height); null when neither side is usable.
const STANDARD_SLACK = 0.02;
const fileResolution = (video) => {
    const usable = (n) => typeof n === 'number' && Number.isFinite(n) && n > 0;
    if (!video || typeof video !== 'object') return null;
    const nearest = (side, value) => STANDARD_FRAMES.reduce((best, frame) =>
        (Math.abs(frame[side] - value) < Math.abs(best[side] - value) ? frame : best)).resolution;
    const standard = (side, value) => {
        const frame = STANDARD_FRAMES.find((f) => Math.abs(f[side] - value) <= f[side] * STANDARD_SLACK);
        return frame ? frame.resolution : null;
    };
    const w = usable(video.width) ? video.width : null;
    const h = usable(video.height) ? video.height : null;
    if (w !== null && h !== null) {
        const long = Math.max(w, h);
        const short = Math.min(w, h);
        const byHeight = standard('height', short);
        if (byHeight !== null) return byHeight;
        const byWidth = standard('width', long);
        if (byWidth !== null) return byWidth;
        return Math.max(nearest('width', long), nearest('height', short));
    }
    if (w !== null) return nearest('width', w);
    if (h !== null) return nearest('height', h);
    return null;
};

// Country (from a flag emoji) -> ISO 639-2 language code. Torrentio marks audio
// languages with country flags; this maps the common ones. Unmapped flags are
// still shown, they just don't participate in language matching.
const COUNTRY_LANG = {
    GB: 'eng', US: 'eng', AU: 'eng', CA: 'eng', IE: 'eng', NZ: 'eng',
    IT: 'ita', FR: 'fra', DE: 'deu', AT: 'deu', ES: 'spa', MX: 'spa', AR: 'spa',
    PT: 'por', BR: 'por', RU: 'rus', JP: 'jpn', KR: 'kor', CN: 'zho', TW: 'zho',
    IL: 'heb', NL: 'nld', PL: 'pol', SE: 'swe', NO: 'nor', DK: 'dan', FI: 'fin',
    GR: 'ell', TR: 'tur', SA: 'ara', AE: 'ara', EG: 'ara', IN: 'hin', TH: 'tha',
    VN: 'vie', CZ: 'ces', HU: 'hun', RO: 'ron', UA: 'ukr', ID: 'ind', RS: 'srp',
    HR: 'hrv', BG: 'bul', SK: 'slk',
};

// Extract flag emojis (pairs of regional-indicator symbols) + their languages.
const parseLanguages = (text) => {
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
    if (/\bmulti\b/i.test(text)) langs.add('multi');
    return { flags, langs };
};

// Returns { resolution, hdr, colour, size, seeders, flags, langs, sameTorrent }
// for one stream. `colour` is THE colour answer (common/colourKind: measured,
// probed, named or none) and `hdr` its yes / no / null-for-unknown.
// `remembered` is the colour store's record for this stream's file, when there
// is one; the resolution, like the colour, is the file's when mpv read it, the
// name's otherwise. `sameTorrent`: the stream comes from the torrent the
// viewer last played this title from (`watching`, see `continuity`) AND names
// this episode's file in it (namesEpisodeFile): a pack stream that leaves the
// file to the engine's guess could play another episode.
const parseStream = (stream, remembered, watching) => {
    const text = `${stream.name || ''} ${stream.description || ''}`;
    const { flags, langs } = parseLanguages(text);
    const colour = resolveColour({ remembered, text: streamText(stream) });
    const facts = remembered && typeof remembered === 'object' ? remembered.facts : null;
    return {
        resolution: fileResolution(facts && facts.video) ?? parseResolution(text),
        hdr: colour.hdr,
        colour,
        size: parseSize(text),
        seeders: parseSeeders(text),
        flags,
        langs,
        sameTorrent: watching !== null && watching !== undefined &&
            isSameTorrent(stream, watching.infoHash) &&
            namesEpisodeFile(stream, watching.season, watching.episode),
    };
};

// The continuity term of every ranking below: a stream from the torrent the
// viewer is already watching this title from (a season pack holding the next
// episode) needs no new swarm, its peers are connected and its pieces often
// partly on disk, so it outranks an otherwise acceptable rival. It is the
// FIRST key of each ordering, applied only within what that ordering already
// accepts (the wanted language, a tier), never a way around them.
const continuity = (entry) => (entry.quality.sameTorrent ? 1 : 0);
const byContinuity = (a, b) => continuity(b) - continuity(a);

// Language preference score for a stream. Explicit match (or MULTi) beats all;
// releases with NO language markers are assumed English (Torrentio only flags
// non-English/multi audio), so they half-match when English is wanted; a stream
// explicitly marked as OTHER languages ranks last.
const langScore = (quality, lang) => {
    if (!lang) return 1;
    if (quality.langs.has(lang) || quality.langs.has('multi')) return 2;
    if (quality.langs.size === 0) return lang === 'eng' ? 2 : 1;
    return 0;
};

// The four quality tiers, most-capable first. `match` is exclusive so a 4K HDR
// stream only ever fills the 4K HDR tier (not the 4K one). The HDR tiers take
// streams KNOWN to be HDR (`hdr === true`, from any evidence); the plain tiers
// take SDR and UNKNOWN alike, because their labels claim a resolution only
// (see common/colourKind for what unknown means).
const TIERS = [
    { key: '4k-hdr', label: '4K HDR', hdr: true, match: (q) => (q.resolution ?? 0) >= 2160 && q.hdr === true },
    { key: '1080-hdr', label: '1080p HDR', hdr: true, match: (q) => q.resolution === 1080 && q.hdr === true },
    { key: '4k', label: '4K', hdr: false, match: (q) => (q.resolution ?? 0) >= 2160 && q.hdr !== true },
    { key: '1080', label: '1080p', hdr: false, match: (q) => q.resolution === 1080 && q.hdr !== true },
];

const bySizeDesc = (a, b) => (b.quality.size || 0) - (a.quality.size || 0);
const bySeedersDesc = (a, b) => (b.quality.seeders || 0) - (a.quality.seeders || 0);
// Within a tier: the torrent being watched first, then the biggest file.
const byTierPreference = (a, b) => byContinuity(a, b) || bySizeDesc(a, b);

// Curate in two passes. Pass 1: the best stream of each tier IN the wanted
// language (explicit flag or MULTi; unmarked releases count as English). Pass 2:
// the best stream of each tier regardless of language. Language picks lead,
// overall picks follow, deduplicated (when the language pick IS the overall best,
// it appears once). Returns { picks, rest }.
// If nothing matches any tier at all, the single best-available stream becomes
// the one pick so the user always has a curated option.
// `colourOf(stream)` is the colour store's record for a stream (undefined when
// none is known); absent, every stream is judged by its name alone.
// `watching`: { infoHash, season, episode }, the torrent this title was last
// played from (the core's lastStream) and the episode being picked, for the
// continuity term; absent, no stream has it.
const curateStreams = (streams, lang, colourOf, watching) => {
    const withQuality = streams.map((stream) => ({
        stream,
        quality: parseStream(stream, typeof colourOf === 'function' ? colourOf(stream) : undefined, watching),
    }));
    const byLangThenSize = (a, b) => (langScore(b.quality, lang) - langScore(a.quality, lang)) || byTierPreference(a, b);
    const used = new Set();
    const picks = [];

    // Pass 1 - wanted language, per tier.
    for (const tier of TIERS) {
        const candidates = withQuality
            .filter((s) => !used.has(s.stream) && tier.match(s.quality) && langScore(s.quality, lang) === 2)
            .sort(byTierPreference);
        if (candidates.length) {
            used.add(candidates[0].stream);
            picks.push({ tierKey: `${tier.key}-lang`, label: tier.label, entry: candidates[0], candidates });
        }
    }

    // Pass 2 - the overall best per tier (computed over ALL candidates, so it is
    // genuinely the top stream regardless of language); skipped when it already
    // appears as a language pick (dedup).
    for (const tier of TIERS) {
        const candidates = withQuality.filter((s) => tier.match(s.quality)).sort(byTierPreference);
        if (candidates.length && !used.has(candidates[0].stream)) {
            used.add(candidates[0].stream);
            picks.push({ tierKey: tier.key, label: tier.label, entry: candidates[0], candidates });
        }
    }

    if (picks.length === 0 && withQuality.length) {
        const ranked = withQuality.slice().sort((a, b) => byLangThenSize(a, b) || bySeedersDesc(a, b));
        used.add(ranked[0].stream);
        picks.push({ tierKey: 'best', label: 'Best available', entry: ranked[0], candidates: ranked });
    }

    // The expanded list also leads with the wanted language.
    const rest = withQuality.filter((s) => !used.has(s.stream)).sort(byLangThenSize);
    return { picks, rest };
};

// Choose what a preset recommends (highlighted + what "Watch" plays).
//   quality: the highest tier present (picks are tier-ordered), pure quality.
//   speed:   the most-seeded stream of the WHOLE list (picks + rest), pure speed,
//            deliberately ignoring quality; ties broken by smaller file (lighter
//            downloads start faster).
//   auto:    the tier the screen can show; if the exact tier is absent, take the
//            highest-quality pick (at or above the screen downscales cleanly).
//            An HDR screen wants a stream KNOWN to be HDR; an SDR screen takes
//            SDR or unknown (the player tone maps either way).
// Every preset puts continuity first: within what it accepts, a stream from
// the torrent the viewer is watching from wins (see `continuity`).
// Returns { entry, label, tierKey, pickIndex } where pickIndex is the index into
// picks when the recommendation is one of them, or -1 (speed can recommend a
// stream outside the curated picks).
const recommendStream = ({ picks, rest }, preset, screen, lang) => {
    if (!picks.length && !rest.length) return null;

    if (preset === 'speed') {
        // Fastest within the wanted language when possible; pure seeders otherwise.
        // The whole pool is speed-ranked (seeders desc, ties broken by the smaller
        // file - lighter downloads start faster); the head is the recommendation
        // and the ranked tail feeds the Fastest tile's switch-source control.
        const all = picks.map((p) => p.entry).concat(rest);
        const withLang = lang ? all.filter((e) => langScore(e.quality, lang) === 2) : all;
        const pool = withLang.length ? withLang : all;
        const bySpeed = (a, b) => {
            // A connected swarm beats any seeder count on paper.
            const continued = byContinuity(a, b);
            if (continued !== 0) return continued;
            const seeders = (b.quality.seeders || 0) - (a.quality.seeders || 0);
            if (seeders !== 0) return seeders;
            const sizeA = a.quality.size || Infinity, sizeB = b.quality.size || Infinity;
            return sizeA === sizeB ? 0 : sizeA - sizeB;
        };
        const ranked = pool.slice().sort(bySpeed);
        const best = ranked[0];
        const pickIndex = picks.findIndex((p) => p.entry === best);
        return { entry: best, label: 'Fastest', tierKey: 'fastest', pickIndex, candidates: ranked };
    }

    if (!picks.length) return null;

    // The chosen language outranks EVERYTHING: every preset recommends within
    // the language-matching picks when any exist, and only falls back to the
    // full pick list when the language simply is not available.
    const langPicks = lang ? picks.filter((p) => langScore(p.entry.quality, lang) === 2) : picks;
    const pool = langPicks.length ? langPicks : picks;

    // Both remaining presets rank the pool by continuity first (a pick from
    // the torrent being watched), then by their own preference; the sort is
    // stable, so ties keep the pool's tier order.
    const head = (ranking) => {
        const chosen = pool.slice().sort((a, b) => byContinuity(a.entry, b.entry) || ranking(a, b))[0];
        return { entry: chosen.entry, label: chosen.label, tierKey: chosen.tierKey, pickIndex: picks.indexOf(chosen) };
    };

    if (preset === 'auto' && screen) {
        const wantHdr = !!screen.hdr;
        const wantRes = screen.resolutionHeight >= 2160 ? 2160 : 1080;
        // The tier the screen can show; when it is absent the tier order
        // (highest first) decides, which downscales cleanly.
        const fitsScreen = (p) => {
            const q = p.entry.quality;
            const res = (q.resolution ?? 0) >= 2160 ? 2160 : (q.resolution === 1080 ? 1080 : q.resolution);
            return res === wantRes && (wantHdr ? q.hdr === true : q.hdr !== true) ? 1 : 0;
        };
        return head((a, b) => fitsScreen(b) - fitsScreen(a));
    }

    // quality (default): the pool is tier-ordered, so its head is the highest
    // tier available in the chosen language.
    return head(() => 0);
};

// How many probes one title may spend. A probe can only move a stream out of
// a PLAIN tier (unknown -> HDR) or confirm it there, so the decisions it can
// change are the plain tiers' heads: one per plain tier per curation pass
// (wanted language, overall). That is one full set of the tiles a probe can
// re-tier; past it the rest stay named-only.
const PROBES_PER_TITLE = TIERS.filter((tier) => !tier.hdr).length * 2;

// The streams worth probing, best first: those whose answer can change a
// decision on screen, and only while it is unknown. That is the Auto
// recommendation (when unknown) and the head of every plain tier (an unknown
// head that is really HDR belongs in the HDR tier, and on an HDR screen Auto
// would take it). Torrents only (only they can be probed), never a stream
// already answered by any evidence, and never more than `limit`.
const probeCandidates = ({ picks }, rec, limit) => {
    const plain = new Set(TIERS.filter((tier) => !tier.hdr).flatMap((tier) => [tier.key, `${tier.key}-lang`]));
    const ordered = [];
    if (rec && rec.entry) ordered.push(rec.entry);
    for (const pick of picks) {
        if (plain.has(pick.tierKey) || pick.tierKey === 'best') ordered.push(pick.entry);
    }
    const out = [];
    for (const entry of ordered) {
        if (out.length >= limit) break;
        if (out.includes(entry)) continue;
        if (entry.quality.colour.source !== 'none') continue;
        if (colourKey(entry.stream) === null) continue;
        out.push(entry);
    }
    return out;
};

// Language code -> representative country, covering the full ISO 639-2 catalog
// the language picker lists (COUNTRY_LANG above only covers what torrent names
// carry, ~40 languages - every other row fell back to the 🌐 globe). Where ISO
// 639-2 has two spellings (bibliographic/terminological: ger/deu, fre/fra ...)
// BOTH are keys, so lookups work regardless of which form a code arrives in.
// A representative country is an editorial pick (eng -> GB, spa -> ES); truly
// country-less languages (Esperanto, Interlingua, Latin scripts aside) keep 🌐.
const LANG_COUNTRY = {
    aar: 'DJ', abk: 'GE', afr: 'ZA', aka: 'GH', alb: 'AL', sqi: 'AL', amh: 'ET',
    ara: 'SA', arg: 'ES', arm: 'AM', hye: 'AM', asm: 'IN', ava: 'RU', aym: 'BO',
    aze: 'AZ', bak: 'RU', bam: 'ML', baq: 'ES', eus: 'ES', bel: 'BY', ben: 'BD',
    bih: 'IN', bis: 'VU', bos: 'BA', bre: 'FR', bul: 'BG', bur: 'MM', mya: 'MM',
    cat: 'AD', ces: 'CZ', cze: 'CZ', cha: 'GU', che: 'RU', chi: 'CN', zho: 'CN',
    chv: 'RU', cor: 'GB', cos: 'FR', cre: 'CA', cym: 'GB', wel: 'GB', dan: 'DK',
    deu: 'DE', ger: 'DE', div: 'MV', dut: 'NL', nld: 'NL', dzo: 'BT', ell: 'GR',
    gre: 'GR', eng: 'GB', est: 'EE', ewe: 'GH', fao: 'FO', fas: 'IR', per: 'IR',
    fij: 'FJ', fin: 'FI', fra: 'FR', fre: 'FR', fry: 'NL', ful: 'SN', geo: 'GE',
    kat: 'GE', gla: 'GB', gle: 'IE', glg: 'ES', glv: 'IM', grn: 'PY', guj: 'IN',
    hat: 'HT', hau: 'NG', heb: 'IL', her: 'NA', hin: 'IN', hmo: 'PG', hrv: 'HR',
    hun: 'HU', ibo: 'NG', ice: 'IS', isl: 'IS', iii: 'CN', iku: 'CA', ind: 'ID',
    ita: 'IT', jav: 'ID', jpn: 'JP', kal: 'GL', kan: 'IN', kas: 'IN', kau: 'NG',
    kaz: 'KZ', khm: 'KH', kik: 'KE', kin: 'RW', kir: 'KG', kom: 'RU', kon: 'CD',
    kor: 'KR', kua: 'NA', kur: 'IQ', lao: 'LA', lat: 'VA', lav: 'LV', lim: 'NL',
    lin: 'CD', lit: 'LT', ltz: 'LU', lub: 'CD', lug: 'UG', mac: 'MK', mkd: 'MK',
    mah: 'MH', mal: 'IN', mao: 'NZ', mri: 'NZ', mar: 'IN', may: 'MY', msa: 'MY',
    mlg: 'MG', mlt: 'MT', mon: 'MN', nau: 'NR', nav: 'US', nbl: 'ZA', nde: 'ZW',
    ndo: 'NA', nep: 'NP', nno: 'NO', nob: 'NO', nor: 'NO', nya: 'MW', oci: 'FR',
    oji: 'CA', ori: 'IN', orm: 'ET', oss: 'GE', pan: 'IN', pol: 'PL', por: 'PT',
    pus: 'AF', que: 'PE', roh: 'CH', ron: 'RO', rum: 'RO', run: 'BI', rus: 'RU',
    sag: 'CF', san: 'IN', sin: 'LK', slk: 'SK', slo: 'SK', slv: 'SI', sme: 'NO',
    smo: 'WS', sna: 'ZW', snd: 'PK', som: 'SO', sot: 'LS', spa: 'ES', srd: 'IT',
    srp: 'RS', ssw: 'SZ', sun: 'ID', swa: 'TZ', swe: 'SE', tah: 'PF', tam: 'IN',
    tat: 'RU', tel: 'IN', tgk: 'TJ', tgl: 'PH', tha: 'TH', tib: 'CN', bod: 'CN',
    tir: 'ER', ton: 'TO', tsn: 'BW', tso: 'ZA', tuk: 'TM', tur: 'TR', twi: 'GH',
    uig: 'CN', ukr: 'UA', urd: 'PK', uzb: 'UZ', ven: 'ZA', vie: 'VN', wln: 'BE',
    wol: 'SN', xho: 'ZA', yid: 'IL', yor: 'NG', zha: 'CN', zul: 'ZA',
};

const countryFlag = (country) =>
    String.fromCodePoint(0x1F1E6 + country.charCodeAt(0) - 65, 0x1F1E6 + country.charCodeAt(1) - 65);

// Representative flag emoji for a language code. The direct table first; the
// COUNTRY_LANG reverse scan stays as a safety net for any code that reaches us
// in a form the table does not spell.
const flagFor = (lang) => {
    if (LANG_COUNTRY[lang]) {
        return countryFlag(LANG_COUNTRY[lang]);
    }
    for (const country of Object.keys(COUNTRY_LANG)) {
        if (COUNTRY_LANG[country] === lang) {
            return countryFlag(country);
        }
    }
    return null;
};

// Every language that appears (explicitly) across the given streams.
const availableLanguages = (streams) => {
    const out = new Set();
    for (const stream of streams) {
        const { langs } = parseLanguages(`${stream.name || ''} ${stream.description || ''}`);
        langs.forEach((l) => { if (l !== 'multi') out.add(l); });
    }
    return [...out];
};

module.exports = {
    parseStream,
    fileResolution,
    curateStreams,
    recommendStream,
    probeCandidates,
    PROBES_PER_TITLE,
    flagFor,
    availableLanguages,
    formatSize,
    TIERS,
};
