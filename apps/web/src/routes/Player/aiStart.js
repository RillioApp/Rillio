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
//
// A STOP GOES THROUGH THE SAME LINE. Sent on its own it could reach the shell
// before a start in flight or waiting, which then landed after the viewer's
// Off (AI saved for the series over their last pick) or after they left the
// player (a worker transcribing the old file with nobody left to stop it).
// So a stop clears the waiting start (never sent), waits for the start in
// flight (whose outcome then counts as overtaken), and is sent next. A start
// made after the stop still goes out, after it. `stop()` settles with the
// stop's own answer.
const createStartQueue = (sendStart, sendStop) => {
    let busy = false;
    // In sending order: at most one stop, then at most one start.
    let pendingStop = null;
    let pendingStart = null;
    const overtaken = () => pendingStop !== null || pendingStart !== null;
    const runStart = (job) => Promise.resolve()
        .then(() => sendStart(job.args))
        .then(
            () => {
                job.resolve({ superseded: overtaken() });
            },
            (error) => {
                if (overtaken()) {
                    console.warn('subtitles: a start overtaken by a newer one was refused', error);
                    job.resolve({ superseded: true });
                } else {
                    job.reject(error);
                }
            },
        );
    const runStop = (job) => Promise.resolve()
        .then(() => sendStop())
        .then(job.resolve, job.reject);
    const runNext = () => {
        let run;
        if (pendingStop !== null) {
            const job = pendingStop;
            pendingStop = null;
            run = () => runStop(job);
        } else if (pendingStart !== null) {
            const job = pendingStart;
            pendingStart = null;
            run = () => runStart(job);
        } else {
            busy = false;
            return;
        }
        busy = true;
        run().then(runNext);
    };
    const start = (args) => new Promise((resolve, reject) => {
        if (pendingStart !== null) pendingStart.resolve({ superseded: true });
        pendingStart = { args, resolve, reject };
        if (!busy) runNext();
    });
    const stop = () => new Promise((resolve, reject) => {
        if (pendingStart !== null) pendingStart.resolve({ superseded: true });
        pendingStart = null;
        if (pendingStop !== null) {
            // One stop already waits: this one settles with it.
            const waiting = pendingStop;
            pendingStop = {
                resolve: (value) => { waiting.resolve(value); resolve(value); },
                reject: (error) => { waiting.reject(error); reject(error); },
            };
        } else {
            pendingStop = { resolve, reject };
        }
        if (!busy) runNext();
    });
    return { start, stop };
};

// Whether an ACCEPTED start may save AI for the series: only while AI is still
// the viewer's pick. The AI track is selected, or its selection is still on
// the way (the current selection is still `from`) AND the viewer made no
// explicit pick since the start (`picksSince`): picking Off again leaves the
// selection equal to `from` too, and that Off is their last word.
const aiStillChosen = ({ current, from, generatedId, picksSince }) => {
    if (picksSince > 0) return false;
    return current.extra === generatedId || (current.embedded === from.embedded && current.extra === from.extra);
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

module.exports = { createStartQueue, selectionToRestore, choiceForDefault, aiStillChosen };
