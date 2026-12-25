// Copyright (C) 2017-2026 Smart code 203358507

// The audio the stream ranking wants (common/streamAudio wantedAudio): the
// title's remembered audio language (core series_choices), else the Audio
// language setting, which may be "original". Shared by the streams page
// (CuratedStreams), the episode list's Preload and the player's side drawer,
// so all three rank for the same audio. The subtitles language is the
// player's alone (its default subtitle track), no longer the ranking's.
//
// Also the two memories around it: the language picked on the streams page
// until the meta details model brings it (common/seriesAudioPick, one store
// for the whole page), and the original language the ranking decided per
// title, for the player (common/titleOriginalAudio).

import React from 'react';
import { useCore } from 'rillio/core';
import * as languages from './languages';
import { getItem, setItem } from './profileStorage';
import { useRouteOnTop } from './useRouteFocused';

export type AudioWant = { lang: string | null, original: boolean };
export type AudioContext = AudioWant & { titleNames: string[], anime: boolean, torrentAudio: Record<string, (string | null)[][]> };

const streamAudio = require('./streamAudio') as {
    ORIGINAL: string,
    UNDETERMINED: string,
    wantedAudio: (input: { seriesAudioLanguage: string | null, audioLanguage: string | null }) => AudioWant,
    audioContext: (input: {
        want: AudioWant, metaId?: string | null, titleName?: string | null, episodeName?: string | null,
        streams?: any[], torrentAudio?: Record<string, (string | null)[][]>,
    }) => AudioContext,
    titleOriginalOf: (ctx: AudioContext) => string | null,
    TITLE_ORIGINAL_RULES: number,
    shownAudio: (audio: any) => { langs: string[], source: 'file' | 'torrent' | 'name' } | null,
    playerAudioLanguages: (input: { seriesAudioLanguage: string | null, audioLanguage: string | null, metaId: string | null, stream: any, titleOriginal?: string | null }) => string[],
};
const titleOriginalAudio = require('./titleOriginalAudio') as {
    TITLE_ORIGINAL_KEY: string,
    failedAddons: (streams: any[]) => number,
    sampleSize: (input: { streams: any[], addonsLoading: number, allAddons: boolean }) => number | null,
    createTitleOriginals: (storage: {
        load: () => string | null, save: (raw: string) => void,
        report: (message: string, error: unknown) => void, now: () => number,
    }) => {
        read: (metaId: string) => string | null,
        remember: (metaId: string, decision: { lang: string | null, n: number, video: string, rules: number, complete: boolean }) => void,
    },
};
const { seriesAudioPicks } = require('./seriesAudioPick') as {
    seriesAudioPicks: {
        pick: (metaId: string, from: string | null, lang: string) => void,
        clear: () => void,
        settle: (read: () => Promise<{ metaId: string, lang: string | null } | null>) => Promise<void>,
        effective: (metaId: string | null, modelValue: string | null) => string | null,
        subscribe: (listener: () => void) => () => void,
        snapshot: () => unknown,
    },
};

export const { ORIGINAL, UNDETERMINED, wantedAudio, audioContext, titleOriginalOf, shownAudio, playerAudioLanguages } = streamAudio;

// ISO 639-2 code for the app's interface language ('en-US' -> 'eng').
export const interfaceLangCode = (interfaceLanguage: string) =>
    languages.toCode((interfaceLanguage || 'en').split('-')[0]);

// The subtitles language the player defaults to until the viewer sets one.
export const defaultSubtitlesLanguage = (settings: { subtitlesLanguage?: string | null, interfaceLanguage: string }) =>
    languages.toCode(settings.subtitlesLanguage || interfaceLangCode(settings.interfaceLanguage));

export const wantedStreamAudio = (settings: { audioLanguage?: string | null }, seriesAudioLanguage: string | null) =>
    wantedAudio({ seriesAudioLanguage, audioLanguage: settings.audioLanguage ?? null });

// The title's series language as the page should read it: a pick made on
// the streams page stands until the model brings a newer value.
export const useSeriesAudioLanguage = (metaId: string | null, modelValue: string | null): string | null => {
    React.useSyncExternalStore(seriesAudioPicks.subscribe, seriesAudioPicks.snapshot);
    return seriesAudioPicks.effective(metaId, modelValue);
};

export const pickSeriesAudioLanguage = (metaId: string, from: string | null, lang: string) => seriesAudioPicks.pick(metaId, from, lang);

// The title the meta details model holds and its series language, as the
// page reads them (MetaDetails.tsx, metaId and seriesAudioLanguage); null
// until the title is there.
const modelSeriesLanguage = ({ selected, metaItem }: any): { metaId: string, lang: string | null } | null =>
    (selected && metaItem?.content.type === 'Ready' ?
        { metaId: selected.metaPath.id, lang: metaItem.content.content.seriesAudioLanguage ?? null } : null);

// For the meta details page: settles the pick when the page comes back on
// top (it stays mounted under the player, where the language may have been
// switched) and ends it when the page goes away. useModelState re-reads the
// model for the page itself on coming back; the two answers may land in
// either order (common/seriesAudioPick). Not on mount: the page's first
// state comes from the same model.
export const useSettledSeriesAudioPick = (): void => {
    const core = useCore();
    const onTop = useRouteOnTop();
    const covered = React.useRef(false);
    React.useEffect(() => {
        if (!onTop) covered.current = true;
        if (!onTop || !covered.current) return;
        covered.current = false;
        seriesAudioPicks.settle(async () => modelSeriesLanguage(await core.transport.getState('meta_details')))
            .catch((error) => console.error('seriesAudioPick: the meta details could not be read again', error));
    }, [onTop]);
    React.useEffect(() => () => seriesAudioPicks.clear(), []);
};

const { TITLE_ORIGINAL_KEY } = titleOriginalAudio;
export const { failedAddons } = titleOriginalAudio;

// The active profile's store; an unreadable one is said in the console once.
const titleOriginals = titleOriginalAudio.createTitleOriginals({
    load: () => getItem(TITLE_ORIGINAL_KEY),
    save: (raw) => setItem(TITLE_ORIGINAL_KEY, raw),
    report: (message, error) => console.error(message, error),
    now: () => Date.now(),
});

// The original language the ranking decided for a title, null when none
// was (or the store cannot be read: the player then plays the file's
// default track).
export const readTitleOriginal = (metaId: string | null): string | null =>
    (metaId === null ? null : titleOriginals.read(metaId));

// Remembers what the ranking decided over the streams shown
// (`titleOriginal`, null: no original) for the player, which sees only the
// stream it plays. Only the full set decides it: every addon in, no addon
// filter (sampleSize). Decided for this video, the one played next (a
// movie's is the title).
export const useRememberedTitleOriginal = ({ metaId, videoId, titleOriginal, streams, addonsLoading, addonsFailed, allAddons }: {
    metaId: string | null, videoId: string | null, titleOriginal: string | null,
    streams: any[], addonsLoading: number, addonsFailed: number, allAddons: boolean,
}): void => {
    const sample = titleOriginalAudio.sampleSize({ streams, addonsLoading, allAddons });
    const video = videoId ?? metaId;
    const complete = addonsFailed === 0;
    React.useEffect(() => {
        if (metaId === null || video === null || sample === null) return;
        titleOriginals.remember(metaId, { lang: titleOriginal, n: sample, video, rules: streamAudio.TITLE_ORIGINAL_RULES, complete });
    }, [metaId, video, titleOriginal, sample, complete]);
};
