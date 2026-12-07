// Copyright (C) 2017-2026 Smart code 203358507

// The episode list's Preload, around the pure rules in episodePreload.js
// (read that file's header first): it finds the stream Watch would play,
// downloads it through the player's next-episode preload path
// (useCacheDownload: POST /cache/download, which PINS the torrent), says so
// in toasts, and gives each row its state from the engine's cache listing.
//
// Streaming mode (common/streamingMode) changes nothing here, as for the
// player's preload: a preloaded torrent is pinned, and the streaming-mode
// sweeper never removes a pinned torrent (streaming-server engine.rs), so a
// preloaded episode stays until the viewer removes it on the Cached page.
//
// Polls only while the list is mounted: the cache listing every
// CACHE_POLL_MS (the streams page's cadence), and the engine stats of the
// files that are downloading every PRELOAD_POLL_MS (the player's preload
// cadence). Announcements (ready, failed) are for preloads this list
// started; a row's ring and icon come from the cache whoever started it.

import React from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router';
import { useCore } from 'rillio/core';
import { useProfile, useToast } from 'rillio/common';
import useCacheDownload from 'rillio/common/useCacheDownload';
import { serverFetch } from 'rillio/common/serverFetch';
import { saveCacheMeta, type CacheMeta } from 'rillio/common/cacheMetadata';
import { useScreenCapability } from 'rillio/common/useScreenCapability';
import { wantedStreamLanguage } from 'rillio/common/wantedStreamLanguage';
import { getAutoPickPreference } from 'rillio/common/autoPickPrefs';
import { useTauriApi } from 'rillio/common/Platform/shell/isShell';
import type { TorrentFile } from 'rillio/routes/Cached/TorrentFiles';
import type { PreloadProgress } from 'rillio/routes/Player/ControlBar/PreloadRing';
import { lookupColours, keysOf, type Colours } from '../StreamsList/useStreamColours';
import { canReadStreamInfo } from '../StreamsList/StreamInfo';

const {
    resolvePreloadSource, listedStream, addonStreamsUrl, watchingFor, episodeCacheOffers, rowState, menuItem, canStartPreload, detailsFile,
} = require('./episodePreload');
const { tiedEntries } = require('../StreamsList/cachedEpisodeMatch');
const { pollSequential } = require('../StreamsList/pollSequential') as {
    pollSequential: (load: (isCurrent: () => boolean) => Promise<void>, intervalMs: number) => () => void,
};
const { autoPickStream, onDeviceShare } = require('../StreamsList/streamQuality');
const { presetForPreference } = require('../StreamsList/autoPick');
const { cachedOfferLink } = require('../StreamsList/cachedOfferLink');
const { colourKey } = require('rillio/common/colourKind') as { colourKey: (stream: any) => string | null };
const { nextStats, describePreload, isSettled, shortEpisodeLabel, PRELOAD_POLL_MS, PRELOAD_NOTICE_MS } = require('rillio/routes/Player/preloadStatus');

// The cache listing's cadence: the streams page's ("On this device", useCachedStreams).
const CACHE_POLL_MS = 3000;

type CacheEntry = { infoHash: string, pinned?: boolean, state?: string, meta?: CacheMeta, issue?: unknown };
type Offer = {
    infoHash: string, fileIdx: number, name: string, downloaded: number, total: number,
    complete: boolean, pinned: boolean, meta?: CacheMeta, playHref: string | null,
};
type Run = {
    infoHash: string,
    fileIdx: number | null,
    start: 'pending' | 'ok' | 'failed',
    startError?: string,
    name: string,
    // The episode it is for, said in its toasts and on its ring.
    label: string,
    // When this start was asked: each start is announced once, a second
    // preload of the same torrent too.
    startedAt: number,
};

export type EpisodeVideo = {
    id: string, title?: string, season?: number, episode?: number, streams?: any[], lastStreamInfoHash?: string | null,
};

// What a row needs: its state for the badge and the menu item, the action,
// and the file Media details reads.
export type EpisodePreloadRow = {
    kind: 'none' | 'resolving' | 'running' | 'cached' | 'failed',
    menuLabel: string,
    menuDisabled: boolean,
    // The ring's input while a download runs (or a preload failed).
    progress: PreloadProgress | null,
    // Starts the preload; `chooseSource` opens the episode's streams page
    // (the menu's own Choose source), offered when there is nothing to preload.
    start: (chooseSource: () => void) => void,
    // Media details: the file as a stream for the stream info window, and
    // the window's Play (null: the row's Watch); null when there is no file
    // to read (or no prober here).
    details: { stream: any, play: (() => void) | null } | null,
};

