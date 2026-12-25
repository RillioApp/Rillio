// Copyright (C) 2017-2026 Smart code 203358507

// Which audio the viewer wants, what each stream carries, and how well the
// two match: the language term of the stream ranking (streamQuality.js) and
// the language the player picks its audio track in (Player.tsx), from ONE
// place so the stream ranked first for a language then plays in it.
//
// Plain CommonJS (jest requires it directly: tests/streamAudio.spec.js).
//
// THE WANT (wantedAudio), in order:
//   1. the series' remembered audio language (the core's
//      StreamItemState.audioLanguage, newest choice in the title: a track
//      picked in the player or a language picked on the streams page): the
//      viewer's own choice for this show. "und" asks for nothing;
//   2. the audio language setting (Settings > Player, default "eng"), which
//      may be ORIGINAL: the title's original audio, dubs ranked below it.
//
// THE EVIDENCE, strongest first (streamAudio):
//   1. CONFIRMED: the audio tracks mpv reported for the file (the colour
//      store's facts, written when the file is played in the shell, or read
//      by the stream info window or a probe), else for another file of the
//      same torrent (a season pack: one played episode tells the others;
//      every read file must agree, see torrentConfirmed);
//   2. NAMED: what the release name says (common/releaseAudio.js);
//   3. PRESUMED: a release that names no audio language carries the
//      audio it was made in: Japanese for anime (the title's id is an
//      anime catalog's, the release comes from anime naming or trackers, or
//      most of the title's releases do), English otherwise (Torrentio, the
//      main source, flags every non-English audio it detects; a western
//      release without a flag is English).
// Non-torrent streams (debrid and other direct links) have no confirmed
// evidence: their links are signed per request, so keying a memory by url
// would rarely meet the same file again; they rank by name.
//
// THE MATCH (audioLevel), higher is better:
//   3 confirmed: the file has a track in the wanted language;
//   2 match:     the name says so, or the release is unmarked and presumed
//                to carry it (the ranking's "in the wanted language");
//   1 maybe:     no preference, MULTi without the language listed, an
//                unmarked release presumed to carry another language, a
//                file whose untagged track might be it, a release that
//                names no audio but English subtitles (for English), or
//                (Original, the original language unknown) a MULTi or Dual
//                Audio release;
//   0 no:        confirmed or named other languages only, any other
//                subtitle-only mention of the language, an explicit dub in
//                Original mode.

const langs = require('langs');
const { parseReleaseAudio, titleNames } = require('./releaseAudio');

// The audio language setting's value for "the title's original audio".
const ORIGINAL = 'original';
// ISO 639-2 "undetermined": what the series memory records for a pick of a
// track without a language; it asks for no language.
const UNDETERMINED = 'und';
// The match level at and above which a stream is "in the wanted language".
const MATCH = 2;

// Catalogs whose ids are anime (Kitsu, MyAnimeList, AniList, AniDB addons).
const ANIME_ID = /^(kitsu|mal|anilist|anidb):/i;

// Every spelling of every language -> its ISO 639-2 (T) code: codes first,
// then names (a code never loses to another language's name), and the
// catalog's first language for a spelling two share ('chi' is Chinese, not
// a later variant listing it too).
const byCode = new Map();
const byName = new Map();
for (const language of langs.all()) {
    const code = language['2T'] || language['2'];
    for (const [map, fields] of [[byCode, ['1', '2', '2B', '2T', '3']], [byName, ['name', 'local']]]) {
        for (const field of fields) {
            const tag = language[field];
            if (typeof tag === 'string' && tag.length > 0 && !map.has(tag.toLowerCase())) map.set(tag.toLowerCase(), code);
        }
    }
}
const lookupTag = (tag) => byCode.get(tag) ?? byName.get(tag);

/**
 * The ISO 639-2 (T) code for a language tag in any spelling a file or a
 * setting uses ('en', 'eng', 'ger', 'pt-BR', 'English'); null for no
 * language ('und', 'mul', 'zxx', '', mpv's "Track 1", an unknown tag).
 */
const audioCode = (tag) => {
    if (typeof tag !== 'string') return null;
    const clean = tag.trim().toLowerCase();
    if (clean.length === 0) return null;
    return lookupTag(clean) ?? lookupTag(clean.split(/[-_]/)[0]) ?? null;
};

/**
 * The audio the viewer wants: { lang, original }. `lang` an ISO 639-2 code
 * or null (no language asked); `original` the setting asks for the title's
 * original audio. `seriesAudioLanguage` is the series memory as recorded
 * (null when there is none), `audioLanguage` the setting.
 */
