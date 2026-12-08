type VideoDeepLinks = {
    metaDetailsStreams: string,
    player: string | null,
    externalPlayer: ExternalPlayerLinks | null,
};

type Video = {
    id: string,
    title: string,
    overview: string | null,
    released: string | null,
    thumbnail: string | null,
    season?: number,
    episode?: number,
    streams: Stream[],
    trailerStreams: TrailerStream[],
    watched: boolean,
    progress: number,
    upcoming: boolean,
    deepLinks: VideoDeepLinks,
    scheduled: boolean,
    // MetaDetails only: the torrent this title was last played from, at or
    // before this video (core StreamsBucket.last_stream_item), the stream
    // ranking's continuity term for the episode list's Preload. Absent on the
    // player's videos; null when nothing was played or it was not a torrent.
    lastStreamInfoHash?: string | null,
};
