// Copyright (C) 2017-2025 Smart code 203358507

/**
 * CuratedStreams (Phase 3 clean-room rewrite).
 *
 * The curated streams view: the single best pick per quality tier in a horizontal
 * tile carousel, a preset switch (Auto / Quality / Speed), a Watch button that
 * plays the recommendation, a language picker, and an expandable "all streams"
 * grid. View-layer rebuilt on the foundation kit (ToggleGroup preset, Popover +
 * Command language combobox, kit Button, Tooltip on the download affordance) and
 * Tailwind tokens; every parser / recommender in streamQuality.js is reused
 * verbatim, as are useScreenCapability / useCacheDownload. The language
 * picker is the AUDIO language (common/wantedStreamAudio). No card chrome:
 * transparent tiles, hover reveal.
 */

import React from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, Play, Download, RefreshCw, LayoutGrid, Check } from 'lucide-react';
import { useCore } from 'rillio/core';
import { useProfile, languages } from 'rillio/common';
import { useScreenCapability } from 'rillio/common/useScreenCapability';
import {
    ORIGINAL, UNDETERMINED, audioContext, defaultSubtitlesLanguage, shownAudio, wantedStreamAudio,
    useSeriesAudioLanguage, pickSeriesAudioLanguage, titleOriginalOf, rememberTitleOriginal, titleOriginalSample,
} from 'rillio/common/wantedStreamAudio';
import useCacheDownload from 'rillio/common/useCacheDownload';
import { cn } from 'rillio/components/ui/cn';
import { Button } from 'rillio/components/ui/button';
import { ToggleGroup, ToggleGroupItem } from 'rillio/components/ui/toggle-group';
import { Tooltip } from 'rillio/components/ui/tooltip';
import { ModalRoute } from 'rillio/components/ui/dialog';
import { Popover, PopoverContent, PopoverTrigger } from 'rillio/components/ui/popover';
import { Command, CommandGroup, CommandInput, CommandItem, CommandList } from 'rillio/components/ui/command';
import { useTauriApi } from 'rillio/common/Platform/shell/isShell';
import { curateStreams, recommendStream, autoPickStream, rankingComparator, onDeviceShare, keptOnDevice, probeCandidates, PROBES_PER_TITLE, flagFor, availableLanguages, formatSize } from './streamQuality';
import type { CachedStream } from './useCachedStreams';
import { StreamInfoButton } from './StreamInfo';
import { useRememberedColours, useProbingEnabled, useColourProbes, useTorrentAudio, type Colours, type ColourRecord } from './useStreamColours';

const { colourKey, colourLabel } = require('rillio/common/colourKind') as {
    colourKey: (stream: any) => string | null,
    colourLabel: (colour: any) => string | null,
};
const { heldColours } = require('./colourProbing') as {
    heldColours: (drawn: Colours, live: Colours, pointerOver: boolean) => Colours,
};
// When an episode pick stops waiting and plays (jest-covered in tests/autoPick.spec.js).
const autoPickRules = require('./autoPick');

// What a tile's info window reports back to the picker: what it read, and
// whether it is open (tiles hold still while it is); and the streaming
// server it asks for the torrent's peers.
type InfoHooks = { onRead: (key: string, record: ColourRecord) => void, onOpenChange: (open: boolean) => void, serverUrl: string | null };
const InfoHooksContext = React.createContext<InfoHooks | undefined>(undefined);

const RowStreamInfo = ({ stream, className }: { stream: any, className?: string }) => {
    const hooks = React.useContext(InfoHooksContext);
    return <StreamInfoButton stream={stream} className={className} onRead={hooks?.onRead} onOpenChange={hooks?.onOpenChange} serverUrl={hooks?.serverUrl ?? null} />;
};

// The row actions' reveal: on hover, and on keyboard focus inside the row.
const REVEAL = 'opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100';

// Small "download to cache" affordance shared by tiles and rows: only torrent
// streams (infoHash) can be cached, and the click must not trigger the enclosing
// play link. Canonical bare-glyph icon button (explicit square, flex-centered).
const DownloadToCache = ({ stream, className }: { stream: any; className?: string }) => {
    const downloadToCache = useCacheDownload();
    const onClick = React.useCallback((event: React.MouseEvent) => {
        event.preventDefault();
        event.stopPropagation();
        downloadToCache(stream);
    }, [downloadToCache, stream]);
    if (typeof stream.infoHash !== 'string') {
        return null;
    }
    return (
        <Tooltip label={'Download to cache (watch later, kept on the Cached page)'}>
            <Button
                variant="ghost"
                tabIndex={-1}
                onClick={onClick}
                className={cn('size-6 shrink-0 p-0 text-fg-subtle hover:bg-white/10 hover:text-fg', className)}
            >
                <Download className={'size-3.5'} />
            </Button>
        </Tooltip>
    );
};

