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

// An audio track as the player reports it (ShellVideo: id `EMBEDDED_<aid>`).
export type AudioTrack = {
    id: string,
    lang: string,
    label?: string | null,
};

// An AI variant (aiVariants.js): the audio track `aid` its transcript is of,
// its language (null when the track carries none) and its position.
export type AiVariantRow = {
    aid: number,
    language: string | null,
    number: number,
};

// A variant's layout state (aiVariants.withLayoutResult): the short message
// of the error that holds its layout back (null once a layout succeeds) and
// how many malformed sentences its layout dropped.
export type AiVariantLayout = {
    error: string | null,
    dropped: number,
};

// A variant row as the menu shows it: the row plus its layout state.
export type AiVariantShown = AiVariantRow & { layout: AiVariantLayout };

export type VideoSubtitleState = {
    stream: { url?: unknown } | null,
    time: number | null,
    audioTracks: AudioTrack[],
    selectedAudioTrackId: string | null,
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
    // The box the AI track is laid out to: the width a line may take (px)
    // and the cue's CSS font (withHTMLSubtitles); null without a box.
    extraSubtitlesFit: { room: number, font: string } | null,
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
    setGeneratedSubtitles: (text: string, lang: string | null, label: string, fit: { room: number, font: string } | null) => void,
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
    // The player's controls: faded out, up, or up with the subtitles menu
    // open. The applied offset follows it (subtitleOffset.js): the viewer's
    // own offset when faded, clear of the controls otherwise.
    chrome: 'hidden' | 'shown' | 'editing',
};

export type SubtitlesMenuProps = {
    subtitlesLanguage: string | null,
    interfaceLanguage: string,
    subtitlesTracks: SubtitleTrack[],
    selectedSubtitlesTrackId: string | null,
    // The viewer's own offset (% from the bottom), never the applied one:
    // that one is lifted over the player's controls while they are up.
    subtitlesPosition: number | null,
    subtitlesSize: number | null,
    extraSubtitlesTracks: SubtitleTrack[],
    selectedExtraSubtitlesTrackId: string | null,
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
    // AI variants: one per audio track transcribed; the "+" picker offers
    // the rest. Picking one shows (and generates) its transcript; the audio
    // heard does not change.
    aiVariants: AiVariantShown[],
    aiAddableTracks: AiVariantRow[],
    selectedAiVariant: number | null,
    onAiVariantSelect: (aid: number) => void,
    onAiVariantAdd: (aid: number) => void,
    onSubtitlesTrackSelected: (track: SubtitleTrack | null) => void,
    onExtraSubtitlesTrackSelected: (track: SubtitleTrack | null) => void,
    onSubtitlesPositionChanged: (offset: number) => void,
    onSubtitlesSizeChanged: (size: number) => void,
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
