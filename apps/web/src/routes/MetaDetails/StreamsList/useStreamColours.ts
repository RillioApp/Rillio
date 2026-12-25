// Copyright (C) 2017-2025 Smart code 203358507

// What the colour store remembers for a title's torrent streams (measured
// while played, or probed), and, in the desktop shell with the viewer's
// "Check HDR before playing" on, the probes that fill in the unknown ones.
// The rules (which stream, when, and when a result may move tiles) are
// streamQuality.probeCandidates and colourProbing; this only runs them.

import React from 'react';
import { serverFetch } from 'rillio/common/serverFetch';

const { colourKey, streamTrackers } = require('rillio/common/colourKind') as {
    colourKey: (stream: any) => string | null,
    streamTrackers: (stream: any) => string[],
};
const { nextProbe } = require('./colourProbing') as {
    nextProbe: (candidates: any[], attempted: Set<string | null>, spent: number, limit: number) => any | null,
};
const { PROBES_PER_TITLE } = require('./streamQuality') as { PROBES_PER_TITLE: number };

const { readTorrentAudio } = require('rillio/common/streamAudio') as {
    readTorrentAudio: (body: unknown) => TorrentAudio,
};

// `facts.audio`: the file's audio tracks as read when it played (or by the
// stream info window, or a probe); common/streamAudio reads them.
export type ColourRecord = { kind: string, dvProfile?: number, source: string, at?: number, facts?: { audio?: { lang?: string | null }[] } };
export type Colours = Record<string, ColourRecord>;
// Per torrent (lowercase info hash), the audio language tags of every file
// of it the store has read (POST /colour/audio).
export type TorrentAudio = Record<string, (string | null)[][]>;

type ProbeAnswer = { outcome: string, record: ColourRecord | null, fetchedBytes: number | null, millis: number, reason: string | null };

export const keysOf = (streams: any[]): string[] =>
    [...new Set(streams.map(colourKey).filter((key): key is string => key !== null))];

// What the colour store remembers for these keys (POST /colour/lookup).
// Rejects with the server's reason; the caller judges by name meanwhile.
export const lookupColours = (serverUrl: string, keys: string[]): Promise<Colours> =>
    serverFetch(new URL('colour/lookup', serverUrl), {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ keys }),
    })
        .then((resp) => resp.json().then((body) => {
            if (!resp.ok) throw new Error(`colour/lookup responded ${resp.status}: ${body && body.error}`);
            return body as Colours;
        }));

// The store's records for these streams. A lookup that fails leaves every
// stream to its name (said in the console, never on screen).
export const useRememberedColours = (streams: any[], serverUrl: string | null | undefined) => {
    const [colours, setColours] = React.useState<Colours>({});
    // Keyed by content, not identity: the stream list is a fresh array on
    // every core update, the keys it holds rarely change.
    const keysId = React.useMemo(() => keysOf(streams).join(','), [streams]);
    React.useEffect(() => {
        const keys = keysId === '' ? [] : keysId.split(',');
        setColours({});
        if (!serverUrl || keys.length === 0) return undefined;
        let live = true;
        lookupColours(serverUrl, keys)
            .then((found) => { if (live) setColours((current) => ({ ...found, ...current })); })
            .catch((error) => console.error('colour: the remembered kinds could not be read; streams are judged by name', error));
        return () => { live = false; };
    }, [serverUrl, keysId]);
    const remember = React.useCallback((key: string, record: ColourRecord) => {
        setColours((current) => ({ ...current, [key]: record }));
    }, []);
    return { colours, remember };
};

export const infoHashesOf = (streams: any[]): string[] =>
    [...new Set(streams
        .map((stream) => (typeof stream?.infoHash === 'string' ? stream.infoHash.toLowerCase() : null))
        .filter((infoHash): infoHash is string => infoHash !== null))];