const PRESETS = [
    { key: 'auto', label: 'Auto' },
    { key: 'quality', label: 'Quality' },
    { key: 'speed', label: 'Speed' },
];

const badgeFor = (quality: any) => {
    const r = quality.resolution >= 2160 ? '4K' : quality.resolution === 1080 ? '1080p' : quality.resolution ? `${quality.resolution}p` : 'SD';
    const colour = quality.hdr ? colourLabel(quality.colour) : null;
    return colour ? `${r} ${colour}` : r;
};

const providerOf = (stream: any) => {
    const m = /⚙️\s*([^\n]+)/.exec(stream.description || '');
    return m ? m[1].trim() : (stream.addonName || '');
};

const playHref = (stream: any) => (stream.deepLinks ? stream.deepLinks.player : null);

// A picker value's label and glyph: a language, or Original (the title's
// own language, dubs ranked lower).
const useLanguageLabel = () => {
    const { t } = useTranslation();
    return React.useCallback((code: string) => (code === ORIGINAL ? t('AUDIO_LANGUAGE_ORIGINAL') : languages.label(code)), [t]);
};
const glyphFor = (code: string) => (code === ORIGINAL ? '\u{1F3AC}' : flagFor(code) || '\u{1F310}');

// What the stream's audio is, subtly: the languages a played file confirmed
// (with a check), else the ones its name says (guessed), with the source in
// the tooltip. Nothing when neither says anything.
const AudioBadge = ({ audio }: { audio: any }) => {
    const { t } = useTranslation();
    const shown = shownAudio(audio);
    if (shown === null) return null;
    const names = shown.langs.map((code) => languages.label(code)).join(', ');
    const tip = shown.source === 'file' ?
        t('STREAM_AUDIO_CONFIRMED_FILE', { languages: names })
        : shown.source === 'torrent' ?
            t('STREAM_AUDIO_CONFIRMED_TORRENT', { languages: names })
            :
            t('STREAM_AUDIO_GUESSED', { languages: names });
    const confirmed = shown.source !== 'name';
    return (
        <Tooltip label={tip}>
            <span className={cn('inline-flex items-center gap-0.5 rounded-full tracking-tight', confirmed && 'bg-white/5 px-1.5 text-fg-muted')}>
                {confirmed ? <Check className="size-3 text-accent" /> : null}
                {shown.langs.slice(0, 4).map((code) => flagFor(code) || code.toUpperCase()).join(' ')}
            </span>
        </Tooltip>
    );
};

// Searchable pill combobox for the wanted audio language. Radix Popover
// portals to body (no more hand-rolled position:fixed anchoring inside the
// overflow-clip streams panel).
//
// The list is filtered HERE, with cmdk's own filtering off (shouldFilter={false}),
// and the empty state is ours rather than CommandEmpty. This picker used to lean on
// cmdk's built-in filter/registration and showed "No language" over a list that was
// never empty (it always holds at least English plus the current language). Both of
// the app's other cmdk consumers, the search palette and the nav SearchBar, already
// own their filtering for their own reasons; this one now matches them, so the list
// on screen is just an array we filtered, with no registration/scoring in between.
const LanguageRow = ({ code, selected, onSelect, onDone }: { code: string; selected: boolean; onSelect: (code: string) => void; onDone: () => void }) => {
    const labelOf = useLanguageLabel();
    return (
        <CommandItem
            value={`${labelOf(code)} ${code}`}
            onSelect={() => { onSelect(code); onDone(); }}
            className={cn(selected && 'text-accent')}
        >
            <span>{glyphFor(code)}</span>
            <span className="truncate">{labelOf(code)}</span>
            {selected ? <span className="ml-auto size-2 shrink-0 rounded-full bg-accent" /> : null}
        </CommandItem>
    );
};

type LanguageOptions = {
    // Original, then the audio languages these streams' names carry: the
    // useful answer to "what can I get for THIS title", on top.
    inStreams: string[];
    // The rest of the full ISO-639 catalog, searchable below.
    rest: string[];
};

