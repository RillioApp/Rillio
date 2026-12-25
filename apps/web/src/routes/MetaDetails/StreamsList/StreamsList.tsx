// Copyright (C) 2017-2023 Smart code 203358507

/**
 * StreamsList (Phase 3 clean-room rewrite).
 *
 * The stream panel container + state machine, view-layer rebuilt on Tailwind tokens
 * and the kit Select (addon filter) / Button. All logic is reused verbatim:
 * streamsByAddon / filteredStreams / selectableOptions memos, countLoadingAddons,
 * showInstallAddonsButton (profile-gated), backButtonOnClick (toPath deep link),
 * the addon-change scroll-to-top, and the episode-picker handoff. CuratedStreams is
 * the primary streams view; the legacy per-stream Popup row was retired (only its
 * placeholder was ever rendered here, now a local StreamPlaceholder).
 */

import React from 'react';
import { useLocation, useNavigate } from 'react-router';
import { useSearchParams } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { ChevronLeft, Puzzle } from 'lucide-react';
import { Image } from 'rillio/components';
import { usePlatform, useProfile, useToast } from 'rillio/common';
import { openModal } from 'rillio/common/modalEvents';
import { getAutoPickPreference } from 'rillio/common/autoPickPrefs';
import { Button } from 'rillio/components/ui/button';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from 'rillio/components/ui/select';
import { cn } from 'rillio/components/ui/cn';
import CuratedStreams, { type AutoPick } from './CuratedStreams';
import { failedAddons } from 'rillio/common/wantedStreamAudio';
import CachedStreams from './CachedStreams';
import useCachedStreams from './useCachedStreams';
import StreamPlaceholder from './StreamPlaceholder';
import SeasonEpisodePicker from '../EpisodePicker';

const toPath = require('rillio-router/toPath').default;
const { wantsAutoPlay, carryHistoryState, belowIsDetails } = require('rillio/common/episodeAutoPlay');
const autoPickRules = require('./autoPick');

const ALL_ADDONS_KEY = 'ALL';

const emptyImage = require('/assets/images/empty.svg');

type Props = {
    className?: string;
    streams: any[];
    video?: any;
    type?: string;
    // Identity of what is on screen, so already-downloaded copies of THIS title
    // can be surfaced above the addon streams (see CachedStreams).
    metaId?: string | null;
    videoId?: string | null;
    // The title's name and the addon that served its meta: a cached torrent
    // with no record of this title still plays as a catalog play would.
    metaName?: string | null;
    // The audio language chosen in this title (core series_choices): the
    // streams' ranking wants it before the Audio language setting.
    seriesAudioLanguage?: string | null;
    metaTransportUrl?: string | null;
    libraryItem?: any;
    // The stream this title was last played from (the core's lastStream):
    // its torrent ranks first (the ranking's continuity term).
    lastStream?: any;
    // The video this ROUTE asks for. `videoId` is the one the core's model is
    // loaded for: until the two are equal, the streams shown are the previous
    // video's (or none).
    routeVideoId?: string | null;
    onEpisodeSearch?: (season: number, episode: number) => void;
};

