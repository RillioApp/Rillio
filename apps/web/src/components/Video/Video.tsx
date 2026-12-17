// Copyright (C) 2017-2025 Smart code 203358507

/**
 * Video - an episode/video list row. Clean-room Tailwind row body on the foundation
 * kit Button, with the right-click / long-press / Ctrl+click menu rebuilt on the kit
 * (Radix) ContextMenu. Radix handles right-click and touch long-press natively; the
 * Ctrl+click path synthesizes a contextmenu event so all three triggers survive. The
 * old Popup gesture flags (togglePopupPrevented / buttonClickPrevented) are dropped
 * because the menu now portals to the body and never bubbles back to the row.
 *
 * Reused verbatim: useProfile (hideSpoilers spoiler-blur + interfaceLanguage date),
 * usePlatform (isMobile replace-nav), navigate + toPath, the mark-watched callbacks,
 * and the selected -> scrollIntoView effect. The `.video-container` hook class stays
 * so VideosList can compose it.
 */

import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useLocation, useNavigate } from 'react-router';
import { Film, Eye, Download, HardDrive, Archive } from 'lucide-react';
import { cn } from 'rillio/components/ui/cn';
import { Button } from 'rillio/components/ui/button';
import { Tooltip } from 'rillio/components/ui/tooltip';
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription, DialogFooter } from 'rillio/components/ui/dialog';
import Image from 'rillio/components/Image';
import { useTauriApi } from 'rillio/common/Platform/shell/isShell';
import PreloadRing, { type PreloadDetailsPlacement } from 'rillio/routes/Player/ControlBar/PreloadRing';
import { StreamInfoModal } from 'rillio/routes/MetaDetails/StreamsList/StreamInfo';
import type { EpisodePreloadRow, RemoveQuestion } from 'rillio/routes/MetaDetails/VideosList/useEpisodePreload';
import {
    ContextMenu,
    ContextMenuTrigger,
    ContextMenuContent,
    ContextMenuItem,
} from 'rillio/components/ui/context-menu';
import VideoPlaceholder from './VideoPlaceholder';
const { default: toPath } = require('rillio-router/toPath');
const { autoPlayLink, carryHistoryState, BELOW_IS_DETAILS } = require('rillio/common/episodeAutoPlay');

// Was components/Video/styles.less. `.video-container` was a 0.5rem bottom margin
// (kept as a hook for VideosList); `.selected` is the 3s border-flash whose
// keyframe (video-selected-border) lives in styles/tailwind.css.
const VIDEO_ROW = 'mb-2';
const VIDEO_SELECTED = 'animate-[video-selected-border_3s_ease-in-out_forwards]';
const useProfile = require('rillio/common/useProfile');
const { usePlatform } = require('rillio/common/Platform');

// The row's preload badge: a small round slot the ring circles while the
// download runs; its details box opens just above it.
const ROW_RING_PLACEMENT: PreloadDetailsPlacement = { align: 'center', sideOffset: 4 };

type Props = {
    className?: string;
    id?: string;
    title?: string;
    thumbnail?: string;
    season?: number;
    episode?: number;
    released?: Date;
    upcoming?: boolean;
    watched?: boolean;
    progress?: number;
    scheduled?: boolean;
    seasonWatched?: boolean;
    selected?: boolean;
    deepLinks?: { metaDetailsStreams?: string; player?: string };
    // The row sits in the player's episode drawer: picking an episode then
    // REPLACES the playing one in history (Back leaves the player, it does
    // not step back through episodes). On the details page the pick is
    // pushed, so Back from the player returns to the episode list.
    inPlayer?: boolean;
    onSelect?: () => void;
    onMarkVideoAsWatched?: (video: { id?: string; released?: Date }, watched?: boolean) => void;
    onMarkSeasonAsWatched?: (season?: number, seasonWatched?: boolean) => void;
    // The episode lists' Preload (useEpisodePreload; the details page and
    // the player's episode drawer): the menu items, the Preloaded / On disk /
    // preloading badge, Media details and Remove from device. Absent
    // elsewhere, which then has none of them.
    preload?: EpisodePreloadRow;
};