// The audio of every read file of these torrents (POST /colour/audio): one
// played episode of a season pack speaks for the pack. Rejects with the
// server's reason, or when the answer is not the expected shape.
export const lookupTorrentAudio = (serverUrl: string, infoHashes: string[]): Promise<TorrentAudio> =>
    serverFetch(new URL('colour/audio', serverUrl), {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ infoHashes }),
    })
        .then((resp) => resp.json().then((body) => {
            if (!resp.ok) throw new Error(`colour/audio responded ${resp.status}: ${body && body.error}`);
            return readTorrentAudio(body);
        }));

// What the store read of these streams' torrents. A lookup that fails
// leaves the ranking to the names (said in the console, never on screen).
export const useTorrentAudio = (streams: any[], serverUrl: string | null | undefined): TorrentAudio => {
    const [audio, setAudio] = React.useState<TorrentAudio>({});
    const hashesId = React.useMemo(() => infoHashesOf(streams).join(','), [streams]);
    React.useEffect(() => {
        const infoHashes = hashesId === '' ? [] : hashesId.split(',');
        setAudio({});
        if (!serverUrl || infoHashes.length === 0) return undefined;
        let live = true;
        lookupTorrentAudio(serverUrl, infoHashes)
            .then((found) => { if (live) setAudio(found); })
            .catch((error) => console.error('audio: what played files said could not be read; streams are judged by name', error));
        return () => { live = false; };
    }, [serverUrl, hashesId]);
    return audio;
};

// Whether the viewer turned probing on (the server's setting; the engine
// refuses a probe while it is off, so this only saves asking).
export const useProbingEnabled = (serverUrl: string | null | undefined, tauri: any) => {
    const [enabled, setEnabled] = React.useState(false);
    React.useEffect(() => {
        setEnabled(false);
        if (!serverUrl || !tauri) return undefined;
        let live = true;
        serverFetch(new URL('torrent-settings', serverUrl))
            .then((resp) => (resp.ok ? resp.json() : Promise.reject(new Error(`torrent-settings responded ${resp.status}`))))
            .then((body) => { if (live) setEnabled(body.probeColour === true); })
            .catch((error) => console.error('colour: the probe setting could not be read; not probing', error));
        return () => { live = false; };
    }, [serverUrl, tauri]);
    return enabled;
};

// Run the probes for one title, one at a time, within its budget. `title`
// names the title (a new one starts a new budget and cancels a running
// probe); `candidates` is probeCandidates over what is shown now.
export const useColourProbes = (
    { tauri, enabled, title, candidates, onAnswer }:
    { tauri: any, enabled: boolean, title: string, candidates: any[], onAnswer: (key: string, record: ColourRecord) => void },
) => {
    const attempted = React.useRef(new Set<string | null>());
    const spent = React.useRef(0);
    const running = React.useRef(false);
    const currentTitle = React.useRef(title);
    const [answered, setAnswered] = React.useState(0);

    React.useEffect(() => {
        currentTitle.current = title;
        attempted.current = new Set();
        spent.current = 0;
        return () => {
            if (running.current && tauri) {
                tauri.core.invoke('colour_probe_cancel').catch((error: unknown) => console.error('colour: cancelling the probe failed', error));
            }
        };
    }, [title, tauri]);

    React.useEffect(() => {
        if (!tauri || !enabled || running.current) return;
        const next = nextProbe(candidates, attempted.current, spent.current, PROBES_PER_TITLE);
        if (!next) return;
        const key = colourKey(next.stream) as string;
        const [infoHash, fileIdx] = key.split('/');
        attempted.current.add(key);
        spent.current += 1;
        running.current = true;
        const askedFor = title;
        tauri.core.invoke('colour_probe', { infoHash, fileIdx: Number(fileIdx), trackers: streamTrackers(next.stream) })
            .then((answer: ProbeAnswer) => {
                if (answer.record && currentTitle.current === askedFor) onAnswer(key, answer.record);
            })
            .catch((error: unknown) => console.error(`colour: probe of ${key} failed`, error))
            .finally(() => {
                running.current = false;
                setAnswered((n) => n + 1);
            });
    }, [tauri, enabled, title, candidates, answered, onAnswer]);
};