const LanguagePicker = ({ value, options, onSelect }: { value: string; options: LanguageOptions; onSelect: (code: string) => void }) => {
    const { t } = useTranslation();
    const labelOf = useLanguageLabel();
    const [open, setOpen] = React.useState(false);
    const [search, setSearch] = React.useState('');

    const shown = React.useMemo(() => {
        const needle = search.trim().toLowerCase();
        if (needle.length === 0) {
            return options;
        }
        const match = (code: string) => `${labelOf(code)} ${code}`.toLowerCase().includes(needle);
        return { inStreams: options.inStreams.filter(match), rest: options.rest.filter(match) };
    }, [options, search, labelOf]);

    // A stale query must not greet the next open with a filtered (or empty) list.
    const onOpenChange = React.useCallback((next: boolean) => {
        setOpen(next);
        if (!next) {
            setSearch('');
        }
    }, []);

    return (
        <Popover open={open} onOpenChange={onOpenChange}>
            <PopoverTrigger asChild>
                <Button
                    variant="ghost"
                    title={t('AUDIO_LANGUAGE_PICKER')}
                    className="h-7 gap-1.5 bg-white/5 px-2.5 text-xs font-medium text-fg-muted hover:bg-white/10 hover:text-fg"
                >
                    <span>{glyphFor(value)}</span>
                    {labelOf(value)}
                    <ChevronDown className={cn('size-3 transition-transform', open && 'rotate-180')} />
                </Button>
            </PopoverTrigger>
            <PopoverContent align="end" sideOffset={6} className="w-52 p-0">
                <Command shouldFilter={false}>
                    <CommandInput
                        value={search}
                        onValueChange={setSearch}
                        placeholder={t('AUDIO_LANGUAGE_SEARCH')}
                        className="h-9"
                    />
                    <CommandList className="max-h-64">
                        {
                            shown.inStreams.length === 0 && shown.rest.length === 0 ?
                                <div className="py-6 text-center text-sm text-fg-subtle">{t('AUDIO_LANGUAGE_NONE')}</div>
                                :
                                null
                        }
                        {
                            shown.inStreams.length > 0 ?
                                <CommandGroup heading={t('AUDIO_LANGUAGE_IN_STREAMS')}>
                                    {shown.inStreams.map((code) => (
                                        <LanguageRow key={code} code={code} selected={code === value} onSelect={onSelect} onDone={() => onOpenChange(false)} />
                                    ))}
                                </CommandGroup>
                                :
                                null
                        }
                        {
                            shown.rest.length > 0 ?
                                <CommandGroup heading={shown.inStreams.length > 0 ? t('AUDIO_LANGUAGE_ALL') : undefined}>
                                    {shown.rest.map((code) => (
                                        <LanguageRow key={code} code={code} selected={code === value} onSelect={onSelect} onDone={() => onOpenChange(false)} />
                                    ))}
                                </CommandGroup>
                                :
                                null
                        }
                    </CommandList>
                </Command>
            </PopoverContent>
        </Popover>
    );
};

