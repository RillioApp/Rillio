// Copyright (C) 2017-2026 Smart code 203358507

// The record a preload leaves on its torrent (which title and episode it is),
// written by the episode list's Preload and by the player's next-episode
// preload alike: read the cache listing just before, and write only when the
// torrent has no record of this title (episodePreload.episodeNeedsRecord; a
// season pack keeps the episode played from it).

import { saveCacheMeta, type CacheMeta } from 'rillio/common/cacheMetadata';
import { serverFetch } from 'rillio/common/serverFetch';

const { episodeNeedsRecord } = require('./episodePreload') as {
    episodeNeedsRecord: (entries: { infoHash: string, meta?: CacheMeta | null }[], infoHash: string, metaId: string) => boolean,
};

// Resolves true when it wrote the record, false when the torrent already had
// one of this title; rejects when the listing or the write failed.
const recordPreload = (serverUrl: string, infoHash: string, meta: CacheMeta): Promise<boolean> =>
    serverFetch(new URL('cache/list', serverUrl))
        .then((resp) => {
            if (!resp.ok) throw new Error(`cache/list responded ${resp.status}`);
            return resp.json() as Promise<{ infoHash: string, meta?: CacheMeta | null }[]>;
        })
        .then((entries) => (episodeNeedsRecord(entries, infoHash, meta.metaId) ?
            saveCacheMeta(serverUrl, infoHash, meta).then(() => true)
            :
            false));

export default recordPreload;
