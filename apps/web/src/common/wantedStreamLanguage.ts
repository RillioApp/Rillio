// Copyright (C) 2017-2026 Smart code 203358507

// The language the stream ranking wants (streamQuality's `lang`): the core
// subtitles-language setting, one source of truth with the player's default
// subtitle track, defaulting to the interface language until the viewer picks
// one. Shared by the streams page (CuratedStreams) and the episode list's
// Preload, so both rank for the same language.

import * as languages from './languages';

// ISO 639-2 code for the app's interface language ('en-US' -> 'eng').
export const interfaceLangCode = (interfaceLanguage: string) =>
    languages.toCode((interfaceLanguage || 'en').split('-')[0]);

export const wantedStreamLanguage = (settings: { subtitlesLanguage?: string | null, interfaceLanguage: string }) =>
    languages.toCode(settings.subtitlesLanguage || interfaceLangCode(settings.interfaceLanguage));
