// Copyright (C) 2017-2026 Smart code 203358507

// The viewer's auto-pick preference: what an episode pick (and binge mode's
// next episode) plays on its own, "Best quality" or "Fastest start". Stored
// like the next-episode preload toggle (common/nextEpisodePreloadPrefs): per
// profile, via common/profileStorage, because the core settings schema is
// fixed in Rust (crates/core) and this is a web-only preference. What each
// value ranks with is autoPick.presetForPreference (jest-covered).
//
// Reads are guarded: storage can throw (disabled or full), and a broken
// preference store must not stop playback, so it reads as the default and
// says so in the console. A stored value this build does not know is said
// the same way, never silently taken as one it does.

import { getItem, setItem } from 'rillio/common/profileStorage';

const { AUTO_PICK_PREFERENCES, DEFAULT_AUTO_PICK_PREFERENCE } = require('rillio/routes/MetaDetails/StreamsList/autoPick') as {
    AUTO_PICK_PREFERENCES: Record<string, string>,
    DEFAULT_AUTO_PICK_PREFERENCE: AutoPickPreference,
};

export type AutoPickPreference = 'quality' | 'speed';

const PREFERENCE_KEY = 'rillio.autoPick.preference';

const isPreference = (value: unknown): value is AutoPickPreference =>
    typeof value === 'string' && Object.prototype.hasOwnProperty.call(AUTO_PICK_PREFERENCES, value);

export const getAutoPickPreference = (): AutoPickPreference => {
    let stored: string | null;
    try {
        stored = getItem(PREFERENCE_KEY);
    } catch (error) {
        console.error('autoPickPrefs: failed to read the preference, using the default', error);
        return DEFAULT_AUTO_PICK_PREFERENCE;
    }
    if (stored === null) return DEFAULT_AUTO_PICK_PREFERENCE;
    if (!isPreference(stored)) {
        console.error(`autoPickPrefs: unknown stored preference ${JSON.stringify(stored)}, using the default`);
        return DEFAULT_AUTO_PICK_PREFERENCE;
    }
    return stored;
};

// Whether it was saved. A failed save is logged here and must be shown to
// the viewer by the caller (Settings shows a toast and keeps the old value).
export const setAutoPickPreference = (preference: AutoPickPreference): boolean => {
    if (!isPreference(preference)) {
        throw new Error(`autoPickPrefs: not a preference: ${JSON.stringify(preference)}`);
    }
    try {
        setItem(PREFERENCE_KEY, preference);
        return true;
    } catch (error) {
        console.error('autoPickPrefs: failed to persist the preference', error);
        return false;
    }
};