const wantedAudio = ({ seriesAudioLanguage, audioLanguage }) => {
    const series = typeof seriesAudioLanguage === 'string' && seriesAudioLanguage !== UNDETERMINED ?
        audioCode(seriesAudioLanguage)
        :
        null;
    if (series !== null) return { lang: series, original: false };
    if (audioLanguage === ORIGINAL) return { lang: null, original: true };
    return { lang: audioCode(audioLanguage), original: false };
};

const isAnimeId = (metaId) => typeof metaId === 'string' && ANIME_ID.test(metaId);

/**
 * Everything the ranking needs about the audio of one title's streams:
 * the want, the names whose words are not tags (the title's, the
 * episode's: releaseAudio.titleNames), whether the title is anime, and the
 * torrent-level audio the colour store read (torrentAudio, see
 * readTorrentAudio). A title is anime when its id is an anime catalog's,
 * or when most of its streams are anime releases (a Cinemeta id for a show
 * the anime trackers carry).
 */
const audioContext = ({ want, metaId = null, titleName = null, episodeName = null, streams = [], torrentAudio = {} }) => {
    const names = titleNames(titleName, episodeName);
    const animeReleases = streams.filter((stream) => parseReleaseAudio(stream, names).anime).length;
    return {
        lang: want.lang,
        original: want.original,
        titleNames: names,
        anime: isAnimeId(metaId) || (streams.length > 0 && animeReleases * 2 > streams.length),
        torrentAudio: torrentAudio && typeof torrentAudio === 'object' ? torrentAudio : {},
    };
};

/**
 * The title's original language as the ranking decided it (Japanese for an
 * anime title), or null when it is not known: what the player is handed
 * (common/titleOriginalAudio), since it sees one stream, not the title's
 * releases the decision was made on.
 */
const titleOriginalOf = (ctx) => (ctx.anime ? 'jpn' : null);
// The version of the rules that decide it (audioContext's anime majority,
// releaseAudio's anime release): bump it with any change to them, so a
// remembered decision made under the old rules gives way to the next one.
const TITLE_ORIGINAL_RULES = 1;

// One file's audio as the store read it: { langs, unlabeled }, null when
// it reported no audio track at all.
const fileConfirmed = (tracks) => {
    if (!Array.isArray(tracks) || tracks.length === 0) return null;
    const codes = tracks.map((track) => audioCode(track));
    return { langs: new Set(codes.filter((code) => code !== null)), unlabeled: codes.filter((code) => code === null).length };
};

// A torrent's audio from its read files: the languages EVERY read file has
// (a pack whose episodes differ confirms only what they share), and the
// most untagged tracks any of them has. null when no file reported audio.
const torrentConfirmed = (files) => {
    const read = (Array.isArray(files) ? files : []).map(fileConfirmed).filter((file) => file !== null);
    if (read.length === 0) return null;
    const shared = new Set([...read[0].langs].filter((lang) => read.every((file) => file.langs.has(lang))));
    return { langs: shared, unlabeled: Math.max(...read.map((file) => file.unlabeled)) };
};

/**
 * What the files tell of a stream's audio: { langs, unlabeled, source }
 * ('file': its own file was read; 'torrent': another file of its torrent
 * was), or null. `remembered` is the colour store's record for the
 * stream's file.
 */
const confirmedAudio = (stream, remembered, torrentAudio) => {
    const facts = remembered && typeof remembered === 'object' ? remembered.facts : null;
    const own = facts && typeof facts === 'object' && Array.isArray(facts.audio) ?
        fileConfirmed(facts.audio.map((track) => (track && typeof track === 'object' ? track.lang : null)))
        :
        null;
    if (own !== null) return { ...own, source: 'file' };
    if (!stream || typeof stream.infoHash !== 'string' || !torrentAudio) return null;
    const pack = torrentConfirmed(torrentAudio[stream.infoHash.toLowerCase()]);
    return pack !== null ? { ...pack, source: 'torrent' } : null;
};

/**
 * A stream's audio evidence under a title's audio context: the name's
 * (parseReleaseAudio), the files' (`confirmed`), the original language
 * when it is known (`originalLang`: Japanese for anime) and what an
 * unmarked release is presumed to carry (`presumed`).
 */
const streamAudio = (stream, remembered, ctx) => {
    const release = parseReleaseAudio(stream, ctx.titleNames, ctx.anime);
    const originalLang = ctx.anime || release.anime ? 'jpn' : null;
    return {
        ...release,
        confirmed: confirmedAudio(stream, remembered, ctx.torrentAudio),
        originalLang,
        presumed: originalLang ?? 'eng',
    };
};

// The release names no audio at all (subtitle tags do not count).
const unmarked = (audio) => audio.named.size === 0 && !audio.multi && !audio.dub;

