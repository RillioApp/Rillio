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
import { Info, Play, RefreshCw } from 'lucide-react';
import { languages } from 'rillio/common';
import { useTauriApi } from 'rillio/common/Platform/shell/isShell';
import { cn } from 'rillio/components/ui/cn';
import { Button } from 'rillio/components/ui/button';
import { Tooltip } from 'rillio/components/ui/tooltip';
import { ModalRoute } from 'rillio/components/ui/dialog';

type Row = { label: string, value: string };
type Track = { lang: string | null, title: string | null, detail: string, default: boolean, forced: boolean };
type Info = {
    releaseName: string,
    summary: string,
    video: Row[] | null,
    general: Row[] | null,
    audio: Track[] | null,
    subtitles: Track[] | null,
    files: { name: string, size: string | null, played: boolean }[] | null,
};
type State = { phase: string, answer: any };

const { INITIAL, infoReducer, describeInfo } = require('./streamInfoModel') as {
    INITIAL: State,
    infoReducer: (state: State, event: any) => State,
    describeInfo: (stream: any, answer: any) => Info,
};
const { colourKey } = require('rillio/common/colourKind') as { colourKey: (stream: any) => string | null };

const LABEL = 'Stream info';

// What each phase says, plainly. No mpv words reach the viewer (the shell
// logs them).
const PHASE_TEXT: Record<string, string> = {
    connecting: 'Finding people sharing this file...',
    reading: 'Reading the file...',
    noPeers: 'Nobody is sharing this file right now.',
    timeout: 'This file is too slow to reach right now. Try again later.',
    notVideo: 'This file is not a video.',
    cancelled: 'Stopped.',
    failed: 'Couldn\'t read this file.',
};

const Section = ({ title, children }: { title: string, children: React.ReactNode }) => (
    <section className="flex flex-col gap-1.5">
        <h3 className="text-xs font-semibold uppercase tracking-wide text-fg-subtle">{title}</h3>
        {children}
    </section>
);

const Rows = ({ rows }: { rows: Row[] }) => (
    <dl className="grid grid-cols-[minmax(6rem,auto)_1fr] gap-x-4 gap-y-1 text-sm">
        {rows.map((r) => (
            <React.Fragment key={r.label}>
                <dt className="text-fg-muted">{r.label}</dt>
                <dd className="text-fg">{r.value}</dd>
            </React.Fragment>
        ))}
    </dl>
);

const Tracks = ({ tracks, empty }: { tracks: Track[], empty: string }) => (
    tracks.length === 0 ?
        <div className="text-sm text-fg-muted">{empty}</div>
        :
        <ul className="flex flex-col divide-y divide-line text-sm">
            {tracks.map((t, i) => (
                <li key={i} className="flex flex-wrap items-baseline gap-x-2 py-1.5">
                    <span className="text-fg">{t.lang ? languages.label(languages.toCode(t.lang)) || t.lang : 'Unknown language'}</span>
                    {t.detail ? <span className="text-fg-muted">{t.detail}</span> : null}
                    {t.title ? <span className="truncate text-fg-subtle">{t.title}</span> : null}
                    {t.default ? <span className="rounded-full bg-white/5 px-2 text-xs text-fg-muted">Default</span> : null}
                    {t.forced ? <span className="rounded-full bg-white/5 px-2 text-xs text-fg-muted">Forced</span> : null}
                </li>
            ))}
        </ul>
);

type OnRead = (key: string, record: any) => void;

const StreamInfoModal = ({ stream, open, onClose, onRead, tauri }: { stream: any, open: boolean, onClose: () => void, onRead: OnRead, tauri: any }) => {
    const [state, dispatch] = React.useReducer(infoReducer, INITIAL);
    const [asked, setAsked] = React.useState(0);
    const played = React.useRef(false);
    const key = colourKey(stream) as string;
    const [infoHash, fileIdx] = key.split('/');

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
        tauri.core.invoke('stream_info', { infoHash, fileIdx: Number(fileIdx), refresh: asked > 0 })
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
    }, [open, asked, tauri, key, infoHash, fileIdx, onRead]);

    // The window is mounted only while open, so leaving it any way (close,
    // Escape, navigating away) ends here. Not played: end the read and let
    // its torrent go (the shell keeps a torrent the viewer played, or one
    // that was in the cache before).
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

    const onPlay = React.useCallback((event: React.MouseEvent) => {
        played.current = true;
        if (typeof stream.onClick === 'function') stream.onClick(event);
    }, [stream]);

    const info = React.useMemo(() => describeInfo(stream, state.answer), [stream, state.answer]);
    const busy = state.phase === 'connecting' || state.phase === 'reading';
    const playHref = stream.deepLinks ? stream.deepLinks.player : null;

    return (
        <ModalRoute open={open} onClose={onClose} size="lg" title={LABEL} className="gap-4">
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
            <div className="-mx-2 flex max-h-[60vh] flex-col gap-5 overflow-y-auto px-2 [scrollbar-width:thin]">
                {info.video !== null ?
                    <Section title="Video">
                        {info.video.length ? <Rows rows={info.video} /> : <div className="text-sm text-fg-muted">No video in this file.</div>}
                        {info.general && info.general.length ? <Rows rows={info.general} /> : null}
                    </Section>
                    : null}
                {info.audio !== null ?
                    <Section title={`Audio tracks (${info.audio.length})`}>
                        <Tracks tracks={info.audio} empty="No audio tracks." />
                    </Section>
                    : null}
                {info.subtitles !== null ?
                    <Section title={`Subtitle tracks (${info.subtitles.length})`}>
                        <Tracks tracks={info.subtitles} empty="No subtitles in the file." />
                    </Section>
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
                {!busy ?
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
    { stream, className, onRead, onOpenChange }:
    { stream: any, className?: string, onRead?: OnRead, onOpenChange?: (open: boolean) => void },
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
    // Only where the prober is (the desktop shell, not Android), and only for
    // a torrent stream (what it can open).
    const canRead = tauri !== undefined && !/android/i.test(navigator.userAgent) && colourKey(stream) !== null;
    if (!canRead) return null;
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
                    <StreamInfoModal stream={stream} open={open} onClose={onClose} onRead={heard} tauri={tauri} />
                </span>
                : null}
        </React.Fragment>
    );
};

export default StreamInfoButton;
