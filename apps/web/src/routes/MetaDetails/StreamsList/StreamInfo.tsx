// Copyright (C) 2017-2025 Smart code 203358507

/**
 * Stream info: a small button on every stream tile and card that opens a
 * window with what the FILE is, read by the desktop shell's prober (mpv
 * opens the head of the file): resolution, codec, colour (HDR10, HDR10+,
 * HLG, Dolby Vision and its profile), audio and subtitle tracks, the
 * torrent's files. Shell only: elsewhere there is no prober and no button.
 *
 * Nothing connects before the click. The read goes into the colour store,
 * so the stream's tile corrects itself and the window opens at once next
 * time (with "Read again" for a fresh read). The window's Play reuses the
 * torrent the read added; closing without playing ends the read and removes
 * that torrent (never one that was already in the cache).
 */

import React from 'react';
import { useTranslation } from 'react-i18next';
import { Info, Play, RefreshCw } from 'lucide-react';
import { languages } from 'rillio/common';
import { serverFetch } from 'rillio/common/serverFetch';
import { useTauriApi } from 'rillio/common/Platform/shell/isShell';
import { cn } from 'rillio/components/ui/cn';
import { Button } from 'rillio/components/ui/button';
import { Tooltip } from 'rillio/components/ui/tooltip';
import { ModalRoute } from 'rillio/components/ui/dialog';

type Row = { key: string, label: string, value: string, tier: string };
type Track = {
    language: string | null, heading: string | null, title: string | null, detail: string | null,
    default: boolean, forced: boolean, rows: Row[],
};
type Info = {
    releaseName: string,
    summary: string,
    hasVideo: boolean | null,
    essentials: Row[] | null,
    advanced: Row[] | null,
    audio: Track[] | null,
    subtitles: Track[] | null,
    files: { name: string, size: string | null, played: boolean }[] | null,
};
type State = { phase: string, answer: any };
type Swarm = { peers: number, speed: number };

const { INITIAL, infoReducer, describeInfo } = require('./streamInfoModel') as {
    INITIAL: State,
    infoReducer: (state: State, event: any) => State,
    describeInfo: (stream: any, answer: any) => Info,
};
const { colourKey, streamTrackers } = require('rillio/common/colourKind') as {
    colourKey: (stream: any) => string | null,
    streamTrackers: (stream: any) => string[],
};
const { torrentNumbers } = require('rillio/common/mediaStats') as { torrentNumbers: (statistics: any) => Swarm & { completed: number } };

// How often the window asks for the torrent's peers and speed (the player's
// stats panel polls mpv at the same rate).
const SWARM_POLL_MS = 1000;

// The torrent's peers and speed while the engine has it (during a read, and
// after one while the window keeps it for Play); null otherwise. The route
// never adds a torrent, so asking connects to nothing.
const useSwarm = (serverUrl: string | null, infoHash: string, fileIdx: string, open: boolean): Swarm | null => {
    const [swarm, setSwarm] = React.useState<Swarm | null>(null);
    React.useEffect(() => {
        setSwarm(null);
        if (!open || !serverUrl || Number(fileIdx) < 0) return undefined;
        let live = true;
        const url = new URL(`${infoHash}/${fileIdx}/stats.json`, serverUrl);
        const poll = () => serverFetch(url)
            .then((resp) => (resp.ok ? resp.json() : Promise.reject(new Error(`stats responded ${resp.status}`))))
            .then((body) => { if (live) setSwarm(body ? torrentNumbers(body) : null); })
            .catch((error) => console.error(`stream info ${infoHash}: the torrent's stats could not be read`, error));
        poll();
        const id = setInterval(poll, SWARM_POLL_MS);
        return () => { live = false; clearInterval(id); };
    }, [serverUrl, infoHash, fileIdx, open]);
    return swarm;
};

const LABEL = 'Stream info';

// What each phase says, plainly. No mpv words reach the viewer (the shell
// logs them).
const PHASE_TEXT: Record<string, string> = {
    connecting: 'Finding people sharing this file...',
    reading: 'Reading the file...',
    noPeers: 'Nobody is sharing this file right now.',
    timeout: 'This file is too slow to reach right now. Try again later.',
    // The shell's PROBE_BYTES_MAX (probe.rs). Fast enough, just no picture
    // in what it read: reading again would spend the same and stop the same.
    capped: 'Read the limit of 256 MB without finding the details.',
    notVideo: 'This file is not a video.',
    cancelled: 'Stopped.',
    failed: 'Couldn\'t read this file.',
};