// One carousel tile: tier label on top, provider + size + seeders under it.
// Transparent at rest; the highlighted (recommended) one gets the accent tint.
//
// `candidates` is the tier's own ranked list (entry === candidates[0]); when it
// holds more than one stream, a hover-reveal switch control cycles the tile
// through them, wrapping around. The cycle position is per-tile local state and
// resets whenever the candidate list's CONTENT changes (other streams, or the
// same ones in another order: new stream list, new language). A new array of
// the same streams in the same order (a re-render that recomputes the
// ranking, e.g. each cache poll) keeps the position.
const sameStreams = (a: any[], b: any[]) => a.length === b.length && a.every((entry, i) => entry.stream === b[i].stream);
const Tile = ({ label, entry, candidates, highlighted }: { label: string; entry: any; candidates?: any[]; highlighted: boolean }) => {
    const list: any[] = Array.isArray(candidates) && candidates.length > 0 ? candidates : [entry];
    const [index, setIndex] = React.useState(0);
    const shownList = React.useRef(list);
    React.useEffect(() => {
        if (!sameStreams(shownList.current, list)) setIndex(0);
        shownList.current = list;
    }, [list]);
    const shown = list[index % list.length];
    const { stream, quality } = shown;
    const size = formatSize(quality.size);
    const onSwitch = React.useCallback((event: React.MouseEvent) => {
        event.preventDefault();
        event.stopPropagation();
        setIndex((current) => (current + 1) % list.length);
    }, [list.length]);
    return (
        <Button
            variant="ghost"
            href={playHref(stream)}
            onClick={stream.onClick}
            title={stream.description}
            className={cn(
                'group flex h-auto w-44 shrink-0 flex-col items-stretch justify-start gap-1 whitespace-normal rounded-xl px-3.5 py-3 text-left font-normal',
                highlighted ? 'bg-accent/10 hover:bg-accent/15' : 'hover:bg-white/5',
            )}
        >
            <div className="flex items-center gap-1.5">
                <span className={cn('text-sm font-semibold', highlighted ? 'text-accent' : 'text-fg')}>{label}</span>
                <Play className={cn('size-3.5 transition', highlighted ? 'text-accent' : 'text-fg-subtle opacity-0 group-hover:opacity-100')} />
                <span className="ml-auto flex shrink-0 items-center">
                    {
                        list.length > 1 ?
                            <Tooltip label={`Switch to the next source in this tier (showing ${(index % list.length) + 1} of ${list.length})`}>
                                <Button
                                    variant="ghost"
                                    tabIndex={-1}
                                    onClick={onSwitch}
                                    className="size-6 shrink-0 p-0 text-fg-subtle opacity-0 transition hover:bg-white/10 hover:text-fg group-hover:opacity-100"
                                >
                                    <RefreshCw className="size-3.5" />
                                </Button>
                            </Tooltip>
                            :
                            null
                    }
                    <RowStreamInfo stream={stream} className={REVEAL} />
                    <DownloadToCache stream={stream} className={REVEAL} />
                </span>
            </div>
            <div className="truncate text-xs text-fg-muted">{providerOf(stream) || 'Stream'}</div>
            <div className="flex items-center gap-2 text-[11px] tabular-nums text-fg-subtle">
                {size ? <span>{size}</span> : null}
                {quality.seeders !== null && quality.seeders !== undefined ? <span>{quality.seeders} seed</span> : null}
                <AudioBadge audio={quality.audio} />
            </div>
        </Button>
    );
};

// A card in the all-streams modal gallery: the Tile's visual family (quality +
// HDR badge on top, provider, then size / seeders / language flags), carrying
// everything the old compact Row showed, with the same play + download-to-cache
// contract.
const StreamCard = ({ entry }: { entry: any }) => {
    const { stream, quality } = entry;
    const size = formatSize(quality.size);
    return (
        <Button
            variant="ghost"
            href={playHref(stream)}
            onClick={stream.onClick}
            title={stream.description}
            className="group flex h-auto flex-col items-stretch justify-start gap-1 whitespace-normal rounded-xl px-3.5 py-3 text-left font-normal hover:bg-white/5"
        >
            <div className="flex items-center gap-1.5">
                <span className="text-sm font-semibold text-fg">{badgeFor(quality)}</span>
                <Play className="size-3.5 shrink-0 text-fg-subtle opacity-0 transition group-hover:opacity-100" />
                <span className="ml-auto flex shrink-0 items-center">
                    <RowStreamInfo stream={stream} className={REVEAL} />
                    <DownloadToCache stream={stream} className={REVEAL} />
                </span>
            </div>
            <div className="truncate text-xs text-fg-muted">{providerOf(stream) || stream.addonName || 'Stream'}</div>
            <div className="flex items-center gap-2 text-[11px] tabular-nums text-fg-subtle">
                {size ? <span>{size}</span> : null}
                {quality.seeders !== null && quality.seeders !== undefined ? <span>{quality.seeders} seed</span> : null}
                <AudioBadge audio={quality.audio} />
            </div>
        </Button>
    );
};

// Sort orders for the all-streams modal. Auto keeps the curated, language-aware
// order the list arrives in (picks first, then the rest sorted by language then
// size, exactly as the inline list used to read). Speed is THE Speed ranking
// (streamQuality.rankingComparator), the same order the Speed preset uses.
const sortEntries = (entries: any[], sort: string, bySpeed: (a: any, b: any) => number): any[] => {
    if (sort === 'quality') {
        return entries.slice().sort((a, b) =>
            ((b.quality.resolution || 0) - (a.quality.resolution || 0)) ||
            ((b.quality.size || 0) - (a.quality.size || 0)));
    }
    if (sort === 'speed') {
        return entries.slice().sort(bySpeed);
    }
    return entries;
};

