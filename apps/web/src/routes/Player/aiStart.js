// Copyright (C) 2017-2026 Smart code 203358507

// Starting AI subtitles: pure parts of useSubtitles' start path.

// ONE START AT A TIME, THE LAST ONE WINS. The shell's start command awaits its
// GPU check before it retargets the engine, and Tauri runs commands
// concurrently, so two quick starts (pick AI, then "+" another track) could
// retarget in the wrong order: the shell transcribed A while the web waited
// for B, whose worker had been superseded with no final status, and the menu
// stayed on "loading". So a start is sent only once the one before it has been
// answered; a start overtaken by a newer one before it was sent is never sent,
// and the outcome of a start that was overtaken while in flight is not acted
// on ({ superseded: true }). Only the newest start's answer counts: accepted
// ({ superseded: false }) or refused (the promise rejects with the refusal).
const createStartQueue = (send) => {
    let busy = false;
    let pending = null;
    const runNext = () => {
        if (pending === null) {
            busy = false;
            return;
        }
        busy = true;
        const job = pending;
        pending = null;
        Promise.resolve()
            .then(() => send(job.args))
            .then(
                () => {
                    job.resolve({ superseded: pending !== null });
                },
                (error) => {
                    if (pending !== null) {
                        console.warn('subtitles: a start overtaken by a newer one was refused', error);
                        job.resolve({ superseded: true });
                    } else {
                        job.reject(error);
                    }
                },
            )
            .then(runNext);
    };
    const start = (args) => new Promise((resolve, reject) => {
        if (pending !== null) pending.resolve({ superseded: true });
        pending = { args, resolve, reject };
        if (!busy) runNext();
    });
    return { start };
};

// What a refused start gives back: the selection from before the AI pick
// (`from`), while the AI track is selected or its selection is still on the
// way (the current selection is still `from`). A selection the viewer made
// since is theirs: null, nothing is restored.
const selectionToRestore = ({ current, from, generatedId }) => {
    const same = (a, b) => a.embedded === b.embedded && a.extra === b.extra;
    if (current.extra === generatedId || same(current, from)) return from;
    return null;
};

// The series' remembered choice as the default track decision should read it:
// once this episode's AI start was refused (no model, no usable GPU), an AI
// choice reads as no choice, so the language default picks a track instead of
// leaving the episode with none.
const choiceForDefault = (choice, aiRefused) =>
    aiRefused && choice !== null && choice !== undefined && choice.kind === 'ai' ? null : choice;

module.exports = { createStartQueue, selectionToRestore, choiceForDefault };