// A group: its label, a small gap, its content. The space ABOVE a group is
// the body's one sibling rule (every block after the first), so it is the
// same for every section and for the Show more row.
const Section = ({ title, children }: { title: string, children: React.ReactNode }) => (
    <section className="flex flex-col gap-1.5">
        <h3 className="text-xs font-semibold uppercase tracking-wide text-fg-subtle">{title}</h3>
        {children}
    </section>
);

// Every label/value row in the window, the video list and each track's rows
// alike. The label column has ONE fixed width (not max-content), so the
// values of separate lists share one left edge; an indented list (a track's
// rows) indents inside the label cell, never the value column. A long value
// (mpv's codec description, the info hash) wraps inside its column, and
// every value can be selected and copied.
const Rows = ({ rows, indent = false }: { rows: { label: string, value: string }[], indent?: boolean }) => (
    <dl className="grid grid-cols-[9rem_minmax(0,1fr)] gap-x-4 gap-y-1 text-sm">
        {rows.map((r) => (
            <React.Fragment key={r.label}>
                <dt className={cn('text-fg-muted', indent && 'pl-3')}>{r.label}</dt>
                <dd className="select-text text-fg [overflow-wrap:anywhere]">{r.value}</dd>
            </React.Fragment>
        ))}
    </dl>
);

// `more`: each track's own detail rows (the player panel's audio rows) too.
const Tracks = ({ tracks, empty, more }: { tracks: Track[], empty: string, more: boolean }) => (
    tracks.length === 0 ?
        <div className="text-sm text-fg-muted">{empty}</div>
        :
        <ul className="divide-y divide-line text-sm">
            {tracks.map((t, i) => (
                <li key={i} className="py-1.5 [&>*+*]:mt-1">
                    <div className="flex flex-wrap items-baseline gap-x-2">
                        <span className="text-fg [overflow-wrap:anywhere]">{t.language ? languages.label(languages.toCode(t.language)) || t.language : t.heading}</span>
                        {t.detail ? <span className="text-fg-muted">{t.detail}</span> : null}
                        {t.title ? <span className="text-fg-subtle [overflow-wrap:anywhere]">{t.title}</span> : null}
                        {t.default ? <span className="rounded-full bg-white/5 px-2 text-xs text-fg-muted">Default</span> : null}
                        {t.forced ? <span className="rounded-full bg-white/5 px-2 text-xs text-fg-muted">Forced</span> : null}
                    </div>
                    {more && t.rows.length ? <Rows rows={t.rows} indent /> : null}
                </li>
            ))}
        </ul>
);

type OnRead = (key: string, record: any) => void;

// Only where the prober is (the desktop shell, not Android), and only for a
// torrent stream (what it can open).
export const canReadStreamInfo = (tauri: any, stream: any): boolean =>
    tauri !== undefined && !/android/i.test(navigator.userAgent) && colourKey(stream) !== null;