// The all-streams modal: every stream as a responsive card gallery, with the
// same Auto / Quality / Speed toggle treatment as the preset switch. The grid
// scrolls inside the modal (its own focusable overflow container), never the
// page.
const AllStreamsModal = ({ open, onClose, entries, bySpeed }: { open: boolean; onClose: () => void; entries: any[]; bySpeed: (a: any, b: any) => number }) => {
    const [sort, setSort] = React.useState('auto');
    const sorted = React.useMemo(() => sortEntries(entries, sort, bySpeed), [entries, sort, bySpeed]);
    return (
        <ModalRoute open={open} onClose={onClose} size="full" title={`All ${entries.length} streams`} className="gap-3">
            <ToggleGroup
                type="single"
                value={sort}
                onValueChange={(value) => { if (value) setSort(value); }}
                className="w-fit gap-0.5 rounded-full bg-white/5 p-0.5"
            >
                {PRESETS.map((p) => (
                    <ToggleGroupItem key={p.key} value={p.key} size="sm" className="h-auto px-2.5 py-1 text-xs font-medium">
                        {p.label}
                    </ToggleGroupItem>
                ))}
            </ToggleGroup>
            <div tabIndex={0} className="-mx-2 max-h-[65vh] overflow-y-auto px-2 outline-none [scrollbar-width:thin]">
                <div className="grid grid-cols-1 gap-0.5 sm:grid-cols-2 lg:grid-cols-3">
                    {sorted.map((entry, index) => (
                        <StreamCard key={index} entry={entry} />
                    ))}
                </div>
            </div>
        </ModalRoute>
    );
};

// Auto-play for an episode pick (common/episodeAutoPlay): the recommendation
// below IS what plays, once autoPick.decide says the list has settled enough.
export type AutoPick = {
    // The pick request (an episode and the navigation that asked): a new one
    // starts the wait over.
    requestKey: string,
    // Addons that have not answered yet.
    loadingAddons: number,
    onPick: (stream: any) => void,
    // Every addon answered and nothing here can be played.
    onFallback: () => void,
};

// The session logic is autoPick.step (jest-covered, including a pick of
// another episode while one waits); this only feeds it and acts on it.
const useAutoPick = (autoPick: AutoPick | null, stream: any | null) => {
    const session = React.useRef(autoPickRules.SESSION);
    const [recheck, setRecheck] = React.useState(0);
    // Only a stream with a player route can be played from here.
    const bestKey = stream !== null ? playHref(stream) : null;
    const streamRef = React.useRef(stream);
    streamRef.current = stream;
    React.useEffect(() => {
        const now = Date.now();
        const result = autoPickRules.step(session.current, {
            request: autoPick !== null ? { requestKey: autoPick.requestKey, loadingAddons: autoPick.loadingAddons } : null,
            bestKey,
            now,
        });
        session.current = result.session;
        if (result.action === 'pick') {
            autoPick?.onPick(streamRef.current);
        } else if (result.action === 'fallback') {
            autoPick?.onFallback();
        } else if (result.action === 'wait' && result.recheckAt !== null) {
            const timer = setTimeout(() => setRecheck((n) => n + 1), Math.max(0, result.recheckAt - now));
            return () => clearTimeout(timer);
        }
        return undefined;
    }, [autoPick, bestKey, recheck]);
};

