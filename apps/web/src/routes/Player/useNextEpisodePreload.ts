// Copyright (C) 2017-2026 Smart code 203358507

import React from 'react';
import { useNavigate } from 'react-router';
import { useTranslation } from 'react-i18next';
import useCacheDownload from 'rillio/common/useCacheDownload';
import useToast from 'rillio/common/Toast/useToast';
import useProfile from 'rillio/common/useProfile';
import { serverFetch } from 'rillio/common/serverFetch';
import { getPreloadPromptEnabled } from 'rillio/common/nextEpisodePreloadPrefs';
import recordPreload from 'rillio/routes/MetaDetails/VideosList/recordPreload';

// The offer behind the toast (jest-covered in tests/preloadOffer.spec.js).
const { offerPreload, isActive } = require('./preloadOffer');
// What a running preload is doing (jest-covered in tests/preloadStatus.spec.js).
const { describePreload, isSettled, nextStats, shortEpisodeLabel, PRELOAD_POLL_MS, PRELOAD_NOTICE_MS } = require('./preloadStatus');
// The record a preload leaves on its torrent (jest-covered in tests/episodePreload.spec.js).
const { episodeCacheMeta } = require('rillio/routes/MetaDetails/VideosList/episodePreload');

// Offers to preload the NEXT episode's torrent into the local cache while the
// current one plays, so the binge transition starts instantly. The prompt shows
// twice at most: once at episode start (through initial loading plus the first
// 30s of playback, whichever lasts longer) and once 10 minutes before the end.
// Accepting hides the prompt for the rest of the episode and shows a toast
// with a Cancel button; the download starts only once that toast has CLOSED
// (see preloadOffer.js), so a cancel never has anything on the server to undo
// (cancelling aborts for this episode only). Cancel on the prompt itself just
// hides the currently showing slot, nothing persisted: the T-minus-10min
// reminder can still appear later in the same episode, and the next episode
// prompts again; the Settings toggle is what turns it off globally.
// Torrent-only: a next episode without a derivable torrent stream simply
// never prompts.

// The start prompt stays up through initial loading plus this long into
// playback, whichever lasts longer.
const START_PROMPT_PLAYBACK_MS = 30000;
// How long the offer toast (and its Cancel) stays up before the download
// starts. Sonner holds it longer while the pointer is over it; the download
// waits for the actual close either way.
const CANCEL_TOAST_TIMEOUT_MS = 6000;
// The reminder prompt appears this close to the end of the episode.
const END_PROMPT_REMAINING_MS = 10 * 60 * 1000;
// An armed paused-start that is never consumed (user backed out mid-transition)
// must not leak into an unrelated playback hours later.
const PAUSED_START_TTL_MS = 30 * 60 * 1000;

type PreloadRun = {
    forVideoId: string | null,
    nextVideoId: string | null,
    infoHash: string,
    fileIdx: number | null,
    start: 'pending' | 'ok' | 'failed',
    startError?: string,
};

type PendingPausedStart = {
    videoId: string;
    expiresAt: number;
};

type UseNextEpisodePreloadArgs = {
    player: {
        selected: { streamRequest?: ResourceRequest | null; metaRequest?: ResourceRequest | null } | null;
        nextVideo: { streams?: Stream[]; id?: string; season?: number; episode?: number; title?: string } | null;
        metaItem?: { type: string; content?: any } | null;
    };
    video: {
        state: any;
        setPaused: (paused: boolean) => void;
    };
};

// The paused-start handoff must survive the player route replacing itself with
// the next episode's URL (React may remount the component on navigation), so it
// lives at module scope, not in component state. SPA-session-scoped by design.
let pendingPausedStart: PendingPausedStart | null = null;

const readPendingPausedStart = (): PendingPausedStart | null => {
    if (pendingPausedStart !== null && Date.now() > pendingPausedStart.expiresAt) {
        pendingPausedStart = null;
    }
    return pendingPausedStart;
};

