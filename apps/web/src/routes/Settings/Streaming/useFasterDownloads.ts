import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useToast } from 'rillio/common';
import { serverFetch } from 'rillio/common/serverFetch';

// The "accept incoming connections" toggle and what it is doing right now,
// from GET/POST /torrent-settings. That endpoint only exists on our embedded
// Rust server, so a failed fetch (external server, or a browser with no
// server) hides the control. A change applies at once: the server opens or
// closes the port and answers with the new state.

export type IncomingState = 'open' | 'waiting' | 'off' | 'proxy' | 'failed';
export type UpnpState = 'off' | 'searching' | 'mapped' | 'no-router' | 'refused';

export type Incoming = {
    state: IncomingState,
    port: number | null,
    upnp: UpnpState,
    upnpDetail: string | null,
    peersConnected: number,
    error: string | null,
};

type TorrentSettingsView = {
    listenEnabled: boolean,
    incoming: Incoming,
};

// How often this page refreshes the status it shows while it is open: the
// page's own cadence, not a copy of any server timer (the server changes the
// state when a stream opens or a play starts, and on its own rechecks).
// A toggle does not wait for it: the POST answers with the new state.
const STATUS_POLL_MS = 5000;

const normalizeBase = (url?: string | null): string | null =>
    typeof url === 'string' && url.length > 0 ? url.replace(/\/+$/, '') : null;

const isView = (body: unknown): body is TorrentSettingsView =>
    typeof body === 'object' && body !== null &&
    typeof (body as TorrentSettingsView).listenEnabled === 'boolean' &&
    typeof (body as TorrentSettingsView).incoming === 'object' && (body as TorrentSettingsView).incoming !== null;

const useFasterDownloads = (streamingServerUrl?: string | null) => {
    const { t } = useTranslation();
    const toast = useToast();
    const [available, setAvailable] = useState(false);
    const [enabled, setEnabled] = useState(true);
    const [incoming, setIncoming] = useState<Incoming | null>(null);

    const base = normalizeBase(streamingServerUrl);

    const apply = useCallback((body: unknown) => {
        if (!isView(body)) throw new Error('unexpected /torrent-settings answer');
        setEnabled(body.listenEnabled);
        setIncoming(body.incoming);
    }, []);

    useEffect(() => {
        let cancelled = false;
        if (!base) {
            setAvailable(false);
            return;
        }
        const load = () => serverFetch(`${base}/torrent-settings`)
            .then((res) => (res.ok ? res.json() : Promise.reject(new Error(String(res.status)))))
            .then((body) => {
                if (cancelled) return;
                apply(body);
                setAvailable(true);
            })
            .catch((error) => {
                if (cancelled) return;
                console.error('torrent-settings: failed to load', error);
                setAvailable(false);
            });
        load();
        const timer = setInterval(load, STATUS_POLL_MS);
        return () => {
            cancelled = true;
            clearInterval(timer);
        };
    }, [base, apply]);

    const toggle = useCallback(() => {
        if (!base) return;
        const next = !enabled;
        setEnabled(next); // optimistic; reverted on failure below
        serverFetch(`${base}/torrent-settings`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ listenEnabled: next }),
        })
            .then((res) => (res.ok ? res.json() : Promise.reject(new Error(String(res.status)))))
            .then(apply)
            .catch((error) => {
                console.error('torrent-settings: failed to save', error);
                setEnabled(!next);
                toast.show({
                    type: 'error',
                    title: t('SETTINGS_INCOMING_SAVE_FAILED'),
                    timeout: 3000,
                });
            });
    }, [base, enabled, apply, t]);

    return { available, enabled, incoming, toggle };
};

export default useFasterDownloads;
