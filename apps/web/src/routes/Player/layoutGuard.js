// Copyright (C) 2017-2026 Smart code 203358507

// Lays the AI track out inside React effects without letting a layout error
// unmount the player (review round 3). The layout and its canvas measure
// throw on purpose (subtitleLayout.js input checks, textMeasure.js font
// check): the error is handed to the caller to report loudly
// (console.error, and a toast the first time it is seen), and the track
// keeps its last good layout, or shows none if it never had one.

/** What was thrown, as a message: an Error's message, anything else as a string. */
const messageOf = (error) => (error instanceof Error ? error.message : String(error));

const createLayoutGuard = () => {
    // Per AI variant: its last good layout.
    const lastGood = new Map();
    // Errors already toasted (a growing track lays out on every batch).
    const reported = new Set();
    return {
        /**
         * @param {unknown} track the track's key (its AI variant)
         * @param {() => T} run lays the track out
         * @returns {{ shown: T | null, error: Error | null, firstReport: boolean }}
         */
        lay(track, run) {
            try {
                const shown = run();
                lastGood.set(track, shown);
                return { shown, error: null, firstReport: false };
            } catch (error) {
                const key = messageOf(error);
                const firstReport = !reported.has(key);
                reported.add(key);
                return { shown: lastGood.has(track) ? lastGood.get(track) : null, error, firstReport };
            }
        },
        /** A new stream: no layout and no error carries over. */
        reset() {
            lastGood.clear();
            reported.clear();
        },
    };
};

module.exports = { createLayoutGuard, messageOf };
