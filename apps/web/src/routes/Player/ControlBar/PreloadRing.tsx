// Copyright (C) 2017-2026 Smart code 203358507

/**
 * The next-episode preload, shown on the next-episode button: a thin ring
 * around it fills with the episode's download (accent), and hovering or
 * focusing the button tells which episode, how far, how fast, and what
 * "ready" means. Visible whenever the control bar is; nothing when no preload
 * runs. The numbers and their meaning come from preloadStatus.js.
 */

import React, { type ReactElement } from 'react';
import { useTranslation } from 'react-i18next';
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

type Props = {
    progress: PreloadProgress | null,
    // The next-episode button.
    children: ReactElement,
};

const PreloadRing = ({ progress, children }: Props) => {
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
    const label = (
        <div className={'flex flex-col gap-0.5'} data-preload-details={''}>
            <div className={'font-semibold'}>{episode}</div>
            <div>{line}</div>
            {status.phase !== 'failed' && status.phase !== 'ready' ? <div className={'text-fg-muted'}>{t('PRELOAD_READY_MEANS')}</div> : null}
        </div>
    );
    // Still looking (no bytes moving yet): the ring breathes instead of
    // pretending to progress.
    const searching = status.phase === 'starting' || status.phase === 'waitingPeers';
    return (
        <span className={'relative inline-flex'} data-preload-ring={status.phase}>
            <Tooltip label={label} side={'top'} align={'start'} sideOffset={DETAILS_SIDE_OFFSET} collisionPadding={DETAILS_COLLISION_PADDING} delayDuration={150}>
                {children}
            </Tooltip>
            <svg
                aria-hidden={'true'}
                viewBox={`0 0 ${BOX} ${BOX}`}
                className={cn('pointer-events-none absolute inset-0 size-full -rotate-90', searching && 'animate-pulse')}
            >
                <circle cx={BOX / 2} cy={BOX / 2} r={RADIUS} fill={'none'} strokeWidth={STROKE} className={'stroke-surface-hover'} />
                <circle
                    cx={BOX / 2}
                    cy={BOX / 2}
                    r={RADIUS}
                    fill={'none'}
                    strokeWidth={STROKE}
                    strokeLinecap={'round'}
                    strokeDasharray={CIRCUMFERENCE}
                    strokeDashoffset={status.phase === 'failed' ? 0 : CIRCUMFERENCE * (1 - percent / 100)}
                    className={cn(
                        'transition-[stroke-dashoffset] duration-500 ease-(--ease-smooth)',
                        status.phase === 'failed' ? 'stroke-danger' : 'stroke-accent',
                        status.phase === 'paused' && 'opacity-50',
                    )}
                />
            </svg>
        </span>
    );
};

export default PreloadRing;