const StreamsList = ({ className, video, type, metaId, videoId, metaName, seriesAudioLanguage = null, metaTransportUrl, libraryItem, lastStream, routeVideoId = null, onEpisodeSearch, ...props }: Props) => {
    const { t } = useTranslation();
    const platform = usePlatform();
    const profile = useProfile();
    const navigate = useNavigate();
    const location = useLocation();
    const toast = useToast();
    const [searchParams] = useSearchParams();
    // An episode pick lands here asking to play on its own (see
    // common/episodeAutoPlay); dropping the flag leaves the list, as before.
    const autoPlay = wantsAutoPlay(searchParams);
    // The viewer's auto-pick preference (Settings), read again for every
    // navigation (each episode pick or arrow press is a new location.key, the
    // same key the pick request is built from): Settings is a modal over this
    // mounted page, so a change there applies to the very next pick.
    const autoPickPreference = React.useMemo(getAutoPickPreference, [location.key]);
    const autoPickPreset: string = autoPickRules.presetForPreference(autoPickPreference);
    const showList = React.useCallback(() => {
        navigate(location.pathname, { replace: true, state: carryHistoryState(location.state) });
    }, [navigate, location.pathname, location.state]);
    const watchingInfoHash = typeof lastStream?.infoHash === 'string' ? lastStream.infoHash : null;
    const watchingSeason = typeof video?.season === 'number' ? video.season : null;
    const watchingEpisode = typeof video?.episode === 'number' ? video.episode : null;
    const watching = React.useMemo(() => (watchingInfoHash !== null ?
        { infoHash: watchingInfoHash, season: watchingSeason, episode: watchingEpisode }
        :
        null), [watchingInfoHash, watchingSeason, watchingEpisode]);
    const streamsContainerRef = React.useRef<HTMLDivElement>(null);
    const [selectedAddon, setSelectedAddon] = React.useState(ALL_ADDONS_KEY);
    const onAddonSelected = React.useCallback((value: string) => {
        streamsContainerRef.current?.scrollTo({ top: 0, left: 0, behavior: platform.name === 'ios' ? 'smooth' : 'instant' });
        setSelectedAddon(value);
    }, [platform]);
    const showInstallAddonsButton = React.useMemo(() => {
        return !profile || profile.auth === null || profile.auth?.user?.isNewUser === true && !video?.upcoming;
    }, [profile, video]);
    const backButtonOnClick = React.useCallback(() => {
        // Reached by an episode pick pushed on the details page: step back
        // to that entry (a replace to it would leave the details page twice).
        if (belowIsDetails(location.state)) {
            navigate(-1);
        } else if (video.deepLinks && typeof video.deepLinks.metaDetailsVideos === 'string') {
            const navigateTo = `${video.deepLinks.metaDetailsVideos}${
                typeof video.season === 'number'
                    ? `?${new URLSearchParams({ 'season': video.season })}`
                    : ''}`;
            navigate(toPath(navigateTo), { replace: true });
        } else {
            navigate(-1);
        }
    }, [video, location.state, navigate]);
    const countLoadingAddons = React.useMemo(() => {
        return props.streams.filter((stream) => stream.content.type === 'Loading').length;
    }, [props.streams]);
    const countFailedAddons = React.useMemo(() => failedAddons(props.streams), [props.streams]);
    const streamsByAddon = React.useMemo(() => {
        return props.streams
            .filter((streams) => streams.content.type === 'Ready')
            .reduce((streamsByAddon, streams) => {
                streamsByAddon[streams.addon.transportUrl] = {
                    addon: streams.addon,
                    streams: streams.content.content.map((stream) => ({
                        ...stream,
                        addonName: streams.addon.manifest.name
                    }))
                };

                return streamsByAddon;
            }, {});
    }, [props.streams]);
    const filteredStreams = React.useMemo(() => {
        return selectedAddon === ALL_ADDONS_KEY ?
            Object.values(streamsByAddon).map(({ streams }: any) => streams).flat(1)
            :
            streamsByAddon[selectedAddon] ?
                streamsByAddon[selectedAddon].streams
                :
                [];
    }, [streamsByAddon, selectedAddon]);
    const addonOptions = React.useMemo(() => {
        return [
            { value: ALL_ADDONS_KEY, label: t('ALL_ADDONS') },
            ...Object.keys(streamsByAddon).map((transportUrl) => ({
                value: transportUrl,
                label: streamsByAddon[transportUrl].addon.manifest.name,
            }))
        ];
    }, [streamsByAddon]);

    const handleEpisodePicker = React.useCallback((season: number, episode: number) => {
        onEpisodeSearch?.(season, episode);
    }, [onEpisodeSearch]);

    // Copies of this title already on disk. Rendered OUTSIDE the addon-state
    // branches below: whether addons are loading, empty or erroring has nothing
    // to do with whether the file is already here, and "no streams" while the
    // movie sits fully downloaded was the worst version of that.
    // Every addon's streams, regardless of the addon filter: an addon listing a
    // cached torrent for this episode is evidence of what that torrent is.
    // Each tagged with the addon that listed it, which becomes the stream
    // transport url of a deep link built for that torrent.
    const allAddonStreams = React.useMemo(() => {
        return props.streams
            .filter((streams) => streams.content.type === 'Ready')
            .flatMap((streams) => streams.content.content.map((stream: any) => ({
                ...stream,
                addonTransportUrl: streams.addon?.transportUrl,
            })));
    }, [props.streams]);
    const cachedStreams = useCachedStreams({
        metaId: metaId ?? null,
        videoId: videoId ?? null,
        season: typeof video?.season === 'number' ? video.season : null,
        episode: typeof video?.episode === 'number' ? video.episode : null,
        addonStreams: allAddonStreams,
        page: {
            type: type ?? null,
            name: metaName ?? null,
            metaTransportUrl: metaTransportUrl ?? null,
        },
    });
    // Whether the curated carousel will render (it is the preferred home for
    // the on-device tiles; see the fallback below).
    const hasCuratedStreams = filteredStreams.length > 0;

    // Auto-play: the curated recommendation plays as soon as the list has
    // settled (CuratedStreams useAutoPick). When nothing can be picked the
    // list opens instead, and says so: never a dead end.
    const fallBackToList = React.useCallback(() => {
        console.warn('StreamsList: no stream could be picked automatically, showing the list');
        toast.show({ type: 'info', title: t('AUTO_PICK_NO_SOURCE'), timeout: 5000 });
        showList();
    }, [showList, t, toast]);
    // Only once the core's model is on THIS video, one request per navigation
    // (autoPick.pickRequestKey, jest-covered: a pick of another episode while
    // one waits never plays the old one).
    const requestKey: string | null = autoPickRules.pickRequestKey({ autoPlay, routeVideoId, modelVideoId: videoId, locationKey: location.key });
    const autoPickLive = requestKey !== null;
    const autoPick = React.useMemo<AutoPick | null>(() => (requestKey !== null ? {
        requestKey,
        loadingAddons: countLoadingAddons,
        onPick: (stream: any) => {
            navigate(toPath(stream.deepLinks.player), { replace: true, state: carryHistoryState(location.state, { autoPicked: true }) });
        },
        onFallback: fallBackToList,
    } : null), [requestKey, location.state, countLoadingAddons, navigate, fallBackToList]);
    // No stream at all once every addon answered (or no addon to ask): the
    // carousel never mounts, so the fallback is decided here.
    React.useEffect(() => {
        if (autoPickLive && countLoadingAddons === 0 && !hasCuratedStreams) {
            fallBackToList();
        }
    }, [autoPickLive, countLoadingAddons, hasCuratedStreams, fallBackToList]);

    return (
        <div className={cn('flex flex-col', className)}>
            <div className="z-[2] mx-4 mt-4 flex items-center gap-x-2">
                {
                    video ?
                        <React.Fragment>
                            <Button
                                variant="ghost"
                                tabIndex={0}
                                onClick={backButtonOnClick}
                                className="size-11 flex-none p-0 text-fg-muted hover:text-fg"
                                title={t('BACK')}
                            >
                                <ChevronLeft className="size-6" />
                            </Button>
                            <div className="min-w-[45%] overflow-hidden text-ellipsis whitespace-nowrap text-fg">
                                {typeof video.season === 'number' && typeof video.episode === 'number'
                                    ? `S${video.season}E${video.episode}${video.title ? ` ${video.title}` : ''}`
                                    : (video.title ?? '')}
                            </div>
                        </React.Fragment>
                        :
                        null
                }
                {
                    Object.keys(streamsByAddon).length > 1 ?
                        <Select value={selectedAddon} onValueChange={onAddonSelected}>
                            <SelectTrigger className="ml-auto h-8 flex-none bg-white/5 px-3 text-xs text-fg-muted hover:bg-surface-hover">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                {addonOptions.map((option) => (
                                    <SelectItem key={option.value} value={option.value}>{option.label}</SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                        :
                        null
                }
            </div>
            {
                // Auto-play in progress: say what is happening, and keep the
                // list one click away.
                autoPlay ?
                    <div role="status" className="mx-4 mt-3 flex items-center justify-center gap-3 text-sm text-fg-muted">
                        <span className="size-2 shrink-0 animate-pulse rounded-full bg-accent" />
                        <span>{t(autoPickPreference === 'speed' ? 'AUTO_PICK_STARTING_FAST' : 'AUTO_PICK_STARTING')}</span>
                        <Button
                            variant="ghost"
                            onClick={showList}
                            className="h-7 rounded-full bg-surface px-3 text-xs font-medium text-fg-muted hover:bg-surface-hover hover:text-fg"
                        >
                            {t('EPISODE_CHOOSE_SOURCE')}
                        </Button>
                    </div>
                    :
                    null
            }
            {
                // Fallback placement: with no curated carousel to sit in (no
                // addons, or every one of them errored) the on-device copy still
                // has to be reachable - that case is exactly when it matters most.
                cachedStreams.length > 0 && !hasCuratedStreams ?
                    <div className="flex flex-wrap justify-center gap-1 px-4 pt-2">
                        <CachedStreams streams={cachedStreams} libraryItem={libraryItem} videoId={videoId ?? null} />
                    </div>
                    :
                    null
            }
            {
                props.streams.length === 0 ?
                    <div className="flex flex-col items-center self-stretch overflow-y-auto p-4">
                        {
                            type === 'series' ?
                                <SeasonEpisodePicker className="flex-none" onSubmit={handleEpisodePicker} />
                                : null
                        }
                        <Image className="mb-4 h-40 w-40 max-w-full flex-none object-contain object-center opacity-90" src={emptyImage} alt={' '} />
                        <div className="mb-8 flex-none text-center text-[1.4rem] text-fg">{t('ERR_NO_ADDONS_FOR_STREAMS')}</div>
                    </div>
                    :
                    props.streams.every((streams) => streams.content.type === 'Err') ?
                        <div className="flex flex-col items-center self-stretch overflow-y-auto p-4">
                            {
                                type === 'series' ?
                                    <SeasonEpisodePicker className="flex-none" onSubmit={handleEpisodePicker} />
                                    : null
                            }
                            {
                                video?.upcoming ?
                                    <div className="mb-8 flex-none text-center text-[1.4rem] text-fg">{t('UPCOMING')}...</div>
                                    : null
                            }
                            <Image className="mb-4 h-40 w-40 max-w-full flex-none object-contain object-center opacity-90" src={emptyImage} alt={' '} />
                            <div className="mb-8 flex-none text-center text-[1.4rem] text-fg">{t('NO_STREAM')}</div>
                            {
                                showInstallAddonsButton ?
                                    <Button
                                        onClick={() => openModal('addons')}
                                        title={t('ADDON_CATALOGUE_MORE')}
                                        className="mx-auto my-4 h-16 max-w-[50%] gap-4 px-8 text-base font-bold"
                                    >
                                        <Puzzle className="size-8" />
                                        <span className="max-h-[3.6em] text-center">{t('ADDON_CATALOGUE_MORE')}</span>
                                    </Button>
                                    :
                                    null
                            }
                        </div>
                        :
                        filteredStreams.length === 0 ?
                            <div ref={streamsContainerRef} className="mt-4 flex flex-1 flex-col self-stretch overflow-y-auto">
                                <StreamPlaceholder />
                                <StreamPlaceholder />
                            </div>
                            :
                            <React.Fragment>
                                <div className="mt-4 flex flex-1 flex-col self-stretch overflow-y-auto" ref={streamsContainerRef}>
                                    <CuratedStreams
                                        streams={filteredStreams}
                                        addonsLoading={countLoadingAddons}
                                        addonsFailed={countFailedAddons}
                                        allAddons={selectedAddon === ALL_ADDONS_KEY}
                                        metaId={metaId ?? null}
                                        videoId={videoId ?? null}
                                        titleName={metaName ?? null}
                                        episodeName={typeof video?.title === 'string' ? video.title : null}
                                        seriesAudioLanguage={seriesAudioLanguage}
                                        watching={watching}
                                        autoPick={autoPick}
                                        autoPickPreset={autoPickPreset}
                                        cached={cachedStreams}
                                        leading={
                                            <CachedStreams
                                                streams={cachedStreams}
                                                libraryItem={libraryItem}
                                                videoId={videoId ?? null}
                                            />
                                        }
                                    />
                                    {
                                        // Streams exist, so addons are already installed: a quiet
                                        // little link, not the yellow call-to-action.
                                        showInstallAddonsButton ?
                                            <Button variant="ghost" className={'mx-auto mt-1 h-7 gap-1.5 bg-white/5 px-3 text-xs font-medium text-fg-muted hover:bg-white/10 hover:text-fg'} title={t('ADDON_CATALOGUE_MORE')} onClick={() => openModal('addons')}>
                                                <Puzzle className={'size-3.5'} />
                                                {t('ADDON_CATALOGUE_MORE')}
                                            </Button>
                                            :
                                            null
                                    }
                                </div>
                                {
                                    countLoadingAddons > 0 ?
                                        <div className="z-[1] m-8 flex flex-col items-center justify-center gap-4">
                                            <div className="text-base text-fg">
                                                {countLoadingAddons} {t('MOBILE_ADDONS_LOADING')}
                                            </div>
                                            <span className="h-[0.3em] w-[90%] rounded bg-accent" />
                                        </div>
                                        :
                                        null
                                }
                            </React.Fragment>
            }
        </div>
    );
};

export default StreamsList;
