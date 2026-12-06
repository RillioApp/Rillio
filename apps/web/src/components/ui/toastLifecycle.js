// Copyright (C) 2017-2026 Smart code 203358507

// The parts of a toast's life that do not depend on who draws it: sonner (the
// app-wide toaster) or the player's prompt region (PromptStack). Pure, with
// time passed in, so it is jest-covered without clocks
// (tests/toastLifecycle.spec.js).

// onClose fires exactly once, however the toast goes (its action, auto-close,
// a dismiss or clear, a swipe), and once it has fired the action is dead. A
// closing toast can stay in the DOM, still clickable, for its exit
// animation; without this an action could run AFTER the close its caller
// acted on (the next-episode preload starts its download on close, and its
// action is Cancel).
const createCloseOnce = (onClose) => {
    let closed = false;
    return {
        isClosed: () => closed,
        close: () => {
            if (closed) return false;
            closed = true;
            onClose();
            return true;
        },
    };
};

// The auto-close countdown, pausable: the player pauses it while the pointer
// or focus is on the toast and while a menu hides the region, as sonner does
// on hover. durationMs Infinity never runs out.
const createCountdown = (durationMs, now) => {
    if (typeof durationMs !== 'number' || isNaN(durationMs) || durationMs < 0) {
        throw new Error(`toastLifecycle: bad duration ${durationMs}`);
    }
    let remaining = durationMs;
    let runningSince = now;
    const remainingAt = (at) => runningSince === null ? remaining : Math.max(0, remaining - (at - runningSince));
    return {
        paused: () => runningSince === null,
        remainingAt,
        pause: (at) => {
            if (runningSince === null) return;
            remaining = remainingAt(at);
            runningSince = null;
        },
        resume: (at) => {
            if (runningSince !== null) return;
            runningSince = at;
        },
    };
};

module.exports = { createCloseOnce, createCountdown };
