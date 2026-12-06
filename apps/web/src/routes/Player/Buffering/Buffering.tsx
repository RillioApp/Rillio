import React, { forwardRef, useCallback, useLayoutEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Image } from 'rillio/components';
import { cn } from 'rillio/components/ui/cn';
import type { Incoming } from 'rillio/common/useFasterDownloads';

const { incomingStatusText, offersIncoming } = require('rillio/common/incoming');

// The incoming-connections choice as useFasterDownloads gives it (the same
// hook and write path as Settings).
type IncomingChoice = {
    available: boolean,
    enabled: boolean | null,
    incoming: Incoming | null,
    choose: (next: boolean) => Promise<boolean>,
};

// The pre-playback logo: a centered symbol that fills left-to-right by clip-path with
// download progress (foreground copy) over a dim static copy, both gently breathing.
// Ported from the former Buffering.less; the breathe keyframe lives in tailwind.css.
const LOGO = 'absolute block h-auto max-h-60 w-auto max-w-60 ' +
    'animate-[buffering-pulse_2s_infinite] [transition:clip-path_0.1s_ease-in-out]';

type Props = {
    className: string,
    logo: string,
    // Text fallback for streams with no meta (e.g. played from the Cached
    // page): when there is no usable logo, the stream/file name is rendered
    // as a title instead of the bare symbol logo.
    title?: string | null,
    progress: number,
    infoHash?: string | null,
    loaded?: boolean,
    hasStatistics?: boolean,
    peers?: number,
    speed?: number,
    completed?: number,
    // Sustained-slow escalation (from useSlowDownload). When escalated, the panel
    // offers actions instead of a bare "downloading slowly" note.
    escalated?: boolean,
    connectionSlow?: boolean | null,
    onTryDifferentSource?: () => void,
    // Offered beside "Try a different source" when incoming connections are
    // off by the user's (or the default's) choice, not by a proxy.
    incomingChoice?: IncomingChoice,
};