/** How well a stream's audio evidence matches the context's want (0 to 3, see the header). */
const audioLevel = (audio, ctx) => {
    if (ctx.lang === null && !ctx.original) return 1;
    const target = ctx.lang ?? audio.originalLang;
    if (target === null) {
        // Original, and the title's original language is unknown: what the
        // name says about originality. One audio, the original (unmarked,
        // VO, VOSTFR, Subbed) matches. Several languages with the original
        // among them (MULTi.TRUEFRENCH, Dual Audio) are a maybe: the player
        // cannot tell which track is the original and plays the file's
        // default, often the dub. A dub alone is a no.
        if (unmarked(audio)) return MATCH;
        if (audio.multi || audio.dual) return 1;
        if (audio.original) return MATCH;
        if (audio.dub) return 0;
        return 1;
    }
    const named = audio.original && audio.originalLang !== null ? new Set([...audio.named, audio.originalLang]) : audio.named;
    if (ctx.original && audio.dub && !named.has(target)) return 0;
    if (audio.confirmed !== null) {
        if (audio.confirmed.langs.has(target)) return 3;
        // Every track tagged, none in the language: a confirmed no.
        if (audio.confirmed.unlabeled === 0) return 0;
    }
    if (named.has(target)) return MATCH;
    // Several audio languages, not all listed: a maybe, whatever its
    // subtitles ("Multi Audio Eng Sub" may well carry English audio too).
    if (audio.multi) return 1;
    // Subtitles in the language, on a release that names no audio: the
    // original's own subtitles take nothing from it (a Japanese release with
    // Japanese among its subtitles is still Japanese). English ones are a
    // maybe: a western release is presumed to speak it ("BluRay.English.Subs"
    // is as often an English film as a foreign one), and an anime release
    // has them whether it says so or not, so it ranks like one that does
    // not. Any other subtitle language is a no.
    if (audio.subs.has(target)) {
        if (!unmarked(audio)) return 0;
        if (target === audio.originalLang) return MATCH;
        return target === 'eng' ? 1 : 0;
    }
    if (unmarked(audio)) return audio.presumed === target ? MATCH : 1;
    return 0;
};

const matchesAudio = (audio, ctx) => audioLevel(audio, ctx) >= MATCH;

/**
 * What the streams list shows of a stream's audio: { langs, source }, the
 * languages the files confirmed ('file' / 'torrent') or the name names
 * ('name'); null when neither says anything.
 */
const shownAudio = (audio) => {
    if (audio.confirmed !== null && audio.confirmed.langs.size > 0) {
        return { langs: [...audio.confirmed.langs], source: audio.confirmed.source };
    }
    if (audio.named.size > 0) return { langs: [...audio.named], source: 'name' };
    return null;
};

/**
 * The colour store's torrent audio answer (POST /colour/audio), checked:
 * { "<infohash>": [[tag | null, ...], ...] }. Throws on any other shape:
 * the caller says so and ranks by name.
 */
const readTorrentAudio = (body) => {
    if (body === null || typeof body !== 'object' || Array.isArray(body)) {
        throw new Error(`colour/audio: not an object: ${JSON.stringify(body)}`);
    }
    const out = {};
    for (const [infoHash, files] of Object.entries(body)) {
        const valid = Array.isArray(files) && files.every((file) => Array.isArray(file) && file.every((tag) => tag === null || typeof tag === 'string'));
        if (!valid) throw new Error(`colour/audio: malformed files for ${infoHash}: ${JSON.stringify(files)}`);
        out[infoHash.toLowerCase()] = files;
    }
    return out;
};

/**
 * The languages the player tries for the audio track, in order: the
 * series' remembered language, then the setting's (ORIGINAL: the title's
 * original language, from this stream and the title's id (see streamAudio)
 * or else from what the ranking decided over all the title's releases,
 * `titleOriginal`: common/titleOriginalAudio). The same want and the same
 * evidence as the ranking.
 */
const playerAudioLanguages = ({ seriesAudioLanguage, audioLanguage, metaId, stream, titleOriginal = null }) => {
    const series = wantedAudio({ seriesAudioLanguage, audioLanguage: null }).lang;
    const setting = wantedAudio({ seriesAudioLanguage: null, audioLanguage });
    const settingLang = setting.original ?
        streamAudio(stream ?? {}, undefined, audioContext({ want: setting, metaId })).originalLang ?? audioCode(titleOriginal)
        :
        setting.lang;
    return [...new Set([series, settingLang].filter((lang) => lang !== null))];
};

module.exports = {
    ORIGINAL,
    UNDETERMINED,
    MATCH,
    audioCode,
    wantedAudio,
    isAnimeId,
    audioContext,
    titleOriginalOf,
    TITLE_ORIGINAL_RULES,
    confirmedAudio,
    streamAudio,
    audioLevel,
    matchesAudio,
    shownAudio,
    readTorrentAudio,
    playerAudioLanguages,
};
