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
// switched back to Japanese in the player), so on coming back to the page
// (the router keeps it mounted under the player) the model is read again
// and its answer decides (`settle`). With the page the pick goes (`clear`).
//
// The page renders the same answer from its own model, a little before or
// after the store hears of it. So the answer replaces the pick's language
// instead of ending the pick: whichever comes first, the page says the new
// value, never the old one in between.
//
// A pick made while the model is being read is newer than what the read
// brings: it stands whatever that is, then counts from it.
//
// Plain CommonJS (jest requires it directly: tests/streamAudio.spec.js).

const createSeriesAudioPicks = () => {
    let picked = null;
    let picks = 0;
    // Model reads (settle): how many were asked, how many are under way, and
    // the latest asked of those answered since none was: { asked, model }.
    let asks = 0;
    let reading = 0;
    let latest = null;
    const listeners = new Set();
    const set = (next) => {
        if (next === picked) return;
        picked = next;
        listeners.forEach((listener) => listener());
    };
    return {
        // `from`: the model's value when the pick was made; `open` while a
        // read may still bring another one.
        pick: (metaId, from, lang) => set({ id: ++picks, metaId, from: [from], lang, open: reading > 0 }),
        clear: () => set(null),
        // Reads the model again: `read` answers { metaId, lang }, the title
        // the model holds and its language, or null when it holds none.
        // Of overlapping reads the one asked last decides.
        settle: async (read) => {
            const before = picked === null ? null : picked.id;
            const asked = ++asks;
            if (reading === 0) latest = null;
            reading += 1;
            try {
                const model = await read();
                if (latest === null || latest.asked < asked) latest = { asked, model };
            } finally {
                reading -= 1;
                if (picked !== null && picked.open && reading === 0) {
                    // Made during the read: the page may still say the old
                    // value or already the new one.
                    const model = latest === null ? null : latest.model;
                    const from = model !== null && model.metaId === picked.metaId ? [...picked.from, model.lang] : picked.from;
                    set({ ...picked, from, open: false });
                }
            }
            if (picked === null || picked.id !== before) return;
            set(latest.model !== null && latest.model.metaId === picked.metaId ? { ...picked, lang: latest.model.lang } : null);
        },
        effective: (metaId, modelValue) => (picked !== null && picked.metaId === metaId && (picked.open || picked.from.includes(modelValue)) ? picked.lang : modelValue),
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
