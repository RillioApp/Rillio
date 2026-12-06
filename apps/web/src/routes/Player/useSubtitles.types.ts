// Copyright (C) 2017-2026 Smart code 203358507

// The types of useSubtitles. A module of their own (they lived in
// useSubtitles.d.ts, which the compiler never loaded: a .d.ts beside a .ts of
// the same name is skipped, so none of these resolved and `generate` was any).

import type { AiModelsRequest } from './AiModelsDialog/AiModelsDialog';

export type SubtitleTrack = {
    id: string,
    lang: string,
    label?: string | null,
    origin?: string,
    url?: string | null,
    fallbackUrl?: string | null,
    embedded?: boolean,
    local?: boolean,
    exclusive?: boolean,
    generated?: boolean,
    buffer?: ArrayBuffer,
};

export type SelectedSubtitleTrack = {
    id: string,
    embedded: boolean,
};

export type VideoSubtitleState = {
    stream: { url?: unknown } | null,
    time: number | null,
    subtitlesDelay: number | null,
    subtitlesTracks: SubtitleTrack[],
    selectedSubtitlesTrackId: string | null,
    subtitlesOffset: number | null,
    subtitlesSize: number | null,
    extraSubtitlesTracks: SubtitleTrack[],
    selectedExtraSubtitlesTrackId: string | null,
    extraSubtitlesOffset: number | null,
    extraSubtitlesDelay: number | null,
    extraSubtitlesSize: number | null,
};

export type VideoEvents = {
    on: (event: string, listener: (...args: any[]) => void) => void,
    off: (event: string, listener: (...args: any[]) => void) => void,
};

export type VideoController = {
    events: VideoEvents,
    state: VideoSubtitleState,
    addExtraSubtitlesTracks: (tracks: SubtitleTrack[]) => void,
    addLocalSubtitles: (filename: string, buffer: ArrayBuffer) => void,
    setGeneratedSubtitles: (text: string, lang: string | null, label: string) => void,
    setSubtitlesTrack: (id: string | null) => void,
    setExtraSubtitlesTrack: (id: string | null) => void,
    setSubtitlesDelay: (delay: number) => void,
    setSubtitlesSize: (size: number) => void,
    setSubtitlesOffset: (offset: number) => void,
    setSubtitlesTextColor: (color: string) => void,
    setSubtitlesBackgroundColor: (color: string) => void,
    setSubtitlesOutlineColor: (color: string) => void,
};

export type SubtitlesGenerateState = {
    supported: boolean,
    state: 'idle' | 'downloading' | 'loading' | 'running' | 'done' | 'error',
    // 0..1 while downloading the model.
    progress: number | null,
    detail: string | null,
};

export type UseSubtitlesArgs = {
    player: Player,
    video: VideoController,
    settings: Settings,
    streamStateChanged: (state: Partial<StreamState>) => void,
    menusOpen: boolean,
    closeMenus: () => void,
    closeSubtitlesMenu: () => void,
    toggleSubtitlesMenu: () => void,
    // While true (player chrome visible, no menu open), the applied offset is
    // lifted above the control bar; the user's intended offset is restored
    // when it turns false.
    liftOffset?: boolean,
};

export type SubtitlesMenuProps = {
    subtitlesLanguage: string | null,
    interfaceLanguage: string,
    subtitlesTracks: SubtitleTrack[],
    selectedSubtitlesTrackId: string | null,
    subtitlesOffset: number | null,
    subtitlesSize: number | null,
    extraSubtitlesTracks: SubtitleTrack[],
    selectedExtraSubtitlesTrackId: string | null,
    extraSubtitlesOffset: number | null,
    extraSubtitlesDelay: number | null,
    subtitlesDelay: number | null,
    extraSubtitlesSize: number | null,
    // Auto-sync availability for the menu button: outside the shell there is
    // no decoder (hidden); embedded tracks expose no cues (disabled).
    subtitlesAutoSync: 'unsupported' | 'unavailable' | 'ready' | 'running',
    onSubtitlesAutoSync: () => void,
    // AI subtitles (the shell's GPU recognizer): shell-only; the row shows the phase.
    subtitlesGenerate: SubtitlesGenerateState,
    onSubtitlesGenerateSelect: () => void,
    onSubtitlesTrackSelected: (track: SubtitleTrack | null) => void,
    onExtraSubtitlesTrackSelected: (track: SubtitleTrack | null) => void,
    onSubtitlesOffsetChanged: (offset: number) => void,
    onSubtitlesSizeChanged: (size: number) => void,
    onExtraSubtitlesOffsetChanged: (offset: number) => void,
    onExtraSubtitlesDelayChanged: (delay: number) => void,
    onExtraSubtitlesSizeChanged: (size: number) => void,
};

export type UseSubtitlesResult = {
    streamSubtitles: SubtitleTrack[],
    allSubtitleTracks: SubtitleTrack[],
    extraSubtitleTracks: SubtitleTrack[],
    selectedExtraSubtitleTrackId: string | null,
    subtitlesMenuProps: SubtitlesMenuProps,
    // AI subtitles' model download: asked before anything is fetched.
    subtitlesModelDialog: {
        request: AiModelsRequest | null,
        onDownload: () => void,
        onCancel: () => void,
    },
};
