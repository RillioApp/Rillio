import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useToast } from 'rillio/common';
import { serverFetch } from 'rillio/common/serverFetch';

// One switch of the streaming server's persisted torrent settings
// (GET/POST /torrent-settings, Rillio's embedded Rust server only). A failed
// fetch (an external server, or a browser with no server) hides the control.
// Each POST carries this one field; the server merges it over the others.

// Incoming connections have their own hook (useFasterDownloads): they carry a
// live status, not just a switch.
export type TorrentSettingField = 'probeColour';

export type TorrentSettingMessages = {
    on: string,
    off: string,
    // Shown under either title, e.g. when the change applies.
    note?: string,
    failed: string,
};

const normalizeBase = (url?: string | null): string | null =>
    typeof url === 'string' && url.length > 0 ? url.replace(/\/+$/, '') : null;

const useTorrentSetting = (streamingServerUrl: string | null | undefined, field: TorrentSettingField, messages: TorrentSettingMessages) => {
    const { t } = useTranslation();
    const toast = useToast();
    const [available, setAvailable] = useState(false);
    const [enabled, setEnabled] = useState(false);

    const base = normalizeBase(streamingServerUrl);

    useEffect(() => {
        let cancelled = false;
        if (!base) {
            setAvailable(false);
            return;
        }
        serverFetch(`${base}/torrent-settings`)
            .then((res) => (res.ok ? res.json() : Promise.reject(new Error(String(res.status)))))
            .then((body) => {
                if (cancelled) return;
                if (typeof body[field] !== 'boolean') {
                    // A server without this setting: no switch to show.
                    console.error(`torrent-settings has no ${field}`, body);
                    setAvailable(false);
                    return;
                }
                setEnabled(body[field]);
                setAvailable(true);
            })
            .catch(() => {
                if (!cancelled) setAvailable(false);
            });
        return () => {
            cancelled = true;
        };
    }, [base, field]);

    const toggle = useCallback(() => {
        if (!base) return;
        const next = !enabled;
        setEnabled(next); // optimistic; reverted on failure below
        serverFetch(`${base}/torrent-settings`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ [field]: next }),
        })
            .then((res) => {
                if (!res.ok) throw new Error(String(res.status));
                toast.show({
                    type: 'success',
                    title: t(next ? messages.on : messages.off),
                    message: messages.note ? t(messages.note) : undefined,
                    timeout: 6000,
                });
            })
            .catch(() => {
                setEnabled(!next);
                toast.show({
                    type: 'error',
                    title: t(messages.failed),
                    timeout: 3000,
                });
            });
    }, [base, enabled, field, messages, t]);

    return { available, enabled, toggle };
};

export default useTorrentSetting;
