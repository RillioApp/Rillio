type LibraryItemPlayer = Pick<LibraryItem, '_id'> & {
    state: Pick<LibraryItemState, 'timeOffset' | 'video_id'>,
};

type VideoPlayer = Video & {
    upcoming: boolean,
    watched: boolean,
    scheduled: boolean,
    deepLinks: VideoDeepLinks,
};

type MetaItemPlayer = MetaItemPreview & {
    videos: VideoPlayer[],
};

type SelectedStream = Stream & {
    deepLinks: StreamDeepLinks,
    subtitles?: Subtitle[],
};

type Subtitle = {
    id: string,
    lang: string,
    origin?: string,
    url?: string | null,
    fallbackUrl?: string | null,
    label?: string | null,
};

type SeriesInfo = {
    episode: number,
    season: number,
};

// The core's StreamItemState (crates/core types/streams/streams_item.rs);
// field names are the core's serde names (the language field was sent as
// `lang` before, which the core silently dropped).
type SubtitlesTrackState = {
    id: string,
    embedded: boolean,
    language?: string,
};

type AudioTrackState = {
    id: string,
    language?: string,
};

// The series-level subtitle choice (routes/Player/subtitleChoice.js). Typed
// loosely on purpose: it is read back through readChoice, which checks it.
type SubtitleChoiceState =
    | { kind: 'off' }
    | {
        kind: 'track',
        language: string | null,
        embedded: boolean,
        forced: boolean,
        hearingImpaired: boolean,
        titleWords: string[],
    };

type StreamState = {
    subtitleTrack?: SubtitlesTrackState | null,
    subtitleDelay?: number,
    subtitleSize?: number,
    subtitleOffset?: number,
    audioTrack?: AudioTrackState,
    playbackSpeed?: number,
    subtitleChoice?: SubtitleChoiceState | null,
    audioLanguage?: string | null,
};

type Player = {
    addon: Addon | null,
    libraryItem: LibraryItemPlayer | null,
    metaItem: Loadable<MetaItemPlayer> | null,
    nextVideo: VideoPlayer | null,
    selected: {
        stream: SelectedStream,
        metaRequest: ResourceRequest,
        streamRequest: ResourceRequest,
        subtitlesPath: ResourceRequestPath,
    } | null,
    seriesInfo: SeriesInfo | null,
    streamState: StreamState | null,
    subtitles: Subtitle[],
    title: string | null,
};
