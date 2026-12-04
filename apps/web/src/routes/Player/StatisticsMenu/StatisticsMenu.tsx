// Copyright (C) 2017-2026 Smart code 203358507

/**
 * Player statistics panel. A media-diagnostics readout of mpv's report: its rows
 * are common/mediaStats (the stream info window draws the same ones), polled every
 * 1s through getMpvStats. Restyled onto Tailwind tokens with the divide-y
 * label|value row idiom. Fixed-position, state-driven <div> layer whose close rides
 * native mousedown bubbling to the Player's onContainerMouseDown; see the researched
 * KEEP note at the menu-layer mount in Player.tsx for why no 2026 primitive fits.
 */

import React, { forwardRef, memo, ReactNode, useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { usePlatform } from 'rillio/common';
import { cn } from 'rillio/components/ui';
import ShaderBlurRect from '../ShaderBlurRect';
import SnapshotBackdrop from '../SnapshotBackdrop';

type StatRow = { key: string, label: string, value: ReactNode, tier: string };
const { videoRows, audioRows, audioPlaying, transferRows } = require('rillio/common/mediaStats') as {
    videoRows: (stats: any, colour: any) => StatRow[],
    audioRows: (audio: any) => StatRow[],
    audioPlaying: (stats: any) => any,
    transferRows: (net: any, stats: any) => StatRow[],
};

const DetailRow = ({ label, value }: { label: string; value: ReactNode }) => (
    <div className={'flex flex-row items-baseline gap-4'}>
        <div className={'w-40 flex-none font-medium text-fg-muted'}>{label}</div>
        <div className={'flex-auto break-words font-medium text-fg'}>{value}</div>
    </div>
);

type Props = {
    className?: string;
    peers?: number;
    speed?: number;
    completed?: number;
    infoHash?: string;
    details?: any;
};

const StatisticsMenu = memo(forwardRef<HTMLDivElement, Props>(function StatisticsMenu({ className, peers, speed, completed, infoHash, details }, ref) {
    const { t } = useTranslation();
    const platform = usePlatform();
    const [expanded, setExpanded] = useState(false);
    const [mpv, setMpv] = useState<any>({});

    const onMouseDown = useCallback((event: React.MouseEvent) => {
        (event.nativeEvent as any).statisticsMenuClosePrevented = true;
    }, []);

    const toggleExpanded = useCallback(() => setExpanded((v) => !v), []);

    useEffect(() => {
        if (!expanded) return undefined;
        let alive = true;
        const poll = () => {
            platform.shell?.getMpvStats?.().then((s: any) => {
                if (alive && s) setMpv(s);
            }).catch(() => { /* noop */ });
        };
        poll();
        const interval = setInterval(poll, 1000);
        return () => { alive = false; clearInterval(interval); };
    }, [expanded, platform.shell]);

    const canShowMore = !!platform.shell?.active;
    const vp = (mpv && typeof mpv['video-params'] === 'object') ? mpv['video-params'] : null;
    const hasMedia = !!(vp || mpv['video-codec']);
    // The player measures what it plays (the shell's one classifier).
    const colour = mpv && mpv.colour ? { ...mpv.colour, source: 'measured' } : null;
    const net = details || {};
    const hasTorrent = typeof infoHash === 'string' && infoHash.length > 0;

    return (
        <div ref={ref} className={cn('flex w-[30rem] flex-col gap-6 p-6', className)} onMouseDown={onMouseDown}>
            <SnapshotBackdrop />
            <ShaderBlurRect />
            <div className={'flex-none font-bold text-fg'}>
                {t('PLAYER_STATISTICS')}
            </div>
            {
                hasTorrent ?
                    <React.Fragment>
                        <div className={'flex flex-auto flex-row flex-wrap justify-between gap-4'}>
                            <div className={'flex flex-auto flex-row gap-2'}>
                                <div className={'flex-none font-medium text-fg-muted'}>{t('PLAYER_PEERS')}</div>
                                <div className={'flex-none font-medium text-fg'}>{peers}</div>
                            </div>
                            <div className={'flex flex-auto flex-row gap-2'}>
                                <div className={'flex-none font-medium text-fg-muted'}>{t('PLAYER_SPEED')}</div>
                                <div className={'flex-none font-medium text-fg'}>{`${speed} ${t('MB_S')}`}</div>
                            </div>
                            <div className={'flex flex-auto flex-row gap-2'}>
                                <div className={'flex-none font-medium text-fg-muted'}>{t('PLAYER_COMPLETED')}</div>
                                <div className={'flex-none font-medium text-fg'}>{Math.min(completed as number, 100)} %</div>
                            </div>
                        </div>
                        <div className={'flex flex-auto flex-col gap-2'}>
                            <div className={'flex-none font-medium text-fg-muted'}>{t('PLAYER_INFO_HASH')}</div>
                            <div className={'flex-none break-words font-medium text-fg'}>{infoHash}</div>
                        </div>
                    </React.Fragment>
                    :
                    null
            }
            {
                canShowMore ?
                    <div className={'flex-none cursor-pointer self-start font-semibold text-primary opacity-90 hover:opacity-100'} onClick={toggleExpanded}>
                        {expanded ? t('SHOW_LESS') : t('SHOW_MORE')}
                    </div>
                    :
                    null
            }
            {
                !hasTorrent && !canShowMore ?
                    <div className={'flex-none font-medium text-fg-muted'}>No statistics available for this stream.</div>
                    :
                    null
            }
            {
                expanded ?
                    <div className={'flex max-h-[45vh] flex-none flex-col gap-5 overflow-y-auto'}>
                        <div className={'flex flex-none flex-col gap-[0.4rem]'}>
                            <div className={'flex-none border-b border-line pb-1 font-bold text-fg opacity-90'}>Video</div>
                            {videoRows(mpv, colour).map((r) => <DetailRow key={r.key} label={r.label} value={r.value} />)}
                        </div>
                        <div className={'flex flex-none flex-col gap-[0.4rem]'}>
                            <div className={'flex-none border-b border-line pb-1 font-bold text-fg opacity-90'}>Audio</div>
                            {audioRows(audioPlaying(mpv)).map((r) => <DetailRow key={r.key} label={r.label} value={r.value} />)}
                        </div>
                        <div className={'flex flex-none flex-col gap-[0.4rem]'}>
                            <div className={'flex-none border-b border-line pb-1 font-bold text-fg opacity-90'}>Transfer</div>
                            {transferRows(net, mpv).map((r) => <DetailRow key={r.key} label={r.label} value={r.value} />)}
                        </div>
                        {!hasMedia ?
                            <div className={'flex-none font-medium text-fg-muted'}>Waiting for playback… media details appear once mpv starts decoding.</div>
                            : null}
                    </div>
                    :
                    null
            }
        </div>
    );
}));

export default StatisticsMenu;
