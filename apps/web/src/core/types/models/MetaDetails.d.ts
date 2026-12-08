type MetaItemMetaDetails = MetaItem & {
    inLibrary: boolean,
    watched: boolean,
    deepLinks: MetaItemDeepLinks,
    // The newest stream played in this title and the addon that listed it
    // (core StreamsBucket last_played_item); null when nothing was played.
    bingeAnchor: { videoId: string, stream: Stream, streamTransportUrl: string } | null,
};

type MetaDetails = {
    metaExtensions: {
        url: string,
        name: string,
        addon: Addon,
    }[],
    metaItem: {
        addon: Addon,
        content: Loadable<MetaItemMetaDetails>,
    } | null,
    libraryItem: LibraryItem | null,
    selected: {
        metaPath: ResourceRequestPath,
        streamPath: ResourceRequestPath,
    } | null,
    streams: {
        addon: Addon,
        content: Loadable<Stream[]>
    }[],
    title: string | null,
    ratingInfo: Loadable<RatingInfo> | null,
    // The stream this title was last played from, at or before the selected
    // video (core StreamsBucket.last_stream_item); its infoHash feeds the
    // stream ranking's continuity term.
    lastStream: Stream | null,
};