const CuratedStreams = ({ streams, addonsLoading, addonsFailed, allAddons, metaId = null, videoId = null, titleName = null, episodeName = null, seriesAudioLanguage = null, leading, watching = null, autoPick = null, autoPickPreset, cached = [] }: {
    streams: any[];
    // How many addons are still loading, and whether `streams` is every
    // addon's (no addon filter): whether these are the title's full set.
    addonsLoading: number;
    // How many addons failed (an answer without streams is no failure).
    addonsFailed: number;
    allAddons: boolean;
    // The title: its id (an anime catalog's says the audio is Japanese), its
    // name and the episode's (their words in a release name are not language
    // tags) and the audio language chosen in it (core series_choices; "und"
    // or null: none).
    metaId?: string | null;
    // The video these streams are for (an episode's; a movie's may be null).
    videoId?: string | null;
    titleName?: string | null;
    episodeName?: string | null;
    seriesAudioLanguage?: string | null;
    leading?: React.ReactNode;
    // The torrent this title was last played from (the core's lastStream)
    // and the episode on this page: the ranking's continuity term.
    watching?: { infoHash: string, season: number | null, episode: number | null } | null;
    autoPick?: AutoPick | null;
    // The preset of the viewer's auto-pick preference
    // (autoPick.presetForPreference), read per pick request: what auto-pick
    // ranks with, and the preset the page shows (it switches to it whenever
    // the preference changes), so the highlighted stream is the one played.
    autoPickPreset: string;
    // Files of this title already on this device (useCachedStreams): the
    // Speed ranking's on-device keys.
    cached?: CachedStream[];
}) => {
    const core = useCore();
    const profile = useProfile();
    const screen = useScreenCapability();
    const [preset, setPreset] = React.useState(autoPickPreset);
    React.useEffect(() => { setPreset(autoPickPreset); }, [autoPickPreset]);
    // The cache list is polled every few seconds and arrives as a new array
    // each time: the ranking input changes only when what is on the device
    // does, so nothing downstream recomputes for an identical poll.
    const cachedRef = React.useRef(cached);
    cachedRef.current = cached;
    const cachedKey = React.useMemo(() => cached
        .map((file) => `${file.infoHash}:${String(file.fileIdx)}:${file.downloaded}:${file.total}:${String(file.pinned)}:${String(file.playsWithoutIndex)}`)
        .join('|'), [cached]);
    // cachedKey stands in for cached (read through the ref).
    const onDevice = React.useMemo(() => onDeviceShare(cachedRef.current), [cachedKey]);
    // A copy kept here (complete, pinned: a Preload) is what auto-pick plays.
    const kept = React.useMemo(() => keptOnDevice(cachedRef.current), [cachedKey]);
    const bySpeed = React.useMemo(() => rankingComparator('speed', { screen, picks: [], onDevice }), [screen, onDevice]);
    const [allOpen, setAllOpen] = React.useState(false);

    // The wanted AUDIO (common/wantedStreamAudio): the title's remembered
    // language, else the Audio language setting (a language, or Original).
    // A pick here is the series' choice from now on (core
    // SetSeriesAudioLanguage); the meta details model is not re-read when
    // the core's streams change, so the pick also stands on the page (the
    // one store the episode list's Preload reads too), for this title,
    // until the model is read again (useSettledSeriesAudioPick).
    const seriesLanguage = useSeriesAudioLanguage(metaId, seriesAudioLanguage);
    const want = React.useMemo(
        () => wantedStreamAudio(profile.settings, seriesLanguage),
        [profile.settings.audioLanguage, seriesLanguage],
    );
    const pickerValue = want.original ? ORIGINAL : (want.lang ?? 'eng');

    const setAudioLanguage = React.useCallback((code: string) => {
        core.transport.dispatch({
            action: 'Ctx',
            args: {
                action: 'UpdateSettings',
                args: { ...profile.settings, audioLanguage: code }
            }
        });
        // A title that remembers a language: the pick replaces it (Original
        // is no language of the title's own: "und" hands it to the setting).
        if (metaId !== null && seriesLanguage !== null) {
            const audioLanguage = code === ORIGINAL ? UNDETERMINED : code;
            core.transport.dispatch({
                action: 'Ctx',
                args: { action: 'SetSeriesAudioLanguage', args: { metaId, audioLanguage } }
            });
            pickSeriesAudioLanguage(metaId, seriesAudioLanguage, audioLanguage);
        }
    }, [core, profile.settings, metaId, seriesLanguage, seriesAudioLanguage]);

    // First run: persist the interface-language default so the player downloads
    // matching subtitles out of the box (the core treats null as "no default").
    // Fires at most once per mount (ref guard), but goes through real deps so the
    // dispatched settings spread is the CURRENT profile, never a stale snapshot.
    const defaultedSubtitles = React.useRef(false);
    React.useEffect(() => {
        if (defaultedSubtitles.current) return;
        defaultedSubtitles.current = true;
        if (profile.settings.subtitlesLanguage === null) {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: { ...profile.settings, subtitlesLanguage: defaultSubtitlesLanguage(profile.settings) }
                }
            });
        }
    }, [core, profile.settings]);

    // Two groups: Original and the audio languages this title's streams name on
    // top (the useful answer to "what can I get HERE"), then the whole ISO-639
    // catalog.
    // The full list is what makes the search field make sense: the old options
    // (eng + interface + current + detected) collapsed to two entries on pages
    // whose streams carry no language flags, a list nobody needs to search.
    const langOptions = React.useMemo(() => {
        const byLabel = (a: string, b: string) => languages.label(a).localeCompare(languages.label(b));
        // Normalize through toCode so detected/current codes always dedupe against
        // the catalog's canonical ISO 639-2 codes ('deu' and 'ger' are one row).
        const named = [...new Set(availableLanguages(streams, titleName, episodeName).map((code: string) => languages.toCode(code)))].sort(byLabel);
        // Dedupe the catalog against the top group by code AND by VISUAL IDENTITY
        // (label + flag), so a language never appears twice across the two groups
        // whichever spelling of its code either side arrived with ('deu'/'ger' are
        // one row). Keying on the label alone was wrong: two genuinely different
        // languages can share a native label (Northern + Southern Ndebele are both
        // "isiNdebele"), and that silently dropped the second one from the catalog.
        // Same label + same flag is a real duplicate; same label + different flag
        // is two distinct, individually-selectable languages.
        const identity = (code: string) => `${languages.label(code)}\u0000${flagFor(code) || ''}`;
        const seenCodes = new Set(named);
        const seenIdentities = new Set(named.map(identity));
        const rest: string[] = [];
        for (const entry of languages.all as { code?: string }[]) {
            const code = entry.code;
            if (typeof code !== 'string' || code.length === 0 || seenCodes.has(code)) continue;
            const id = identity(code);
            if (seenIdentities.has(id)) continue;
            seenCodes.add(code);
            seenIdentities.add(id);
            rest.push(code);
        }
        rest.sort(byLabel);
        return { inStreams: [ORIGINAL, ...named], rest };
    }, [streams, titleName, episodeName]);

    // The colour store's records for these streams (measured, probed, read
    // in an info window). Answers that arrive while the pointer is over the
    // streams, or while an info window is open, wait until it leaves (see
    // colourProbing.heldColours): a tile never moves under a click.
    const serverUrl = profile.settings.streamingServerUrl;
    const tauri = useTauriApi();
    const { colours: live, remember } = useRememberedColours(streams, serverUrl);
    const [pointerOver, setPointerOver] = React.useState(false);
    const [infoOpen, setInfoOpen] = React.useState(false);
    const [drawn, setDrawn] = React.useState<Colours>(live);
    const holding = pointerOver || infoOpen;
    React.useEffect(() => { if (!holding) setDrawn(live); }, [holding, live]);
    const shown = heldColours(drawn, live, holding);
    const colourOf = React.useCallback((stream: any) => {
        const key = colourKey(stream);
        return key === null ? undefined : shown[key];
    }, [shown]);
    const infoHooks = React.useMemo<InfoHooks>(() => ({ onRead: remember, onOpenChange: setInfoOpen, serverUrl: serverUrl || null }), [remember, serverUrl]);

    // What the colour store read of these torrents' files (one played
    // episode speaks for its season pack), and the title's audio context.
    const torrentAudio = useTorrentAudio(streams, serverUrl);
    const audio = React.useMemo(
        () => audioContext({ want, metaId, titleName, episodeName, streams, torrentAudio }),
        [want, metaId, titleName, episodeName, streams, torrentAudio],
    );
    // The original language decided over all these releases, for the
    // player, which sees only the stream it plays (common/titleOriginalAudio).
    // Only the full set decides it: every addon in, no addon filter.
    const titleOriginal = titleOriginalOf(audio);
    // Decided for this video, the one played next (a movie's is the title).
    const sample = titleOriginalSample({ streams, addonsLoading, allAddons });
    const decidedFor = videoId ?? metaId;
    React.useEffect(() => {
        if (metaId !== null && decidedFor !== null && sample !== null) rememberTitleOriginal(metaId, titleOriginal, sample, decidedFor, addonsFailed === 0);
    }, [metaId, decidedFor, titleOriginal, sample, addonsFailed]);

    const curated = React.useMemo(() => curateStreams(streams, audio, colourOf, watching), [streams, audio, colourOf, watching]);
    const rec = React.useMemo(() => recommendStream(curated, preset, screen, audio, onDevice), [curated, preset, screen, audio, onDevice]);
    const { picks, rest } = curated;
    // Auto-pick plays only what Rillio's own player plays (streamQuality
    // autoPickStream); with nothing like that it opens the list.
    // It ranks with the PREFERENCE's preset (not the page toggle, which the
    // viewer may have moved), so what plays is what Settings says; a copy
    // kept on this device comes before any ranking.
    const autoRec = React.useMemo(
        () => autoPickStream({ streams, audio, colourOf, watching, preset: autoPickPreset, screen, onDevice, kept }),
        [streams, audio, colourOf, watching, autoPickPreset, screen, onDevice, kept],
    );
    useAutoPick(autoPick, autoRec !== null && playHref(autoRec.entry.stream) !== null ? autoRec.entry.stream : null);

    // The automatic probes (the viewer's "Check HDR before playing"): the
    // unknown streams whose answer can change a pick, one at a time.
    const probing = useProbingEnabled(serverUrl, tauri);
    const candidates = React.useMemo(() => probeCandidates(curated, rec, PROBES_PER_TITLE), [curated, rec]);
    // The title (and episode) is the route: the stream list itself grows as
    // addons answer, and must not restart the title's budget each time.
    const title = window.location.hash;
    useColourProbes({ tauri, enabled: probing, title, candidates, onAnswer: remember });

    // When Speed recommends a stream outside the tier picks, surface it as its own
    // "Fastest" tile so the recommendation is always visible in the carousel.
    const tiles = React.useMemo(() => {
        const base: any[] = picks.map((p, i) => ({ ...p, highlighted: rec ? rec.pickIndex === i : false }));
        if (rec && rec.pickIndex === -1) {
            base.unshift({ tierKey: 'fastest', label: 'Fastest', entry: rec.entry, candidates: rec.candidates, highlighted: true });
        }
        return base;
    }, [picks, rec]);

    // Every stream, in the curated order (picks first, then the language-then-size
    // sorted rest): the modal's Auto sort is exactly this list.
    const allEntries = React.useMemo(() => [...picks.map((p) => p.entry), ...rest], [picks, rest]);

    if (!picks.length && !rest.length) return null;

    return (
        <InfoHooksContext.Provider value={infoHooks}>
            <div
                className="flex flex-col gap-2.5 p-1"
                onPointerEnter={() => setPointerOver(true)}
                onPointerLeave={() => setPointerOver(false)}
            >
                {/* Controls, one centered row: preset switch | Watch | language. */}
                <div className="flex items-center justify-center gap-2.5">
                    <ToggleGroup
                        type="single"
                        value={preset}
                        onValueChange={(value) => { if (value) setPreset(value); }}
                        className="gap-0.5 rounded-full bg-white/5 p-0.5"
                    >
                        {PRESETS.map((p) => (
                            <ToggleGroupItem key={p.key} value={p.key} size="sm" className="h-auto px-2.5 py-1 text-xs font-medium">
                                {p.label}
                            </ToggleGroupItem>
                        ))}
                    </ToggleGroup>
                    {rec ? (
                        <Button
                            href={playHref(rec.entry.stream)}
                            onClick={rec.entry.stream.onClick}
                            className="h-9 active:scale-[0.98]"
                        >
                            <Play className="size-4" />
                            Watch · {rec.label}
                        </Button>
                    ) : null}
                    <LanguagePicker value={pickerValue} options={langOptions} onSelect={setAudioLanguage} />
                </div>

                {/* The picks: a horizontal carousel of invisible tiles, centered.
                `leading` holds copies already on this device (CachedStreams):
                they belong in this row because they are sources you can play,
                just ones that need no downloading - separated by a wider gap
                rather than by living in their own band. */}
                <div className="mx-auto flex w-fit max-w-full gap-1 overflow-x-auto pb-1 [scrollbar-width:thin]">
                    {leading}
                    {tiles.map((p) => (
                        <Tile key={p.tierKey} label={p.label} entry={p.entry} candidates={p.candidates} highlighted={p.highlighted} />
                    ))}
                </div>

                {allEntries.length > 1 ? (
                    <React.Fragment>
                        <Button
                            variant="ghost"
                            onClick={() => setAllOpen(true)}
                            className="h-auto self-center gap-1.5 bg-white/5 px-3 py-1 text-xs font-medium text-fg-muted hover:bg-white/10 hover:text-fg"
                        >
                            <LayoutGrid className="size-3" />
                            All {allEntries.length} streams
                        </Button>
                        <AllStreamsModal open={allOpen} onClose={() => setAllOpen(false)} entries={allEntries} bySpeed={bySpeed} />
                    </React.Fragment>
                ) : null}
            </div>
        </InfoHooksContext.Provider>
    );
};

export default CuratedStreams;
