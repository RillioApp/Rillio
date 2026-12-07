// Copyright (C) 2017-2026 Smart code 203358507

// Runs `run` at once on a change after a quiet spell of `waitMs`, and in a
// stream of changes closer together than that (a drag) once more when the
// stream stops. useSubtitles lays the AI track out again for a new box on
// screen with it: a single change (a window snapped, fullscreen) shows no
// wrapped cue while it waits, and a drag is not laid out on every frame.

const settleTimer = (run, waitMs) => {
    let timer = null;
    let lastAt = -Infinity;
    const cancel = () => {
        if (timer !== null) clearTimeout(timer);
        timer = null;
    };
    const changed = () => {
        const now = Date.now();
        const quiet = now - lastAt >= waitMs;
        lastAt = now;
        cancel();
        if (quiet) {
            run();
            return;
        }
        timer = setTimeout(() => {
            timer = null;
            run();
        }, waitMs);
    };
    return { changed, cancel };
};

module.exports = { settleTimer };