// Pre-playback status panel for torrent streams. When a torrent has been added
// but playback has not started yet, the bare pulsing logo does not explain why,
// so we surface the honest reason (buffering) plus the numbers that decide it:
// how much has downloaded, the current speed, and how many peers we are pulling
// from. All stats are optional-chained with defaults, so missing stats fall
// back to a plain "Buffering" without numbers rather than crashing.
const Buffering = forwardRef<HTMLDivElement, Props>(({ className, logo, title, progress, infoHash, loaded, hasStatistics, peers, speed, completed, escalated, connectionSlow, onTryDifferentSource, incomingChoice }, ref) => {
    const { t } = useTranslation();
    // 'idle': not asked here; 'pending': the choice is on its way; 'done': the
    // server took it, so its real state is shown instead of the offer.
    const [incomingPhase, setIncomingPhase] = useState<'idle' | 'pending' | 'done'>('idle');
    const offerIncoming = incomingChoice !== undefined && incomingChoice.available &&
        offersIncoming({ listenEnabled: incomingChoice.enabled, incoming: incomingChoice.incoming });
    const onLetPeersConnect = useCallback(() => {
        if (incomingChoice === undefined) return;
        setIncomingPhase('pending');
        incomingChoice.choose(true).then((saved) => setIncomingPhase(saved ? 'done' : 'idle'));
    }, [incomingChoice]);
    // Another stream: the offer is judged afresh.
    useLayoutEffect(() => {
        setIncomingPhase('idle');
    }, [infoHash]);

    const style = useMemo(() => {
        return {
            clipPath: `inset(0 ${100 - progress}% 0 0)`,
        };
    }, [progress]);

    // A logo that is missing, or one that failed to load, would render the
    // generic symbol - when a title is available (the stream/file name for
    // meta-less playback) show that text instead, it is strictly more useful.
    const [logoBroken, setLogoBroken] = useState(false);
    useLayoutEffect(() => {
        setLogoBroken(false);
    }, [logo]);
    const hasLogo = typeof logo === 'string' && logo.length > 0 && !logoBroken;
    const showTitle = !hasLogo && typeof title === 'string' && title.length > 0;

    // Only a torrent stream that has not started playing yet gets the panel;
    // direct (non-torrent) streams have no infoHash, and once loaded is true the
    // "before playback can begin" wording no longer applies.
    const showStatus = typeof infoHash === 'string' && infoHash.length > 0 && !loaded;

    const peerCount = peers ?? 0;
    const speedValue = speed ?? 0;
    const completedValue = Math.min(Math.max(completed ?? 0, 0), 100);
    // A source with peers but a near-zero rate is stalled or slow; with no peers
    // it is simply still finding sources, which is a different (honest) message.
    const slow = hasStatistics === true && peerCount > 0 && speedValue < 0.5;

    // Word the escalation from the speed test: a slow CONNECTION will not improve
    // with another source; otherwise the SOURCE is the slow part.
    const escalatedMessage = connectionSlow === true ?
        'Your internet connection looks slow, so this may not improve with another source. Improving your connection will help.'
        :
        'This source is downloading slowly. Try a different source.';

    return (
        <div ref={ref} className={cn('flex items-center justify-center', className)}>
            {
                showTitle ?
                    <div
                        className="pointer-events-none max-w-[min(44rem,calc(100vw-3rem))] px-6 text-center text-2xl font-semibold leading-snug text-fg [overflow-wrap:anywhere]"
                        title={title as string}
                    >
                        {title}
                    </div>
                    :
                    <>
                        <Image
                            className={LOGO}
                            style={style}
                            src={logo}
                            alt={' '}
                            fallbackSrc={require('/assets/images/symbol.svg')}
                            onError={() => setLogoBroken(true)}
                        />
                        <Image
                            className={cn(LOGO, 'opacity-20!')}
                            src={logo}
                            alt={' '}
                            fallbackSrc={require('/assets/images/symbol.svg')}
                        />
                    </>
            }
            {
                showStatus ?
                    <div className="pointer-events-none absolute bottom-[16%] left-1/2 flex w-[min(28rem,calc(100vw-3rem))] -translate-x-1/2 flex-col items-center gap-2 px-6 text-center">
                        <div className="text-sm font-semibold uppercase tracking-[0.08em] text-fg">
                            Initializing
                        </div>
                        {
                            hasStatistics === true ?
                                <div className="flex flex-wrap items-center justify-center gap-x-2.5 gap-y-1 text-sm text-fg-muted">
                                    <span>{completedValue}% downloaded</span>
                                    <span className="text-fg-subtle">·</span>
                                    <span>{speedValue} MB/s</span>
                                    <span className="text-fg-subtle">·</span>
                                    <span>{peerCount === 1 ? '1 peer' : `${peerCount} peers`}</span>
                                </div>
                                :
                                null
                        }
                        <div className="text-xs leading-relaxed text-fg-subtle">
                            Waiting for enough of the video to download before playback can begin.
                        </div>
                        {
                            escalated === true ?
                                <div className="pointer-events-auto mt-1 flex flex-col items-center gap-3">
                                    <div className="text-xs leading-relaxed text-warning">
                                        {escalatedMessage}
                                    </div>
                                    <button
                                        type="button"
                                        onClick={onTryDifferentSource}
                                        className="rounded-full bg-accent px-4 py-2 text-sm font-semibold text-bg transition hover:brightness-110"
                                    >
                                        Try a different source
                                    </button>
                                    {
                                        incomingPhase === 'done' && incomingChoice?.incoming ?
                                            <div className="text-xs leading-relaxed text-fg">
                                                {incomingStatusText(t, incomingChoice.incoming)}
                                            </div>
                                            :
                                            offerIncoming || incomingPhase === 'pending' ?
                                                <div className="flex flex-col items-center gap-1.5">
                                                    <button
                                                        type="button"
                                                        onClick={onLetPeersConnect}
                                                        disabled={incomingPhase === 'pending'}
                                                        className="rounded-full bg-surface-hover px-4 py-2 text-sm font-semibold text-fg transition hover:brightness-110 disabled:opacity-60"
                                                    >
                                                        {t('SETTINGS_INCOMING')}
                                                    </button>
                                                    <div className="text-xs leading-relaxed text-fg-subtle">
                                                        {t('PLAYER_INCOMING_EXPLAIN')}
                                                    </div>
                                                </div>
                                                :
                                                null
                                    }
                                </div>
                                :
                                slow ?
                                    <div className="text-xs leading-relaxed text-warning">
                                        This source is downloading slowly, playback will start once enough has buffered.
                                    </div>
                                    :
                                    null
                        }
                    </div>
                    :
                    null
            }
        </div>
    );
});

export default Buffering;