type VideoType = React.FC<Props> & { Placeholder?: typeof VideoPlaceholder };

const Video: VideoType = ({
    className, id, title, thumbnail, season, episode, released, upcoming, watched, progress,
    scheduled, seasonWatched, selected, deepLinks, inPlayer, onSelect, onMarkVideoAsWatched, onMarkSeasonAsWatched, preload, ...props
}) => {
    const { t } = useTranslation();
    const profile = useProfile();
    const navigate = useNavigate();
    const location = useLocation();
    const platform = usePlatform();
    const tauri = useTauriApi();
    const rowRef = useRef<HTMLElement>(null);
    // Media details (the stream info window) for the row's cached file.
    const [detailsOpen, setDetailsOpen] = useState(false);
    // The question before removing a whole pack (null: none open).
    const [removeAsk, setRemoveAsk] = useState<RemoveQuestion | null>(null);

    const blurThumbnail = !!(profile.settings.hideSpoilers && season && episode && !watched);

    // Picking the episode in the player's drawer plays it: a stream the core
    // already resolved for it (deepLinks.player) directly, otherwise its
    // streams route asked to play the recommended stream on its own
    // (common/episodeAutoPlay). On the details page a pick only opens the
    // episode's streams, pushed ON the details page (said so, for the streams
    // page's back button); it plays straight away only when there is no
    // streams page to show.
    const play = useCallback(() => {
        if (typeof onSelect === 'function') {
            onSelect();
        }
        if (!deepLinks) {
            return;
        }
        const hasStreams = typeof deepLinks.metaDetailsStreams === 'string';
        if (inPlayer !== true && hasStreams) {
            navigate(toPath(deepLinks.metaDetailsStreams), { state: carryHistoryState({ [BELOW_IS_DETAILS]: true }) });
        } else if (typeof deepLinks.player === 'string') {
            navigate(toPath(deepLinks.player), inPlayer === true ? undefined : { state: { [BELOW_IS_DETAILS]: true } });
        } else if (hasStreams) {
            // The drawer's pick replaces the player and keeps what the
            // player's entry knew.
            navigate(toPath(autoPlayLink(deepLinks.metaDetailsStreams)), { replace: true, state: carryHistoryState(location.state) });
        }
    }, [deepLinks, onSelect, navigate, inPlayer, location.state]);

    // The streams list, exactly as a pick used to open it.
    const chooseSource = useCallback((event?: React.SyntheticEvent) => {
        event?.stopPropagation();
        if (typeof onSelect === 'function') {
            onSelect();
        }
        if (deepLinks && typeof deepLinks.metaDetailsStreams === 'string') {
            navigate(toPath(deepLinks.metaDetailsStreams), { replace: !platform.isMobile });
        }
    }, [deepLinks, onSelect, navigate, platform.isMobile]);
    const canChooseSource = typeof deepLinks?.metaDetailsStreams === 'string';

    const onRowClick = useCallback((event: React.MouseEvent) => {
        // Ctrl+click opens the context menu (parity with the old Popup gesture) by
        // synthesizing a contextmenu event that Radix ContextMenu picks up.
        if (event.ctrlKey) {
            event.preventDefault();
            event.currentTarget.dispatchEvent(new MouseEvent('contextmenu', {
                bubbles: true,
                clientX: event.clientX,
                clientY: event.clientY,
            }));
            return;
        }
        play();
    }, [play]);

    const onToggleWatched = useCallback(() => {
        if (typeof onMarkVideoAsWatched === 'function') {
            onMarkVideoAsWatched({ id, released }, watched);
        }
    }, [id, released, watched, onMarkVideoAsWatched]);
    const onToggleSeasonWatched = useCallback(() => {
        if (typeof onMarkSeasonAsWatched === 'function') {
            onMarkSeasonAsWatched(season, seasonWatched);
        }
    }, [season, seasonWatched, onMarkSeasonAsWatched]);

    useEffect(() => {
        if (selected && rowRef.current) {
            if ((progress && watched) || !watched) {
                rowRef.current.scrollIntoView({ behavior: 'smooth', block: 'nearest', inline: 'start' });
            }
        }
    }, [selected]);

    const renderThumbnailFallback = useMemo(() => () => (
        <Film className="block h-20 w-32 bg-[var(--overlay-color)] p-4 text-fg opacity-25" />
    ), []);

    return (
        <div className="group relative">
            <ContextMenu>
                <ContextMenuTrigger asChild>
                    <Button
                        ref={rowRef}
                        variant="ghost"
                        title={title}
                        {...props}
                        onClick={onRowClick}
                        className={cn(
                            'flex h-auto scroll-m-5 flex-row flex-wrap items-center justify-start gap-0 rounded-card border-[0.15rem] border-transparent p-2 text-base font-normal whitespace-normal',
                            'hover:bg-[var(--overlay-color)] focus:bg-[var(--overlay-color)] focus-visible:outline-none data-[state=open]:bg-[var(--overlay-color)]',
                            VIDEO_ROW,
                            selected && VIDEO_SELECTED,
                            className,
                        )}
                    >
                        {
                            typeof thumbnail === 'string' && thumbnail.length > 0 ?
                                <div className="relative flex-none overflow-hidden rounded-[0.3rem]">
                                    <Image
                                        className={cn('pointer-events-none block h-20 w-32 bg-[var(--overlay-color)] object-cover object-center opacity-90', blurThumbnail && 'blur-[0.5rem]')}
                                        src={thumbnail}
                                        alt={' '}
                                        renderFallback={renderThumbnailFallback}
                                    />
                                    {
                                        typeof progress === 'number' && !isNaN(progress) && progress > 0 ?
                                            <div className="absolute bottom-2 left-2 right-2 rounded-card">
                                                <div className="relative z-[1] h-[0.4rem] bg-primary" style={{ width: `${progress}%` }} />
                                                <div className="absolute inset-0 z-0 bg-fg opacity-20" />
                                            </div>
                                            :
                                            null
                                    }
                                </div>
                                :
                                null
                        }
                        <div className="flex flex-1 flex-col justify-center self-stretch pl-6 pr-2">
                            <div className={cn('mb-4 line-clamp-2 text-fg', canChooseSource && 'pr-28')}>
                                {typeof episode === 'number' && !isNaN(episode) ? `${episode}. ` : null}
                                {typeof title === 'string' && title.length > 0 ? title : id}
                            </div>
                            <div className="flex flex-row items-center justify-end">
                                {
                                    released instanceof Date && !isNaN(released.getTime()) ?
                                        <div className="flex-1 mr-2 overflow-hidden py-[0.2rem] text-[0.8rem] font-medium whitespace-nowrap text-ellipsis text-fg opacity-[0.44]">
                                            {released.toLocaleString(profile.settings.interfaceLanguage, { year: 'numeric', month: 'short', day: 'numeric' })}
                                        </div>
                                        :
                                        scheduled ?
                                            <div className="flex-1 mr-2 overflow-hidden py-[0.2rem] text-[0.8rem] font-medium whitespace-nowrap text-ellipsis text-fg opacity-[0.44]" title={t('TBA')}>
                                                {t('TBA')}
                                            </div>
                                            :
                                            null
                                }
                                <div className="flex h-[1.6rem] flex-[0_1_auto] flex-row items-center rounded-[0.3rem] [&>*:nth-child(2)]:ml-2">
                                    {
                                        upcoming && !watched ?
                                            <div className="flex h-full max-w-40 flex-none items-center rounded-[0.3rem] bg-[var(--color-accent-soft)] px-2 [&:not(:only-child)]:max-w-20">
                                                <div className="overflow-hidden text-[0.8rem] font-extrabold uppercase whitespace-nowrap text-ellipsis text-primary">{t('UPCOMING')}</div>
                                            </div>
                                            :
                                            null
                                    }
                                    {
                                        watched ?
                                            <div className="flex h-full max-w-40 flex-none items-center rounded-[0.3rem] bg-[var(--overlay-color)] px-2 [&:not(:only-child)]:max-w-20">
                                                <Eye className="mr-1 h-[1.15rem] w-[1.15rem] text-fg-muted" />
                                                <div className="overflow-hidden text-[0.8rem] font-extrabold uppercase whitespace-nowrap text-ellipsis text-fg-muted">{t('CTX_WATCHED')}</div>
                                            </div>
                                            :
                                            null
                                    }
                                    {
                                        // Preloaded: the whole file is here and
                                        // kept (accent: it is ready to play).
                                        preload?.kind === 'preloaded' ?
                                            <Tooltip label={
                                                <div className="flex flex-col gap-0.5">
                                                    <div className="font-semibold">{t('PRELOAD_MENU_DONE')}</div>
                                                    <div className="text-fg-muted">{t('PRELOAD_READY_EXPLAIN')}</div>
                                                </div>
                                            }>
                                                <span role="img" aria-label={t('PRELOAD_MENU_DONE')} data-episode-cache="preloaded" className="flex size-6 flex-none items-center justify-center text-accent">
                                                    <HardDrive className="size-3.5" />
                                                </span>
                                            </Tooltip>
                                            :
                                            // On disk: its file is here but nobody
                                            // kept it (an episode watched before),
                                            // said quietly.
                                            preload?.kind === 'onDisk' ?
                                                <Tooltip label={t('PRELOAD_ON_DEVICE')}>
                                                    <span role="img" aria-label={t('PRELOAD_ON_DEVICE')} data-episode-cache="onDisk" className="flex size-6 flex-none items-center justify-center text-fg-muted">
                                                        <Archive className="size-3.5" />
                                                    </span>
                                                </Tooltip>
                                                :
                                                // Downloading (or a preload that failed):
                                                // the player's preload ring around a
                                                // download glyph, its details on hover.
                                                preload?.progress ?
                                                    <PreloadRing progress={preload.progress} placement={ROW_RING_PLACEMENT}>
                                                        <span role="img" aria-label={preload.menuLabel} data-episode-cache={preload.kind} className="flex size-6 flex-none items-center justify-center text-fg-muted">
                                                            <Download className="size-3.5" />
                                                        </span>
                                                    </PreloadRing>
                                                    :
                                                    null
                                    }
                                </div>
                            </div>
                        </div>
                    </Button>
                </ContextMenuTrigger>
                <ContextMenuContent className="min-w-[12rem]">
                    <ContextMenuItem className="px-6 py-4 font-medium text-fg" onSelect={play}>
                        {t('CTX_WATCH')}
                    </ContextMenuItem>
                    {
                        canChooseSource ?
                            <ContextMenuItem className="px-6 py-4 font-medium text-fg" onSelect={() => chooseSource()}>
                                {t('EPISODE_CHOOSE_SOURCE')}
                            </ContextMenuItem>
                            :
                            null
                    }
                    {
                        // Disabled, it says what is already happening
                        // (finding a source, the progress, Preloaded): a row
                        // never starts a second download.
                        preload ?
                            <ContextMenuItem
                                className="px-6 py-4 font-medium text-fg"
                                disabled={preload.menuDisabled}
                                data-episode-preload={preload.kind}
                                onSelect={() => preload.start(() => chooseSource())}
                            >
                                {preload.menuLabel}
                            </ContextMenuItem>
                            :
                            null
                    }
                    {
                        preload?.details ?
                            <ContextMenuItem className="px-6 py-4 font-medium text-fg" onSelect={() => setDetailsOpen(true)}>
                                {t('PRELOAD_MEDIA_DETAILS')}
                            </ContextMenuItem>
                            :
                            null
                    }
                    {
                        // The Cached page's delete, for an episode on this
                        // device (it says what else goes with a pack).
                        // A removal that takes more than this episode (a
                        // pack) asks first; one episode goes in one click.
                        preload?.remove ?
                            <ContextMenuItem
                                className="px-6 py-4 font-medium text-fg"
                                data-episode-remove=""
                                onSelect={preload.remove.confirm !== null ? () => setRemoveAsk(preload.remove?.confirm ?? null) : preload.remove.run}
                            >
                                {preload.remove.label}
                            </ContextMenuItem>
                            :
                            null
                    }
                    <ContextMenuItem className="px-6 py-4 font-medium text-fg" onSelect={onToggleWatched}>
                        {watched ? t('CTX_MARK_NON_WATCHED') : t('CTX_MARK_WATCHED')}
                    </ContextMenuItem>
                    <ContextMenuItem className="px-6 py-4 font-medium text-fg" onSelect={onToggleSeasonWatched}>
                        {seasonWatched ? t('CTX_UNMARK_REST') : t('CTX_MARK_REST')}
                    </ContextMenuItem>
                </ContextMenuContent>
            </ContextMenu>
            {
            // The streams list stays one quiet click away. A sibling of the
            // row, not inside it (a button inside a button is invalid and
            // swallows focus); shown on hover and whenever focus is in the
            // row or on it, so keyboard and gamepad reach it too.
                canChooseSource ?
                    <Button
                        variant="ghost"
                        onClick={chooseSource}
                        title={t('EPISODE_CHOOSE_SOURCE')}
                        className="absolute right-3 top-3 h-7 rounded-full bg-surface px-3 text-xs font-medium text-fg-muted opacity-0 transition hover:bg-surface-hover hover:text-fg focus-visible:opacity-100 group-hover:opacity-100 group-focus-within:opacity-100"
                    >
                        {t('EPISODE_CHOOSE_SOURCE')}
                    </Button>
                    :
                    null
            }
            {
                // The streams page's stream info window, for the cached file.
                // Its Play plays that file (or, before the cache lists it, the
                // row's Watch). What it reads goes to the colour store; no
                // tile here shows a colour, so there is nothing else to update.
                detailsOpen && preload?.details ?
                    <StreamInfoModal
                        stream={{ ...preload.details.stream, onClick: preload.details.play ?? play }}
                        open={detailsOpen}
                        onClose={() => setDetailsOpen(false)}
                        onRead={() => undefined}
                        tauri={tauri}
                        serverUrl={typeof profile.settings.streamingServerUrl === 'string' ? profile.settings.streamingServerUrl : null}
                    />
                    :
                    null
            }
            {/* Remove from device of a whole pack: the app's confirm (the kit Dialog). */}
            <Dialog open={removeAsk !== null} onOpenChange={(open) => { if (!open) setRemoveAsk(null); }}>
                <DialogContent className="max-w-md gap-6" data-episode-remove-confirm="">
                    <DialogHeader>
                        <DialogTitle>{removeAsk?.title}</DialogTitle>
                        <DialogDescription>{removeAsk?.message}</DialogDescription>
                    </DialogHeader>
                    <DialogFooter>
                        <Button variant="ghost" className="bg-surface-hover text-fg hover:brightness-110" onClick={() => setRemoveAsk(null)}>
                            {t('BUTTON_CANCEL')}
                        </Button>
                        <Button
                            className="bg-danger text-fg hover:brightness-110"
                            onClick={() => {
                                // Runs what this question was about; when a poll
                                // changed the removal meanwhile, the dialog asks
                                // again with the new count (removalAfterAsking).
                                const remove = preload?.remove ?? null;
                                setRemoveAsk(remove !== null && removeAsk !== null ? remove.confirmed(removeAsk) : null);
                            }}
                        >
                            {removeAsk?.action}
                        </Button>
                    </DialogFooter>
                </DialogContent>
            </Dialog>
        </div>
    );
};

Video.Placeholder = VideoPlaceholder;

export default Video;
