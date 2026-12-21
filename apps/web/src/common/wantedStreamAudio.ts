// Copyright (C) 2017-2026 Smart code 203358507

// The audio the stream ranking wants (common/streamAudio wantedAudio): the
// title's remembered audio language (core series_choices), else the Audio
// language setting, which may be "original". Shared by the streams page
// (CuratedStreams), the episode list's Preload and the player's side drawer,
// so all three rank for the same audio. The subtitles language is the
// player's alone (its default subtitle track), no longer the ranking's.

import * as languages from './languages';

export type AudioWant = { lang: string | null, original: boolean };
export type AudioContext = AudioWant & { titleName: string | null, anime: boolean, torrentAudio: Record<string, (string | null)[][]> };

const streamAudio = require('./streamAudio') as {
    ORIGINAL: string,
    UNDETERMINED: string,
    wantedAudio: (input: { seriesAudioLanguage: string | null, audioLanguage: string | null }) => AudioWant,
    audioContext: (input: { want: AudioWant, metaId?: string | null, titleName?: string | null, streams?: any[], torrentAudio?: Record<string, (string | null)[][]> }) => AudioContext,
    shownAudio: (audio: any) => { langs: string[], source: 'file' | 'torrent' | 'name' } | null,
    playerAudioLanguages: (input: { seriesAudioLanguage: string | null, audioLanguage: string | null, metaId: string | null, stream: any }) => string[],
};

export const { ORIGINAL, UNDETERMINED, wantedAudio, audioContext, shownAudio, playerAudioLanguages } = streamAudio;

// ISO 639-2 code for the app's interface language ('en-US' -> 'eng').
export const interfaceLangCode = (interfaceLanguage: string) =>
    languages.toCode((interfaceLanguage || 'en').split('-')[0]);

// The subtitles language the player defaults to until the viewer sets one.
export const defaultSubtitlesLanguage = (settings: { subtitlesLanguage?: string | null, interfaceLanguage: string }) =>
    languages.toCode(settings.subtitlesLanguage || interfaceLangCode(settings.interfaceLanguage));

export const wantedStreamAudio = (settings: { audioLanguage?: string | null }, seriesAudioLanguage: string | null) =>
    wantedAudio({ seriesAudioLanguage, audioLanguage: settings.audioLanguage ?? null });