// The window itself, for a stream-like `{ infoHash, fileIdx, name?,
// behaviorHints?, deepLinks?, onClick? }`: the streams page opens it from a
// tile, the episode list's Media details for a cached or preloading file.
export const StreamInfoModal = (
    { stream, open, onClose, onRead, tauri, serverUrl }:
    { stream: any, open: boolean, onClose: () => void, onRead: OnRead, tauri: any, serverUrl: string | null },
) => {
    const { t } = useTranslation();
    const [state, dispatch] = React.useReducer(infoReducer, INITIAL);
    const [asked, setAsked] = React.useState(0);
    // Show more: for this open of the window only.
    const [more, setMore] = React.useState(false);
    const played = React.useRef(false);
    const key = colourKey(stream) as string;
    const [infoHash, fileIdx] = key.split('/');
    const swarm = useSwarm(serverUrl, infoHash, fileIdx, open);
    // The stream's own trackers, for the read (keyed by content: the stream
    // object is new on every core update, its trackers are not).
    const trackersId = streamTrackers(stream).join('\n');
    const trackers = React.useMemo(() => (trackersId === '' ? [] : trackersId.split('\n')), [trackersId]);

    // One read per open (and per "Read again"); the stage events say where it is.
    React.useEffect(() => {
        if (!open) return undefined;
        let live = true;
        let unlisten: (() => void) | null = null;
        tauri.event.listen('stream-info-stage', (event: { payload: { infoHash: string, fileIdx: number, stage: string } }) => {
            if (live && event.payload.infoHash === infoHash && String(event.payload.fileIdx) === fileIdx) {
                dispatch({ type: 'stage', stage: event.payload.stage });
            }
        }).then((stop: () => void) => {
            if (live) unlisten = stop; else stop();
        });
        tauri.core.invoke('stream_info', { infoHash, fileIdx: Number(fileIdx), refresh: asked > 0, trackers })
            .then((answer: any) => {
                if (live) dispatch({ type: 'answer', answer });
                // The tile behind corrects itself with what was read.
                if (answer.record) onRead(key, answer.record);
            })
            .catch((error: unknown) => {
                console.error(`stream info ${key} failed`, error);
                if (live) dispatch({ type: 'error' });
            });
        return () => {
            live = false;
            if (unlisten) unlisten();
        };
    }, [open, asked, tauri, key, infoHash, fileIdx, onRead, trackers]);

    // The window is mounted only while open, so leaving it any way (close,
    // Escape, navigating away) ends here. Not played: end the read and let
    // its torrent go, whatever the read is doing (the shell never removes
    // one that was in the cache before). Played: Play already made it the
    // viewer's (`stream_info_play`), which also ended the window's read.
    React.useEffect(() => () => {
        if (!played.current) {
            tauri.core.invoke('stream_info_close', { infoHash })
                .catch((error: unknown) => console.error(`stream info ${key}: closing failed`, error));
        }
    }, [tauri, infoHash, key]);

    const readAgain = React.useCallback(() => {
        dispatch({ type: 'refresh' });
        setAsked((n) => n + 1);
    }, []);

    // Play makes the read's torrent the viewer's (an ordinary download from
    // now on, resumed if its read paused it; the player then finds it with no
    // second add) and closes the window: the details page stays mounted under
    // the player, so an open window would sit over the video.
    const onPlay = React.useCallback((event: React.MouseEvent) => {
        played.current = true;
        tauri.core.invoke('stream_info_play', { infoHash })
            .catch((error: unknown) => console.error(`stream info ${key}: keeping the torrent for Play failed; the player adds it anew`, error));
        if (typeof stream.onClick === 'function') stream.onClick(event);
        onClose();
    }, [stream, onClose, tauri, infoHash, key]);

    const info = React.useMemo(() => describeInfo(stream, state.answer), [stream, state.answer]);
    const busy = state.phase === 'connecting' || state.phase === 'reading';
    const playHref = stream.deepLinks ? stream.deepLinks.player : null;

    return (
        // Sized by the viewport, one scroll area (the body). Why every child is
        // shrink-0 and the body is a block: the app's reset gives every element
        // overflow:hidden, which lets a flex item in a capped column shrink
        // below its content (its automatic minimum height is then 0), clipping
        // rows; nothing here may shrink but the body, which scrolls instead.
        <ModalRoute
            open={open}
            onClose={onClose}
            size="lg"
            title={LABEL}
            className="flex max-h-[calc(100dvh-2rem)] flex-col gap-4 [&>*]:shrink-0"
        >
            <div className="flex flex-col gap-1">
                <div className="break-all text-sm text-fg-muted">{info.releaseName}</div>
                {info.summary ? <div className="text-lg font-semibold text-fg">{info.summary}</div> : null}
            </div>
            {
                state.phase !== 'done' ?
                    <div role="status" className={cn('text-sm', busy ? 'text-fg-muted' : 'text-fg')}>
                        {PHASE_TEXT[state.phase] || PHASE_TEXT.failed}
                    </div>
                    :
                    null
            }
            {/* Spacing by sibling margin: the reset's `margin: 0` outranks space-y's zero-specificity selector. */}
            <div className="-mx-2 min-h-0 !shrink overflow-y-auto px-2 [&>*+*]:mt-5">
                {swarm !== null ?
                    // How well it is shared, live while the torrent is in (the player's summary).
                    <div className="flex flex-wrap gap-x-6 gap-y-1 text-sm">
                        <span><span className="text-fg-muted">{t('PLAYER_PEERS')}</span> <span className="tabular-nums text-fg">{swarm.peers}</span></span>
                        <span><span className="text-fg-muted">{t('PLAYER_SPEED')}</span> <span className="tabular-nums text-fg">{`${swarm.speed} ${t('MB_S')}`}</span></span>
                    </div>
                    : null}
                {info.essentials !== null ?
                    <Section title="Video">
                        {info.hasVideo ? null : <div className="text-sm text-fg-muted">No video in this file.</div>}
                        {/* One list, so every value lines up in one column. */}
                        <Rows
                            rows={more ?
                                [...info.essentials, ...(info.advanced || []), { label: t('PLAYER_INFO_HASH'), value: infoHash }]
                                :
                                info.essentials}
                        />
                    </Section>
                    : null}
                {info.audio !== null ?
                    <Section title={`Audio tracks (${info.audio.length})`}>
                        <Tracks tracks={info.audio} empty="No audio tracks." more={more} />
                    </Section>
                    : null}
                {info.subtitles !== null ?
                    <Section title={`Subtitle tracks (${info.subtitles.length})`}>
                        <Tracks tracks={info.subtitles} empty="No subtitles in the file." more={more} />
                    </Section>
                    : null}
                {info.essentials !== null ?
                    // The player panel's toggle, as a button (keyboard reach).
                    <button
                        type="button"
                        aria-expanded={more}
                        onClick={() => setMore((v) => !v)}
                        className="block rounded-full font-semibold text-primary opacity-90 hover:opacity-100 focus-visible:outline-2 focus-visible:outline-primary"
                    >
                        {more ? t('SHOW_LESS') : t('SHOW_MORE')}
                    </button>
                    : null}
                {info.files !== null ?
                    <Section title={`Files (${info.files.length})`}>
                        <ul className="flex flex-col divide-y divide-line text-sm">
                            {info.files.map((f, i) => (
                                <li key={i} className="flex items-baseline gap-3 py-1.5">
                                    <span className={cn('min-w-0 flex-1 break-all', f.played ? 'text-accent' : 'text-fg-muted')}>{f.name}</span>
                                    {f.played ? <span className="shrink-0 text-xs text-accent">Plays</span> : null}
                                    {f.size ? <span className="shrink-0 tabular-nums text-fg-subtle">{f.size}</span> : null}
                                </li>
                            ))}
                        </ul>
                    </Section>
                    : null}
            </div>
            <div className="flex flex-wrap items-center justify-end gap-2">
                {!busy && state.phase !== 'capped' ?
                    <Button variant="ghost" onClick={readAgain} className="h-9 gap-1.5 text-fg-muted hover:text-fg">
                        <RefreshCw className="size-4" />
                        Read again
                    </Button>
                    : null}
                <Button href={playHref} onClick={onPlay} className="h-9 active:scale-[0.98]">
                    <Play className="size-4" />
                    Play
                </Button>
            </div>
        </ModalRoute>
    );
};

