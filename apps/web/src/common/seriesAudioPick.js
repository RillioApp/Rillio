// Copyright (C) 2017-2026 Smart code 203358507

// A language picked on the streams page for a title, until the meta
// details model brings it: the core records the pick
// (SetSeriesAudioLanguage) but does not re-serialize the meta details model
// on a streams change, so the page would go on reading the old language.
// ONE store for the page, so the streams ranking (CuratedStreams) and the
// episode list's Preload (VideosList) rank for the same language.
//
// A pick stands for its title while the model still says what it said
// when the pick was made (`from`); a model that brings any other value
// (the page reloaded after the core stored the pick) is newer, and wins.
// The same value can be newer too (jpn remembered, English picked here,
// switched back to Japanese in the player), so a pick also ends when the
// model has been read again (`settle`, on coming back to the page: the
// router keeps it mounted under the player) and with the page (`clear`).
//
// Plain CommonJS (jest requires it directly: tests/streamAudio.spec.js).

const createSeriesAudioPicks = () => {
    let picked = null;
    const listeners = new Set();
    const set = (next) => {
        if (next === picked) return;
        picked = next;
        listeners.forEach((listener) => listener());
    };
    return {
        // `from`: the model's value when the pick was made.
        pick: (metaId, from, lang) => set({ metaId, from, lang }),
        clear: () => set(null),
        // Reads the model (`read`), then drops the pick it now holds; one
        // made during the read is newer than it and stays.
        settle: async (read) => {
            const before = picked;
            if (before === null) return;
            await read();
            if (picked === before) set(null);
        },
        effective: (metaId, modelValue) => (picked !== null && picked.metaId === metaId && picked.from === modelValue ? picked.lang : modelValue),
        subscribe: (listener) => {
            listeners.add(listener);
            return () => { listeners.delete(listener); };
        },
        snapshot: () => picked,
    };
};

// The app's one store.
const seriesAudioPicks = createSeriesAudioPicks();

module.exports = { createSeriesAudioPicks, seriesAudioPicks };
