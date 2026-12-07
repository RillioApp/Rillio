// Copyright (C) 2017-2024 Smart code 203358507

import * as React from 'react';
import useProfile from 'rillio/common/useProfile';
import useToast from 'rillio/common/Toast/useToast';
import { notifyCacheChanged } from 'rillio/common/cacheEvents';
import { serverFetch } from 'rillio/common/serverFetch';

// "Download to cache": ask the local streaming server to fetch a torrent
// stream in the background and PIN it (the cache sweeper never evicts pinned
// torrents) - watch-later without having to stream it now. Returns a callback
// that accepts a stream-like object ({ infoHash, fileIdx?, fileMustInclude? }). It answers null
// when it could not act (not a torrent stream / no server), otherwise a
// promise of the file the server fetches, rejected with the reason when the
// request failed. `quiet` leaves the started/failed toasts to the caller (the
// next-episode preload words its own); the not-a-torrent toast always shows.
// (Not exported: this module is `export =`, which allows no other export.)
type CacheDownloadStarted = { fileIdx: number };

const useCacheDownload = () => {
    const profile = useProfile();
    const toast = useToast();
    return React.useCallback((stream: any, options: { quiet?: boolean } = {}): Promise<CacheDownloadStarted> | null => {
        const quiet = options.quiet === true;
        const serverUrl = profile.settings.streamingServerUrl;
        if (!stream || typeof stream.infoHash !== 'string' || typeof serverUrl !== 'string') {
            // FAIL LOUD. This used to return false in silence, so a caller handed an
            // undownloadable stream (or a missing server url) produced no request, no
            // cache entry and no explanation - indistinguishable from a dead button.
            console.error('cache/download: not a downloadable torrent stream', { stream, serverUrl });
            toast.show({
                type: 'error',
                title: 'Cannot download this stream',
                message: typeof serverUrl !== 'string' ?
                    'The streaming service is not configured.'
                    :
                    'This source is not a torrent.',
                timeout: 4000,
            });
            return null;
        }
        const body: { infoHash: string; fileIdx?: number; fileMustInclude?: string[] } = { infoHash: stream.infoHash };
        if (typeof stream.fileIdx === 'number') {
            body.fileIdx = stream.fileIdx;
        }
        // The player's `?f=`: a season-pack stream with no index names its
        // episode's file this way, and the server resolves it as a play does.
        if (Array.isArray(stream.fileMustInclude) && stream.fileMustInclude.length > 0) {
            body.fileMustInclude = stream.fileMustInclude.filter((pattern: unknown) => typeof pattern === 'string');
        }
        return serverFetch(new URL('cache/download', serverUrl), {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify(body),
        })
            .then(async (resp) => {
                if (!resp.ok) {
                    throw new Error(`cache/download responded ${resp.status}`);
                }
                const answer = await resp.json();
                if (typeof answer?.fileIdx !== 'number') {
                    throw new Error(`cache/download answered no fileIdx: ${JSON.stringify(answer)}`);
                }
                if (!quiet) {
                    toast.show({
                        type: 'success',
                        title: 'Downloading to cache',
                        message: 'Track progress on the Cache page.',
                        timeout: 4000,
                    });
                }
                // A new download is live: light the top-nav dot now rather than on
                // that hook's next lazy tick.
                notifyCacheChanged();
                return { fileIdx: answer.fileIdx };
            })
            .catch((error) => {
                console.error('cache/download failed', error);
                if (!quiet) {
                    toast.show({
                        type: 'error',
                        title: 'Download failed to start',
                        message: 'The streaming service is not reachable.',
                        timeout: 4000,
                    });
                }
                throw error;
            });
    }, [profile.settings.streamingServerUrl]);
};

export = useCacheDownload;