// The button on a stream's tile or card. Revealed with the row's other
// actions (hover, and keyboard focus inside the row); never plays the row.
// `onRead` hears what a read found (the picker's colours); `onOpenChange`
// whether the window is open (the picker holds its tiles still meanwhile, so
// the tile hosting this window is never swapped out from under it).
export const StreamInfoButton = (
    { stream, className, onRead, onOpenChange, serverUrl = null }:
    { stream: any, className?: string, onRead?: OnRead, onOpenChange?: (open: boolean) => void, serverUrl?: string | null },
) => {
    const tauri = useTauriApi();
    const [open, setOpen] = React.useState(false);
    const onClick = React.useCallback((event: React.MouseEvent) => {
        event.preventDefault();
        event.stopPropagation();
        setOpen(true);
        onOpenChange?.(true);
    }, [onOpenChange]);
    const onClose = React.useCallback(() => {
        setOpen(false);
        onOpenChange?.(false);
    }, [onOpenChange]);
    const heard = React.useCallback((key: string, record: any) => onRead?.(key, record), [onRead]);
    if (!canReadStreamInfo(tauri, stream)) return null;
    return (
        <React.Fragment>
            <Tooltip label={LABEL}>
                <Button
                    variant="ghost"
                    aria-label={LABEL}
                    onClick={onClick}
                    className={cn('size-6 shrink-0 p-0 text-fg-subtle hover:bg-white/10 hover:text-fg', className)}
                >
                    <Info className="size-3.5" />
                </Button>
            </Tooltip>
            {open ?
                // Stops clicks inside the portal bubbling (through React) to the row's play.
                <span onClick={(event) => event.stopPropagation()}>
                    <StreamInfoModal stream={stream} open={open} onClose={onClose} onRead={heard} tauri={tauri} serverUrl={serverUrl} />
                </span>
                : null}
        </React.Fragment>
    );
};

export default StreamInfoButton;
