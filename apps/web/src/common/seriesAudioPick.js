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
//
// Plain CommonJS (jest requires it directly: tests/streamAudio.spec.js).

const createSeriesAudioPicks = () => {
    let picked = null;
    const listeners = new Set();
    return {
        // `from`: the model's value when the pick was made.
        pick: (metaId, from, lang) => {
            picked = { metaId, from, lang };
            listeners.forEach((listener) => listener());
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
