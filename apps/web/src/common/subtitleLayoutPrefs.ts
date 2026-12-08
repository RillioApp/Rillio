// Copyright (C) 2017-2026 Smart code 203358507

// The viewer's AI subtitle layout: reading speed, line length, how many
// lines, whether sounds like "hmm" are shown, and whether lines in another
// language than the track's are (Settings > Player > Subtitles). Stored like the auto-pick preference
// (common/autoPickPrefs): per profile, via common/profileStorage, because the
// core settings schema is fixed in Rust (crates/core) and this is a web-only
// preference. What each value means, and which values exist, is the layout
// module's (routes/Player/subtitleLayout.js, jest-covered).
//
// Reads are guarded: storage can throw (disabled or full), and a broken
// preference store must not stop playback, so a setting reads as its default
// and says so in the console. A stored value this build does not know is
// said the same way, never silently taken as one it does.
//
// Live: the player lays the AI track out again when a setting changes
// (onSubtitleLayoutChange), so Settings, a modal over the playing video,
// changes what is on screen at once.

import { getItem, setItem } from 'rillio/common/profileStorage';

const { READING_SPEEDS, LINE_LENGTH, LINE_COUNTS, OTHER_LANGUAGES, DEFAULT_LAYOUT } = require('rillio/routes/Player/subtitleLayout') as {
    READING_SPEEDS: Record<string, number>,
    LINE_LENGTH: { min: number, max: number },
    LINE_COUNTS: number[],
    OTHER_LANGUAGES: OtherLanguages[],
    DEFAULT_LAYOUT: SubtitleLayout,
};

export type ReadingSpeed = 'slow' | 'standard' | 'fast';
export type OtherLanguages = 'show' | 'hide';
export type SubtitleLayout = { readingSpeed: ReadingSpeed, lineLength: number, lines: number, showFillers: boolean, otherLanguages: OtherLanguages };
type Name = keyof SubtitleLayout;

const KEYS: Record<Name, string> = {
    readingSpeed: 'rillio.subtitleLayout.readingSpeed',
    lineLength: 'rillio.subtitleLayout.lineLength',
    lines: 'rillio.subtitleLayout.lines',
    showFillers: 'rillio.subtitleLayout.showFillers',
    otherLanguages: 'rillio.subtitleLayout.otherLanguages',
};

/** Every key this module writes (Clear data removes them with the others). */
export const SUBTITLE_LAYOUT_KEYS = Object.values(KEYS);

// Each setting from its stored string, or null when the string is not one.
const PARSE: { [N in Name]: (stored: string) => SubtitleLayout[N] | null } = {
    readingSpeed: (stored) => (Object.prototype.hasOwnProperty.call(READING_SPEEDS, stored) ? stored as ReadingSpeed : null),
    lineLength: (stored) => {
        const value = Number(stored);
        return /^\d+$/.test(stored) && value >= LINE_LENGTH.min && value <= LINE_LENGTH.max ? value : null;
    },
    lines: (stored) => {
        const value = Number(stored);
        return /^\d+$/.test(stored) && LINE_COUNTS.includes(value) ? value : null;
    },
    showFillers: (stored) => (stored === 'true' ? true : stored === 'false' ? false : null),
    otherLanguages: (stored) => (OTHER_LANGUAGES.includes(stored as OtherLanguages) ? stored as OtherLanguages : null),
};

const read = <N extends Name>(name: N): SubtitleLayout[N] => {
    let stored: string | null;
    try {
        stored = getItem(KEYS[name]);
    } catch (error) {
        console.error(`subtitleLayoutPrefs: failed to read ${name}, using the default`, error);
        return DEFAULT_LAYOUT[name];
    }
    if (stored === null) return DEFAULT_LAYOUT[name];
    const value = PARSE[name](stored);
    if (value === null) {
        console.error(`subtitleLayoutPrefs: unknown stored ${name} ${JSON.stringify(stored)}, using the default`);
        return DEFAULT_LAYOUT[name];
    }
    return value;
};

export const getSubtitleLayout = (): SubtitleLayout => ({
    readingSpeed: read('readingSpeed'),
    lineLength: read('lineLength'),
    lines: read('lines'),
    showFillers: read('showFillers'),
    otherLanguages: read('otherLanguages'),
});

const listeners = new Set<(layout: SubtitleLayout) => void>();

/** Called with the whole layout after every saved change; returns the unsubscribe. */
export const onSubtitleLayoutChange = (listener: (layout: SubtitleLayout) => void): (() => void) => {
    listeners.add(listener);
    return () => {
        listeners.delete(listener);
    };
};

// Whether it was saved. A failed save is logged here and must be shown to
// the viewer by the caller (Settings shows a toast and keeps the old value).
export const setSubtitleLayout = <N extends Name>(name: N, value: SubtitleLayout[N]): boolean => {
    if (!Object.prototype.hasOwnProperty.call(KEYS, name) || PARSE[name](String(value)) === null) {
        throw new Error(`subtitleLayoutPrefs: not a ${String(name)}: ${JSON.stringify(value)}`);
    }
    try {
        setItem(KEYS[name], String(value));
    } catch (error) {
        console.error(`subtitleLayoutPrefs: failed to persist ${name}`, error);
        return false;
    }
    const layout = getSubtitleLayout();
    listeners.forEach((listener) => listener(layout));
    return true;
};
