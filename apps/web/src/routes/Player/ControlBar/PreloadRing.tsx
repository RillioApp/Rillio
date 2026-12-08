// Copyright (C) 2017-2026 Smart code 203358507

/**
 * The next-episode preload, shown on the next-episode button: a thin ring
 * around it fills with the episode's download (accent); once the episode is
 * ready the ring completes, fades out, and a small accent checkmark badge
 * stays at the button's top-right (a ring drawn full forever read as a stray
 * border). Hovering or
 * focusing the button tells which episode, how far, how fast, and what
 * "ready" means. Visible whenever the control bar is; nothing when no preload
 * runs. The numbers and their meaning come from preloadStatus.js.
 */

import React, { type ReactElement } from 'react';
import { useTranslation } from 'react-i18next';
import { Check } from 'lucide-react';
import { Tooltip } from 'rillio/components/ui/tooltip';
import { cn } from 'rillio/components/ui/cn';

export type PreloadProgress = {
    status: { phase: string, percent?: number, speed?: number, peers?: number, reason?: string | null },
    episode: string,
};

// The ring's geometry, in the 40-unit box of the 2.5rem (size-10) button it
// circles: a 2-unit stroke on the button's own edge.
const BOX = 40;
const STROKE = 2;
const RADIUS = (BOX - STROKE) / 2;
const CIRCUMFERENCE = 2 * Math.PI * RADIUS;

// The details box: opened above the button, starting at its left edge (it is
// the leftmost control, a centred box ran into the window edge), kept 16px
// (the player's 1rem edge inset) inside the window, and lifted 2.5rem so it
// clears the seek bar row between the buttons and the box instead of covering
// its left end (the seek bar sits ~1.4rem above the button row; 2.5rem leaves
// the 0.25rem tooltip gap above it).
const DETAILS_COLLISION_PADDING = 16;
const DETAILS_SIDE_OFFSET = 40;

// What is drawn and said per phase (jest-covered in tests/preloadStatus.spec.js).
const { ringParts, detailsKeys } = require('../preloadStatus');
// The ring's fill, and on 'ready' its fade after the fill completes.
const FILL_MS = 500;
const FADE_MS = 600;

// Where the details box opens. The default is the player's (above the
// next-episode button, clear of the seek bar); the episode list's row ring
// opens it just above its small badge.
export type PreloadDetailsPlacement = {
    align: 'start' | 'center' | 'end',
    sideOffset: number,
};

const PLAYER_PLACEMENT: PreloadDetailsPlacement = { align: 'start', sideOffset: DETAILS_SIDE_OFFSET };

type Props = {
    progress: PreloadProgress | null,
    // The control it circles: the next-episode button, or the episode row's
    // preload badge.
    children: ReactElement,
    placement?: PreloadDetailsPlacement,
};

const PreloadRing = ({ progress, children, placement = PLAYER_PLACEMENT }: Props) => {
    const { t } = useTranslation();
    if (progress === null || progress.status.phase === 'hidden') {
        return children;
    }
    const { status, episode } = progress;
    const percent = status.phase === 'ready' ? 100 : (status.percent ?? 0);
    const line = (() => {
        switch (status.phase) {
            case 'starting': return t('PRELOAD_STATUS_STARTING');
            case 'waitingPeers': return t('PRELOAD_STATUS_WAITING_PEERS');
            case 'downloading': return t('PRELOAD_STATUS_DOWNLOADING', { percent, speed: status.speed, peers: status.peers });
            case 'paused': return t('PRELOAD_STATUS_PAUSED', { percent });
            case 'ready': return t('PRELOAD_STATUS_READY');
            case 'failed': return status.reason ? `${t('PRELOAD_STATUS_FAILED')}: ${status.reason}` : t('PRELOAD_STATUS_FAILED');
            default: throw new Error(`PreloadRing: unknown phase ${status.phase}`);
        }
    })();
    // Ready: "Next episode is ready to play" leads, under it the episode and
    // what ready buys (preloadStatus.detailsKeys).
    const keys = detailsKeys(status.phase);
    const label = (
        <div className={'flex flex-col gap-0.5'} data-preload-details={status.phase}>
            {keys.title ? <div className={'font-semibold'}>{t(keys.title)}</div> : null}
            <div className={keys.title ? undefined : 'font-semibold'}>{episode}</div>
            {keys.title ? null : <div>{line}</div>}
            {keys.explain ? <div className={'text-fg-muted'}>{t(keys.explain)}</div> : null}
        </div>
    );
    // Still looking (no bytes moving yet): the ring breathes instead of
    // pretending to progress.
    const searching = status.phase === 'starting' || status.phase === 'waitingPeers';
    // On 'ready' the ring fills, then fades (FILL_MS, then FADE_MS), and the
    // checkmark badge fades in after it (preloadStatus.ringParts).
    const parts = ringParts(status.phase);
    const fading = parts.ring === 'complete-then-fade';
    return (
        <span className={'relative inline-flex'} data-preload-ring={status.phase}>
            <Tooltip label={label} side={'top'} align={placement.align} sideOffset={placement.sideOffset} collisionPadding={DETAILS_COLLISION_PADDING} delayDuration={150}>
                {children}
            </Tooltip>
            <svg
                aria-hidden={'true'}
                viewBox={`0 0 ${BOX} ${BOX}`}
                className={cn('pointer-events-none absolute inset-0 size-full -rotate-90', searching && 'animate-pulse')}
            >
                {parts.track ? <circle cx={BOX / 2} cy={BOX / 2} r={RADIUS} fill={'none'} strokeWidth={STROKE} className={'stroke-surface-hover'} /> : null}
                <circle
                    cx={BOX / 2}
                    cy={BOX / 2}
                    r={RADIUS}
                    fill={'none'}
                    strokeWidth={STROKE}
                    strokeLinecap={'round'}
                    strokeDasharray={CIRCUMFERENCE}
                    strokeDashoffset={status.phase === 'failed' ? 0 : CIRCUMFERENCE * (1 - percent / 100)}
                    data-preload-ring-arc={parts.ring}
                    style={{
                        transition: fading ?
                            `stroke-dashoffset ${FILL_MS}ms var(--ease-smooth), opacity ${FADE_MS}ms var(--ease-smooth) ${FILL_MS}ms`
                            :
                            `stroke-dashoffset ${FILL_MS}ms var(--ease-smooth)`,
                    }}
                    className={cn(
                        status.phase === 'failed' ? 'stroke-danger' : 'stroke-accent',
                        status.phase === 'paused' && 'opacity-50',
                        fading && 'opacity-0',
                    )}
                />
            </svg>
            <span
                aria-hidden={'true'}
                data-preload-ready-badge={parts.badge ? 'shown' : 'hidden'}
                style={{ transition: parts.badge ? `opacity ${FADE_MS}ms var(--ease-smooth) ${FILL_MS + FADE_MS / 2}ms` : 'none' }}
                className={cn(
                    // Inside the button's own box: hanging 2px past it, the
                    // badge's top was cut off in the released build.
                    'pointer-events-none absolute right-0 top-0 flex size-3.5 items-center justify-center rounded-full bg-primary text-primary-foreground',
                    parts.badge ? 'opacity-100' : 'opacity-0',
                )}
            >
                <Check className={'size-2.5'} strokeWidth={3.5} />
            </span>
        </span>
    );
};

export default PreloadRing;
