// Copyright (C) 2017-2026 Smart code 203358507

import { useCallback } from 'react';
import useProfile from 'rillio/common/useProfile';
import useToast from 'rillio/common/Toast/useToast';
import { notifyCacheChanged } from 'rillio/common/cacheEvents';
import { serverFetch } from 'rillio/common/serverFetch';

// Delete a download from the local cache: the Cached page's delete, shared
// with the episode lists' Remove from device so both behave the same. No
// confirmation (the Cached page asks none; the data can be downloaded
// again), the whole torrent goes (POST /cache/delete; streaming-server
// cache_api.rs), a refusal or failure is said in a toast, and anything
// watching the cache (the top-nav dot) re-reads either way. Resolves true
// when the server removed it; the caller undoes its optimistic hide on false.
const useCacheRemove = () => {
    const profile = useProfile();
    const toast = useToast();
    const serverUrl = profile.settings.streamingServerUrl;
    return useCallback((infoHash: string): Promise<boolean> => {
        if (typeof serverUrl !== 'string') {
            toast.show({ type: 'error', title: 'Could not delete this download', message: 'The streaming service is not configured.' });
            return Promise.resolve(false);
        }
        return serverFetch(new URL('cache/delete', serverUrl), {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ infoHash }),
        })
            .then((resp) => {
                if (!resp.ok) throw new Error(`cache/delete responded ${resp.status}`);
                return true;
            })
            .catch((error) => {
                console.error('useCacheRemove: cache/delete failed', error);
                toast.show({ type: 'error', title: 'Could not delete this download', message: 'The streaming service did not accept the change.' });
                return false;
            })
            .finally(() => notifyCacheChanged());
    }, [serverUrl, toast]);
};

export default useCacheRemove;