const useNextEpisodePreload = ({ player, video }: UseNextEpisodePreloadArgs) => {
    const toast = useToast();
    const { t } = useTranslation();
    const navigate = useNavigate();
    const profile = useProfile();
    const serverUrl = typeof profile.settings.streamingServerUrl === 'string' ? profile.settings.streamingServerUrl : null;
    const downloadToCache = useCacheDownload();

    const currentVideoId = player.selected?.streamRequest?.path?.id ?? null;
    const seriesMetaId = player.selected?.metaRequest?.path?.id ?? null;
    const seriesType = player.selected?.metaRequest?.path?.type ?? null;

    // The preload that runs for this episode (null: none, or the episode
    // changed and the indicator goes with it), and the engine's numbers for it.
    const [run, setRun] = React.useState<PreloadRun | null>(null);
    const [runStats, setRunStats] = React.useState<any>(null);
    const status = React.useMemo(() => {
        const described = describePreload(run, runStats);
        return described.cause === 'gone' ? { ...described, reason: t('PRELOAD_GONE') } : described;
    }, [run, runStats, t]);

    // "Episode 53: The Title", short. The episode the preload is for, held
    // with the run so a later nextVideo change cannot relabel it.
    const [runLabel, setRunLabel] = React.useState<string>('');
    const labelOf = (video: UseNextEpisodePreloadArgs['player']['nextVideo']): string => shortEpisodeLabel(
        typeof video?.episode === 'number' ? t('PRELOAD_EPISODE_LABEL', { number: video.episode }) : t('PLAYER_NEXT_VIDEO'),
        video?.title,
    );

    // The preloadable stream: the core injects the binge-group matched stream as
    // the next video's ONLY stream (crates/core models/player.rs
    // next_video_update), so mirror core's Video::stream() rule (exactly one
    // stream) and require an infoHash, /cache/download is torrent-only.
    const nextStream = React.useMemo(() => {
        const streams = player.nextVideo?.streams;
        if (!Array.isArray(streams) || streams.length !== 1) {
            return null;
        }
        return typeof streams[0].infoHash === 'string' ? streams[0] : null;
    }, [player.nextVideo]);

    // answered = accepted for this episode; it silences both prompt slots
    // (start + T-minus-10min). Cancel never sets it.
    const [answered, setAnswered] = React.useState(false);
    const [accepted, setAccepted] = React.useState(false);
    // Cancel pressed while the end-window reminder was showing. Without this
    // the cancelled prompt would reappear on the next tick, inEndWindow stays
    // true for the remaining minutes. Episode-scoped, reset on a new episode.
    const [endWindowDismissed, setEndWindowDismissed] = React.useState(false);
    // The accepted preload: waiting behind its toast, started, cancelled or
    // dropped (see preloadOffer.js). null = nothing accepted this episode.
    const offerRef = React.useRef<any>(null);
    const [startWindowOpen, setStartWindowOpen] = React.useState(true);
    const startHideTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
    // Guards the paused-start against a stale loaded=true from the PREVIOUS
    // episode: consume only after observing not-loaded for the current one.
    const sawUnloaded = React.useRef(false);
    const prevVideoId = React.useRef<string | null>(currentVideoId);

    const clearStartHideTimer = () => {
        if (startHideTimer.current !== null) {
            clearTimeout(startHideTimer.current);
            startHideTimer.current = null;
        }
    };

    // The episode actually on screen, and whether this player is still there,
    // for the offer's staleness key (see accept). Written in LAYOUT effects,
    // which run synchronously inside the commit that changes the episode or
    // unmounts the player, so no toast timer or event can observe the old
    // value after that commit. (The passive effects below come after paint.)
    const liveVideoId = React.useRef<string | null>(currentVideoId);
    const mounted = React.useRef(false);
    React.useLayoutEffect(() => {
        liveVideoId.current = currentVideoId;
    }, [currentVideoId]);
    React.useLayoutEffect(() => {
        mounted.current = true;
        return () => {
            mounted.current = false;
        };
    }, []);

    // An offer still waiting behind its toast when the episode changes or the
    // player unmounts is DROPPED, not carried over (the key checked in accept
    // is what guarantees it never starts; this also takes its toast down): it was for the episode
    // after the one playing then, which is no longer "next" (and after an
    // auto-next it is the one now playing, which the player fetches anyway).
    // Dropped before its toast is removed, because that removal fires the
    // close that would otherwise start it. A preload that already started is
    // left alone: it is an ordinary pinned download by then.
    const dropOffer = () => {
        const offer = offerRef.current;
        offerRef.current = null;
        if (offer === null || offer.state !== 'waiting') return;
        offer.drop();
        if (offer.toastId !== null) toast.remove(offer.toastId);
    };

    // A new episode gets a fresh prompt evaluation.
    React.useEffect(() => {
        setAnswered(false);
        setAccepted(false);
        setEndWindowDismissed(false);
        setStartWindowOpen(true);
        sawUnloaded.current = false;
        dropOffer();
        clearStartHideTimer();
        setRun(null);
        setRunStats(null);
    }, [currentVideoId]);

    // The running preload's numbers: its own file's engine stats, the same
    // route and fields the player's stats read for the playing stream. Read
    // only while a preload runs and its outcome is still open. The core's
    // statistics model is not used: it holds ONE stream's numbers, and asking
    // it about the next episode would replace the playing one's.
    const pollFile = run !== null && run.start === 'ok' && run.fileIdx !== null ? run.fileIdx : null;
    const settled = isSettled(status);
    React.useEffect(() => {
        if (run === null || pollFile === null || settled || serverUrl === null) return;
        let cancelled = false;
        const url = new URL(`${run.infoHash}/${pollFile}/stats.json`, serverUrl);
        const poll = () => {
            serverFetch(url)
                .then((resp) => {
                    if (!resp.ok) throw new Error(`stats.json responded ${resp.status}`);
                    return resp.json();
                })
                .then((stats) => {
                    // A null answer after real numbers: the torrent left the
                    // engine. That settles the run (failed), which stops this poll.
                    if (!cancelled) setRunStats((previous: any) => nextStats(previous, stats));
                })
                .catch((error) => {
                    // The last numbers stay; the next tick asks again.
                    console.warn('useNextEpisodePreload: reading the preload stats failed', error);
                });
        };
        poll();
        const interval = setInterval(poll, PRELOAD_POLL_MS);
        return () => {
            cancelled = true;
            clearInterval(interval);
        };
    }, [run?.infoHash, pollFile, settled, serverUrl]);

    // Said once each: ready, or failed with a way to another source.
    const announced = React.useRef<string | null>(null);
    React.useEffect(() => {
        if (run === null) {
            announced.current = null;
            return;
        }
        if (announced.current === status.phase) return;
        if (status.phase === 'ready') {
            announced.current = 'ready';
            toast.show({
                type: 'success',
                title: t('PRELOAD_READY_TOAST', { episode: runLabel }),
                message: t('PRELOAD_READY_EXPLAIN'),
                timeout: PRELOAD_NOTICE_MS,
            });
        } else if (status.phase === 'failed') {
            announced.current = 'failed';
            const nextVideoId = run.nextVideoId;
            toast.show({
                type: 'error',
                title: t('PRELOAD_FAILED_TOAST', { episode: runLabel }),
                message: status.reason ?? undefined,
                timeout: PRELOAD_NOTICE_MS * 2,
                action: seriesType !== null && seriesMetaId !== null && nextVideoId !== null ?
                    {
                        label: t('PRELOAD_TRY_ANOTHER_SOURCE'),
                        onSelect: () => navigate(`/metadetails/${[seriesType, seriesMetaId, nextVideoId].map(encodeURIComponent).join('/')}`),
                    }
                    :
                    undefined,
            });
        }
    }, [status.phase, run === null]);

    React.useEffect(() => () => {
        clearStartHideTimer();
        dropOffer();
    }, []);

    // The start window closes 30s after playback becomes possible (loaded), so
    // it spans the whole initial loading phase plus the first 30s of playback.
    React.useEffect(() => {
        if (video.state.loaded === true && startWindowOpen && startHideTimer.current === null) {
            startHideTimer.current = setTimeout(() => {
                startHideTimer.current = null;
                setStartWindowOpen(false);
            }, START_PROMPT_PLAYBACK_MS);
        }
    }, [video.state.loaded, startWindowOpen]);

    React.useEffect(() => {
        if (video.state.loaded !== true) {
            sawUnloaded.current = true;
        }
    }, [video.state.loaded, currentVideoId]);

    // A pending paused-start armed for one episode must not fire if the user
    // ends up playing something else instead.
    React.useEffect(() => {
        if (prevVideoId.current === currentVideoId) {
            return;
        }
        prevVideoId.current = currentVideoId;
        const pending = readPendingPausedStart();
        if (pending !== null && currentVideoId !== null && currentVideoId !== pending.videoId) {
            pendingPausedStart = null;
        }
    }, [currentVideoId]);

    // The accepted-preload transition: on the first loaded signal of the next
    // episode, start it paused and explain why. If it is not buffered yet the
    // normal Initializing screen shows in the meantime, then we still pause.
    React.useEffect(() => {
        const pending = readPendingPausedStart();
        if (pending !== null &&
            currentVideoId !== null &&
            currentVideoId === pending.videoId &&
            video.state.loaded === true &&
            sawUnloaded.current) {
            pendingPausedStart = null;
            video.setPaused(true);
            toast.show({
                type: 'success',
                title: 'Next episode is ready, just paused',
                timeout: 4000,
            });
        }
    }, [video.state.loaded, currentVideoId]);

    // Enablement is read from localStorage once per episode; flipping the
    // Settings toggle applies from the next episode on.
    const eligible = React.useMemo(() => {
        return nextStream !== null &&
            seriesMetaId !== null &&
            getPreloadPromptEnabled();
    }, [nextStream, seriesMetaId, currentVideoId]);

    const remainingMs = typeof video.state.time === 'number' && typeof video.state.duration === 'number' && video.state.duration > 0 ?
        video.state.duration - video.state.time
        :
        null;
    const inEndWindow = remainingMs !== null && remainingMs > 0 && remainingMs <= END_PROMPT_REMAINING_MS;

    const promptVisible = eligible && !answered &&
        (startWindowOpen || (inEndWindow && !endWindowDismissed));

    // Accept hides the prompt immediately (answered silences both prompt
    // slots), arms the accepted state and offers a toast with a Cancel button.
    // The download starts when that toast CLOSES without Cancel (auto-close, a
    // dismiss, a swipe, another caller clearing toasts): from then on Cancel
    // can no longer be pressed (the toast adapter kills its action once the
    // toast closes). So Cancel only ever withdraws an offer nothing has acted
    // on yet: local, synchronous, no request, and "Preload cancelled" is always
    // true. A second accept while one waits or runs is ignored.
    // Sends the download of the next episode's stream: from an accepted
    // offer once its toast closes, or at once from the episode drawer's
    // Preload (startNow). Keyed to the episode playing now: its answer
    // counts only while that is still the episode on screen and the player
    // is mounted.
    const startDownload = (stream: Stream) => {
        const forVideoId = currentVideoId;
        const isCurrent = () => mounted.current && liveVideoId.current === forVideoId;
        const label = labelOf(player.nextVideo);
        const nextVideoId = typeof player.nextVideo?.id === 'string' ? player.nextVideo.id : null;
        // The title and episode it is for, as on start (the record below).
        const recordFor = {
            metaItem: player.metaItem?.type === 'Ready' ? player.metaItem.content : null,
            metaId: seriesMetaId,
            type: seriesType,
            video: { id: nextVideoId, season: player.nextVideo?.season, episode: player.nextVideo?.episode },
            metaTransportUrl: player.selected?.metaRequest?.base ?? null,
            // The core picks the next stream from the addon of the one
            // playing (next_stream_update).
            streamTransportUrl: player.selected?.streamRequest?.base ?? null,
        };
        // useCacheDownload POSTs { infoHash, fileIdx } to /cache/download and
        // pins the torrent; quiet, because the preload words its own
        // messages and shows its progress on the next-episode control.
        const infoHash = (stream as any).infoHash as string;
        setRunLabel(label);
        setRunStats(null);
        setRun({ forVideoId, nextVideoId, infoHash, fileIdx: null, start: 'pending' });
        const started = downloadToCache(stream, { quiet: true });
        if (started === null) {
            // Should be unreachable: the prompt only shows for a torrent
            // stream. useCacheDownload raised its own error toast.
            console.error('useNextEpisodePreload: accepted but the next stream is not downloadable', stream);
            setRun({ forVideoId, nextVideoId, infoHash, fileIdx: null, start: 'failed', startError: t('PRELOAD_NOT_A_TORRENT') });
            return;
        }
        started
            .then(({ fileIdx }) => {
                if (!isCurrent()) return;
                setRun({ forVideoId, nextVideoId, infoHash, fileIdx, start: 'ok' });
                toast.show({
                    type: 'info',
                    icon: 'download',
                    title: t('PRELOAD_STARTED_TOAST', { episode: label }),
                    timeout: PRELOAD_NOTICE_MS,
                });
                // Which title and episode this torrent is, as the episode
                // list's Preload records it: the series page and the Cached
                // page find the episode's file by it, whatever its file name.
                // Only when the torrent has no record of this title: a pack
                // keeps the episode played from it (recordPreload).
                if (serverUrl === null || recordFor.metaId === null || recordFor.type === null || recordFor.video.id === null) return;
                recordPreload(serverUrl, infoHash.toLowerCase(), episodeCacheMeta({ ...recordFor, fileIdx }))
                    .catch((error) => console.error('useNextEpisodePreload: saving the cache metadata failed; other pages find the episode only by its file name', error));
            })
            .catch((error: Error) => {
                if (!isCurrent()) return;
                setRun({ forVideoId, nextVideoId, infoHash, fileIdx: null, start: 'failed', startError: error.message });
            });
    };
    const startDownloadRef = React.useRef(startDownload);
    startDownloadRef.current = startDownload;

    const accept = React.useCallback(() => {
        if (isActive(offerRef.current)) {
            return;
        }
        setAnswered(true);
        setAccepted(true);
        // Keyed to the episode playing now: its close starts the download only
        // while that is still the episode on screen and the player is mounted.
        const forVideoId = currentVideoId;
        const isCurrent = () => mounted.current && liveVideoId.current === forVideoId;
        offerRef.current = offerPreload({
            stream: nextStream,
            isCurrent,
            start: (stream: Stream) => startDownloadRef.current(stream),
            showOffer: ({ onCancel, onClose }: { onCancel: () => void; onClose: () => void }) => toast.show({
                type: 'success',
                title: 'Preloading next episode',
                message: 'Starting in a few seconds.',
                timeout: CANCEL_TOAST_TIMEOUT_MS,
                action: { label: 'Cancel', onSelect: onCancel },
                onClose,
            }),
            // Nothing was sent, so there is nothing to undo: disarm and say so.
            // No re-prompt this episode (answered stays true).
            onCancelled: () => {
                setAccepted(false);
                pendingPausedStart = null;
                toast.show({ type: 'success', title: 'Preload cancelled', timeout: 3000 });
            },
        });
    }, [nextStream, currentVideoId, downloadToCache, toast, player.nextVideo, t]);

    // Cancel from the prompt: just hide whatever slot is currently showing,
    // nothing persisted. Closing the start window early never blocks the
    // T-minus-10min reminder; hiding the end-window reminder only applies
    // while it is actually showing (both can be true near the end of a short
    // episode, then a single Cancel closes both, the prompt was one).
    const dismiss = React.useCallback(() => {
        clearStartHideTimer();
        setStartWindowOpen(false);
        if (inEndWindow) {
            setEndWindowDismissed(true);
        }
    }, [inEndWindow]);

    // Called by Player.onEnded right before navigating to the next episode when
    // the preload was accepted, so THAT load starts paused. Only a preload that
    // actually started: one still waiting behind its toast is dropped by the
    // episode change, so nothing is "ready" to announce.
    const armPausedStart = React.useCallback(() => {
        if (offerRef.current === null || offerRef.current.state !== 'started') {
            return;
        }
        if (player.nextVideo !== null && typeof player.nextVideo.id === 'string') {
            pendingPausedStart = {
                videoId: player.nextVideo.id,
                expiresAt: Date.now() + PAUSED_START_TTL_MS,
            };
        }
    }, [player.nextVideo]);

    // What the next-episode control shows: the running preload's status and
    // the episode it is for.
    const progress = React.useMemo(() => ({ status, episode: runLabel }), [status, runLabel]);

    // The episode drawer's Preload of the next episode IS this preload (one
    // download, one state): it starts it at once (the menu click is the
    // viewer's explicit ask, there is no offer to cancel), as an accepted
    // offer that started, so the prompt is answered and an auto-next starts
    // paused as after an accept. Not while one waits, runs or is done; again
    // after a failure.
    const nextVideoId = typeof player.nextVideo?.id === 'string' ? player.nextVideo.id : null;
    const busy = (run !== null && status.phase !== 'failed') || (offerRef.current !== null && offerRef.current.state === 'waiting');
    const canStartNow = nextStream !== null && seriesMetaId !== null && nextVideoId !== null && !busy;
    const startNow = React.useCallback(() => {
        if (!canStartNow || nextStream === null) {
            console.error('useNextEpisodePreload: the drawer asked to preload the next episode while it cannot start');
            return;
        }
        setAnswered(true);
        setAccepted(true);
        offerRef.current = { state: 'started', toastId: null, cancel: () => false, drop: () => undefined };
        startDownloadRef.current(nextStream);
    }, [canStartNow, nextStream]);

    // For the drawer's row of the next episode: the run and the numbers the
    // ring reads (useEpisodePreload shows exactly these), and its start.
    const shared = React.useMemo(() => (nextVideoId === null ? null : {
        videoId: nextVideoId,
        run: run !== null && run.nextVideoId === nextVideoId ?
            { infoHash: run.infoHash, fileIdx: run.fileIdx, start: run.start, startError: run.startError, name: runLabel }
            :
            null,
        stats: runStats,
        canStart: canStartNow,
        start: startNow,
    }), [nextVideoId, run, runStats, runLabel, canStartNow, startNow]);

    return { promptVisible, accepted, accept, dismiss, armPausedStart, progress, shared };
};

export default useNextEpisodePreload;
