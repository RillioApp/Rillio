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
import * as languages from './languages';
import { getItem, setItem } from './profileStorage';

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
    shownAudio: (audio: any) => { langs: string[], source: 'file' | 'torrent' | 'name' } | null,
    playerAudioLanguages: (input: { seriesAudioLanguage: string | null, audioLanguage: string | null, metaId: string | null, stream: any, titleOriginal?: string | null }) => string[],
};
const titleOriginals = require('./titleOriginalAudio') as {
    readTitleOriginals: (raw: string | null) => Record<string, { lang: string, at: number }>,
    withTitleOriginal: (titles: Record<string, { lang: string, at: number }>, metaId: string, lang: string | null, now: number) => Record<string, { lang: string, at: number }>,
    writeTitleOriginals: (titles: Record<string, { lang: string, at: number }>) => string,
};
const { seriesAudioPicks } = require('./seriesAudioPick') as {
    seriesAudioPicks: {
        pick: (metaId: string, from: string | null, lang: string) => void,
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

const TITLE_ORIGINAL_KEY = 'rillio.titleOriginalAudio';

// The original language the ranking decided for a title, null when none
// was (or the store cannot be read: said in the console, the player then
// plays the file's default track).
export const readTitleOriginal = (metaId: string | null): string | null => {
    if (metaId === null) return null;
    try {
        return titleOriginals.readTitleOriginals(getItem(TITLE_ORIGINAL_KEY))[metaId]?.lang ?? null;
    } catch (error) {
        console.error('titleOriginalAudio: the remembered original languages could not be read', error);
        return null;
    }
};

// Remember what the ranking decided (null forgets it). Writes only a change;
// an unreadable store is left as it is (said in the console).
export const rememberTitleOriginal = (metaId: string, lang: string | null): void => {
    try {
        const titles = titleOriginals.readTitleOriginals(getItem(TITLE_ORIGINAL_KEY));
        if ((titles[metaId]?.lang ?? null) === lang) return;
        setItem(TITLE_ORIGINAL_KEY, titleOriginals.writeTitleOriginals(titleOriginals.withTitleOriginal(titles, metaId, lang, Date.now())));
    } catch (error) {
        console.error('titleOriginalAudio: the original language could not be remembered', error);
    }
};
