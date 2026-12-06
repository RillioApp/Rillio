import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useToast } from 'rillio/common';
import { serverFetch } from 'rillio/common/serverFetch';

const { isTorrentSettingsView, postListenChoice } = require('./incoming');

// The "accept incoming connections" choice and what it is doing right now,
// from GET/POST /torrent-settings (logic in ./incoming.js). Used by the
// Settings page and by the player's slow-download screen. That endpoint only
// exists on our embedded Rust server, so a failed fetch (external server, or
// a browser with no server) makes it unavailable and hides the control. A
// change applies at once: the server opens or closes the port and answers
// with the new state.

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

export type TorrentSettingsView = {
    listenEnabled: boolean,
    incoming: Incoming,
};

// How often a page using this refreshes the status while it is active: the
// page's own cadence, not a copy of any server timer (the server changes the
// state when a stream opens or a play starts, and on its own rechecks).
// A choice does not wait for it: the POST answers with the new state.
const STATUS_POLL_MS = 5000;

const normalizeBase = (url?: string | null): string | null =>
    typeof url === 'string' && url.length > 0 ? url.replace(/\/+$/, '') : null;

// `active`: load and poll only while the caller shows it (the player's
// slow-download screen is up for a moment; Settings while it is open).
const useFasterDownloads = (streamingServerUrl?: string | null, active = true) => {
    const { t } = useTranslation();
    const toast = useToast();
    const [available, setAvailable] = useState(false);
    // null until the server answers: the default lives on the server only.
    const [enabled, setEnabled] = useState<boolean | null>(null);
    const [incoming, setIncoming] = useState<Incoming | null>(null);

    const base = normalizeBase(streamingServerUrl);

    const apply = useCallback((body: unknown) => {
        if (!isTorrentSettingsView(body)) throw new Error('unexpected /torrent-settings answer');
        const view = body as TorrentSettingsView;
        setEnabled(view.listenEnabled);
        setIncoming(view.incoming);
    }, []);

    useEffect(() => {
        let cancelled = false;
        if (!base || !active) {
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
    }, [base, active, apply]);

    // The user's choice, through the one write path. Resolves true once the
    // server has it (state updated from its answer), false if it failed
    // (reported, previous value kept).
    const choose = useCallback((next: boolean): Promise<boolean> => {
        if (!base) return Promise.resolve(false);
        const previous = enabled;
        setEnabled(next); // optimistic; reverted on failure below
        return postListenChoice(serverFetch, base, next)
            .then((view: TorrentSettingsView) => {
                apply(view);
                return true;
            })
            .catch((error: unknown) => {
                console.error('torrent-settings: failed to save', error);
                setEnabled(previous);
                toast.show({
                    type: 'error',
                    title: t('SETTINGS_INCOMING_SAVE_FAILED'),
                    timeout: 3000,
                });
                return false;
            });
    }, [base, enabled, apply, t]);

    const toggle = useCallback(() => {
        void choose(!enabled);
    }, [choose, enabled]);

    return { available, enabled, incoming, choose, toggle };
};

export default useFasterDownloads;