type Args = {
    metaItem: any | null,
    metaTransportUrl: string | null,
    type: string | null,
    videos: EpisodeVideo[],
};

const statsKey = (infoHash: string, fileIdx: number) => `${infoHash.toLowerCase()}/${fileIdx}`;

const useEpisodePreload = ({ metaItem, metaTransportUrl, type, videos }: Args) => {
    const { t } = useTranslation();
    const profile = useProfile();
    const toast = useToast();
    const core = useCore();
    const navigate = useNavigate();
    const tauri = useTauriApi();
    const screen = useScreenCapability();
    const downloadToCache = useCacheDownload();
    const serverUrl = typeof profile.settings.streamingServerUrl === 'string' ? profile.settings.streamingServerUrl : null;
    const addons = (profile as unknown as { addons?: any[] }).addons ?? [];
    const lang = wantedStreamLanguage(profile.settings);
    const metaId: string | null = typeof metaItem?.id === 'string' ? metaItem.id : null;

    const [runs, setRuns] = React.useState<Record<string, Run>>({});
    const [resolving, setResolving] = React.useState<Record<string, true>>({});
    // A start in flight, by video: the second click of a double click lands
    // before the first one's state renders.
    const inFlight = React.useRef(new Set<string>());
    // The way to another source of each started preload, for its failed toast.
    const chooseSources = React.useRef(new Map<string, () => void>());
    const setRun = (videoId: string, run: Run) => setRuns((current) => ({ ...current, [videoId]: run }));

    // Reset with the title.
    React.useEffect(() => {
        setRuns({});
        setResolving({});
        inFlight.current.clear();
        chooseSources.current.clear();
    }, [metaId]);

    // Streams known for each episode: a Preload's (it was downloaded for
    // this episode) and the episode's own torrent stream. They tie a torrent
    // to the title and name the episode's file (episodePreload.episodeCacheOffers).
    const evidence = React.useMemo(() => {
        const known: Record<string, { infoHash: string, fileIdx?: number }[]> = {};
        for (const video of videos) {
            const own = Array.isArray(video.streams) && video.streams.length === 1 && typeof video.streams[0].infoHash === 'string' ? [video.streams[0]] : [];
            const run = runs[video.id];
            const ran = run !== undefined && run.start !== 'failed' ?
                [{ infoHash: run.infoHash, ...(typeof run.fileIdx === 'number' ? { fileIdx: run.fileIdx } : {}) }]
                :
                [];
            if (own.length + ran.length > 0) known[video.id] = [...own, ...ran];
        }
        return known;
    }, [videos, runs]);
    const evidenceKey = React.useMemo(() => Object.entries(evidence)
        .map(([id, streams]) => `${id}=${streams.map((s) => `${s.infoHash}:${String(s.fileIdx)}`).join(',')}`)
        .sort()
        .join('|'), [evidence]);
    const evidenceRef = React.useRef(evidence);
    evidenceRef.current = evidence;

    // The engine's cache listing, the Cached page's source: every torrent
    // with no issue, and the file listing of those tied to this title.
    const [cache, setCache] = React.useState<{ entries: CacheEntry[], filesByHash: Record<string, TorrentFile[]> }>({ entries: [], filesByHash: {} });
    const loggedFailure = React.useRef<string | null>(null);
    const load = React.useCallback((isCurrent: () => boolean): Promise<void> => {
        if (serverUrl === null || metaId === null) {
            setCache({ entries: [], filesByHash: {} });
            return Promise.resolve();
        }
        const fetchJson = <T>(path: string): Promise<T> => serverFetch(new URL(path, serverUrl))
            .then((resp) => {
                if (!resp.ok) throw new Error(`${path} responded ${resp.status}`);
                return resp.json() as Promise<T>;
            });
        return fetchJson<CacheEntry[]>('cache/list')
            .then(async (listed) => {
                // An entry with an issue is the Cache window's to deal with,
                // never offered as on this device (as on the streams page).
                const entries = listed.filter((entry) => entry.issue === undefined || entry.issue === null);
                if (!isCurrent()) return;
                const known = Object.values(evidenceRef.current).flat();
                const filesByHash: Record<string, TorrentFile[]> = {};
                await Promise.all(tiedEntries(entries, metaId, known).map((entry: CacheEntry) =>
                    fetchJson<TorrentFile[]>(`cache/files/${entry.infoHash}`)
                        .then((files) => { filesByHash[entry.infoHash] = files; })
                        .catch((error) => console.error('useEpisodePreload: listing the files of', entry.infoHash, 'failed', error))));
                if (!isCurrent()) return;
                loggedFailure.current = null;
                setCache({ entries, filesByHash });
            })
            .catch((reason: unknown) => {
                const message = reason instanceof Error ? reason.message : String(reason);
                if (loggedFailure.current !== message) {
                    loggedFailure.current = message;
                    console.error('useEpisodePreload: reading the cache failed, no episode shows as cached', reason);
                }
                if (isCurrent()) setCache({ entries: [], filesByHash: {} });
            });
        // evidenceKey stands in for the evidence (read through the ref).
    }, [serverUrl, metaId, evidenceKey]);
    React.useEffect(() => pollSequential(load, CACHE_POLL_MS), [load]);

    const page = React.useMemo(() => ({
        type,
        name: typeof metaItem?.name === 'string' ? metaItem.name : null,
        metaTransportUrl,
    }), [type, metaItem, metaTransportUrl]);
    const offers: Record<string, { best: Offer, all: Offer[] }> = React.useMemo(() => (metaId === null ? {} : episodeCacheOffers({
        entries: cache.entries,
        filesByHash: cache.filesByHash,
        metaId,
        videos,
        evidence,
        page,
    })), [cache, metaId, videos, evidence, page]);

    // The engine's stats of every file downloading for a row: this list's
    // preloads until they settle, and pinned files not complete yet.
    const [stats, setStats] = React.useState<Record<string, any>>({});
    const pollKeys = React.useMemo(() => {
        const keys = new Set<string>();
        for (const video of videos) {
            const run = runs[video.id];
            if (run !== undefined && run.start === 'ok' && typeof run.fileIdx === 'number') {
                const key = statsKey(run.infoHash, run.fileIdx);
                if (!isSettled(describePreload(run, stats[key] ?? null))) keys.add(key);
            }
            const offer = offers[video.id]?.best;
            if (offer !== undefined && offer.pinned && !offer.complete) keys.add(statsKey(offer.infoHash, offer.fileIdx));
        }
        return [...keys].sort().join(',');
    }, [videos, runs, offers, stats]);
    React.useEffect(() => {
        if (serverUrl === null || pollKeys === '') return undefined;
        let live = true;
        const poll = () => pollKeys.split(',').forEach((key) => {
            serverFetch(new URL(`${key}/stats.json`, serverUrl))
                .then((resp) => {
                    if (!resp.ok) throw new Error(`stats.json responded ${resp.status}`);
                    return resp.json();
                })
                .then((answer) => {
                    if (live) setStats((current) => ({ ...current, [key]: nextStats(current[key] ?? null, answer) }));
                })
                // The last numbers stay; the next tick asks again.
                .catch((error) => console.warn('useEpisodePreload: reading the stats of', key, 'failed', error));
        });
        poll();
        const interval = setInterval(poll, PRELOAD_POLL_MS);
        return () => {
            live = false;
            clearInterval(interval);
        };
    }, [serverUrl, pollKeys]);

    const labelOf = (video: EpisodeVideo): string => shortEpisodeLabel(
        typeof video.episode === 'number' ? t('PRELOAD_EPISODE_LABEL', { number: video.episode }) : (video.title || video.id),
        video.title,
    );

    const stateOf = (video: EpisodeVideo) => {
        const run = runs[video.id] ?? null;
        const offer = offers[video.id]?.best ?? null;
        return {
            run,
            offer,
            state: rowState({
                resolving: resolving[video.id] === true,
                run,
                runStats: run !== null && typeof run.fileIdx === 'number' ? stats[statsKey(run.infoHash, run.fileIdx)] ?? null : null,
                offer,
                offerStats: offer !== null ? stats[statsKey(offer.infoHash, offer.fileIdx)] ?? null : null,
            }),
        };
    };

    const cannotPreload = (label: string, message: string, chooseSource: () => void) => toast.show({
        type: 'error',
        title: t('PRELOAD_CANNOT_TOAST', { episode: label }),
        message,
        timeout: PRELOAD_NOTICE_MS * 2,
        action: { label: t('EPISODE_CHOOSE_SOURCE'), onSelect: chooseSource },
    });

    const start = (video: EpisodeVideo, chooseSource: () => void) => {
        const { state } = stateOf(video);
        if (!canStartPreload(state) || inFlight.current.has(video.id)) {
            // The menu item is disabled in these states; reaching here is a bug.
            console.error(`useEpisodePreload: Preload of ${video.id} asked while it is ${state.kind}; nothing started`);
            return;
        }
        const label = labelOf(video);
        if (serverUrl === null || metaId === null || type === null) {
            cannotPreload(label, t('PRELOAD_NO_SERVER'), chooseSource);
            return;
        }
        inFlight.current.add(video.id);
        chooseSources.current.set(video.id, chooseSource);
        setResolving((current) => ({ ...current, [video.id]: true }));
        // Read per click, as the streams page reads it per navigation.
        const preset: string = presetForPreference(getAutoPickPreference());
        const colours: Colours = {};
        const onDevice = onDeviceShare(offers[video.id]?.all ?? []);
        const fetchStreams = (addon: { transportUrl: string }) => fetch(addonStreamsUrl(addon.transportUrl, type, video.id))
            .then((resp) => {
                if (!resp.ok) throw new Error(`the addon responded ${resp.status}`);
                return resp.json();
            })
            .then((body: { streams?: any[] }) => {
                const streams = (Array.isArray(body?.streams) ? body.streams : []).map((stream) => listedStream(stream, addon.transportUrl));
                const keys = keysOf(streams);
                if (keys.length === 0) return streams;
                // What the colour store remembers ranks HDR as the streams page does.
                return lookupColours(serverUrl, keys)
                    .then((found) => {
                        Object.assign(colours, found);
                        return streams;
                    })
                    .catch((error) => {
                        console.error('useEpisodePreload: the remembered colours could not be read; streams are judged by name', error);
                        return streams;
                    });
            });
        const rank = (streams: any[]) => autoPickStream({
            streams,
            lang,
            colourOf: (stream: any) => {
                const key = colourKey(stream);
                return key === null ? undefined : colours[key];
            },
            watching: watchingFor(video),
            preset,
            screen,
            onDevice,
        });
        const anchor = metaItem?.bingeAnchor ?? null;
        const bingeMatch = (anchorStream: any, candidates: object[]) => core.transport.bingeMatch(anchorStream, candidates);
        resolvePreloadSource({ video, type, addons, fetchStreams, rank, anchor, bingeMatch })
            .then((result: { stream?: any, failure?: string, via?: 'own' | 'binge' | 'ranking' }) => {
                if (result.failure !== undefined) {
                    const reason = {
                        noAddons: 'PRELOAD_NO_ADDONS',
                        noSource: 'PRELOAD_NO_SOURCE',
                        notTorrent: result.via === 'binge' ? 'PRELOAD_SAME_SOURCE_NOT_TORRENT' : 'PRELOAD_PICK_NOT_TORRENT',
                    }[result.failure];
                    if (reason === undefined) throw new Error(`useEpisodePreload: unknown failure ${result.failure}`);
                    cannotPreload(label, t(reason), chooseSource);
                    return;
                }
                const stream = result.stream;
                const infoHash = String(stream.infoHash).toLowerCase();
                const name = typeof stream.behaviorHints?.filename === 'string' ? stream.behaviorHints.filename : label;
                const startedAt = Date.now();
                setRun(video.id, { infoHash, fileIdx: null, start: 'pending', name, label, startedAt });
                const started = downloadToCache(stream, { quiet: true });
                if (started === null) {
                    // Unreachable: only a torrent stream gets here.
                    // useCacheDownload raised its own error toast.
                    setRun(video.id, { infoHash, fileIdx: null, start: 'failed', startError: t('PRELOAD_NOT_A_TORRENT'), name, label, startedAt });
                    return;
                }
                started
                    .then(({ fileIdx }) => {
                        // A file preloaded before (and removed since) starts
                        // over: its last numbers would say it is done.
                        if (typeof fileIdx === 'number') {
                            setStats((current) => {
                                const next = { ...current };
                                delete next[statsKey(infoHash, fileIdx)];
                                return next;
                            });
                        }
                        setRun(video.id, { infoHash, fileIdx, start: 'ok', name, label, startedAt });
                        // Which way the stream was chosen, said plainly: the
                        // player's rule, or the pick Watch would make.
                        const how = { binge: 'PRELOAD_VIA_SAME_SOURCE', ranking: 'PRELOAD_VIA_WATCH_PICK' }[result.via as string];
                        toast.show({
                            type: 'info',
                            icon: 'download',
                            title: t('PRELOAD_STARTED_TOAST', { episode: label }),
                            message: how !== undefined ? t(how) : undefined,
                            timeout: PRELOAD_NOTICE_MS,
                        });
                        // Which title and episode this torrent is, as the
                        // player's eager write records it on play
                        // (useCacheMetadata): the Cached page names it, and
                        // this row finds it again after a reload.
                        const meta: CacheMeta = {
                            metaId,
                            type,
                            name: typeof metaItem?.name === 'string' ? metaItem.name : '',
                            poster: metaItem?.poster ?? null,
                            background: metaItem?.background ?? null,
                            logo: metaItem?.logo ?? null,
                            year: metaItem?.releaseInfo ?? null,
                            videoId: video.id !== metaId ? video.id : null,
                            season: typeof video.season === 'number' ? video.season : null,
                            episode: typeof video.episode === 'number' ? video.episode : null,
                            metaTransportUrl,
                            // The addon that listed the stream; the episode's own
                            // stream came with the meta, from the meta addon.
                            streamTransportUrl: typeof stream.addonTransportUrl === 'string' ? stream.addonTransportUrl : metaTransportUrl,
                            fileIdx,
                        };
                        saveCacheMeta(serverUrl, infoHash, meta)
                            .catch((error) => console.error('useEpisodePreload: saving the cache metadata failed; the row finds the file by its stream this session only', error));
                    })
                    .catch((error: Error) => {
                        setRun(video.id, { infoHash, fileIdx: null, start: 'failed', startError: error.message, name, label, startedAt });
                    });
            })
            .catch((error: unknown) => {
                console.error(`useEpisodePreload: Preload of ${video.id} failed`, error);
                cannotPreload(label, error instanceof Error ? error.message : String(error), chooseSource);
            })
            .finally(() => {
                inFlight.current.delete(video.id);
                setResolving((current) => {
                    const next = { ...current };
                    delete next[video.id];
                    return next;
                });
            });
    };

    // Said once each for this list's preloads: ready, or failed with a way
    // to another source.
    const announced = React.useRef(new Map<string, string>());
    React.useEffect(() => {
        for (const video of videos) {
            const run = runs[video.id];
            if (run === undefined) continue;
            const { state } = stateOf(video);
            const said = announced.current.get(video.id);
            const runId = `${run.infoHash}:${run.startedAt}:${run.start}`;
            if (state.kind === 'cached' && run.start === 'ok' && said !== `${runId}:ready`) {
                announced.current.set(video.id, `${runId}:ready`);
                toast.show({
                    type: 'success',
                    title: t('PRELOAD_READY_TOAST', { episode: run.label }),
                    message: t('PRELOAD_READY_EXPLAIN'),
                    timeout: PRELOAD_NOTICE_MS,
                });
            } else if (state.kind === 'failed' && said !== `${runId}:failed`) {
                announced.current.set(video.id, `${runId}:failed`);
                const chooseSource = chooseSources.current.get(video.id);
                toast.show({
                    type: 'error',
                    title: t('PRELOAD_FAILED_TOAST', { episode: run.label }),
                    message: (state.status.cause === 'gone' ? t('PRELOAD_GONE') : state.status.reason) ?? undefined,
                    timeout: PRELOAD_NOTICE_MS * 2,
                    action: chooseSource !== undefined ? { label: t('PRELOAD_TRY_ANOTHER_SOURCE'), onSelect: chooseSource } : undefined,
                });
            }
        }
    }, [videos, runs, offers, stats]);

    // The player route for a cached file: the streams page's "On this
    // device" link (cachedOfferLink, jest-covered), this exact file.
    const playCached = (offer: Offer) => {
        cachedOfferLink(offer, (stream: any) => core.transport.encodeStream(stream))
            .then((link: string) => navigate(link))
            .catch((error: unknown) => console.error('useEpisodePreload: building the player link failed for', offer.infoHash, error));
    };

    return (video: EpisodeVideo): EpisodePreloadRow => {
        const { run, offer, state } = stateOf(video);
        const item = menuItem(state);
        const label = run?.label ?? labelOf(video);
        const progress: PreloadProgress | null = state.kind === 'running' || state.kind === 'failed' ?
            {
                status: state.status.cause === 'gone' ? { ...state.status, reason: t('PRELOAD_GONE') } : state.status,
                episode: label,
            }
            :
            null;
        const file = detailsFile(state, offer, run);
        const details = file !== null && canReadStreamInfo(tauri, file) ?
            {
                stream: {
                    infoHash: file.infoHash,
                    fileIdx: file.fileIdx,
                    name: file.name,
                    behaviorHints: { filename: file.name },
                },
                // The window's Play: this exact file once the cache lists it;
                // until then (a preload a moment old) the row's Watch, which
                // resolves to the stream being preloaded.
                play: offer !== null ? () => playCached(offer) : null,
            }
            :
            null;
        return {
            kind: state.kind,
            menuLabel: String(t(item.key, item.params)),
            menuDisabled: item.disabled,
            progress,
            start: (chooseSource) => start(video, chooseSource),
            details,
        };
    };
};

export default useEpisodePreload;
