// Copyright (C) 2017-2026 Smart code 203358507

/**
 * The player's notice for a hole in a torrent: a part of the file no
 * connected peer has (crates/streaming-server/src/holes.rs). Playback is stuck
 * there, and nothing skips it but the viewer's click.
 *
 * The shell sends every change as `rillio-hole-notice` (shell.rs
 * `hole_notice`):
 *   { kind: 'offer', id }                  stuck at a hole: the notice with its
 *                                          button, for as long as it stands
 *   { kind: 'skipping' }                   the click moved the player; the
 *                                          outcome may take a minute and more
 *   { kind: 'withdrawn' }                  whatever stood, the offer or the
 *                                          skip under way, no longer does (the
 *                                          piece came, a pause, a seek,
 *                                          another load)
 *   { kind: 'skipped', skippedSeconds }    the skip the viewer asked for plays
 *   { kind: 'failed' }                     it found no way past the gap;
 *                                          playback is back where it stalled
 * and a click sends one `rillio-hole-skip` with the offer's id. The shell
 * judges the offer again before it moves anything, so the click shows the skip
 * under way at once and the shell ends it: withdrawn, when the offer no longer
 * held (and a new offer, if playback is still stuck).
 *
 * Pure, so the spec can pin what the viewer sees without a player. The state
 * is null (no notice) or one of
 *   { kind: 'offer', id } | { kind: 'skipping' }
 *   | { kind: 'skipped', skippedSeconds } | { kind: 'failed' }.
 */

const HOLE_NOTICE_EVENT = 'rillio-hole-notice';
const HOLE_SKIP_COMMAND = 'rillio-hole-skip';

// How long the outcome of a skip stays up. Long enough to read one short line
// twice while the picture comes back; it is information, not a question, so
// it leaves by itself.
const HOLE_OUTCOME_MS = 4000;

/**
 * The skipped span as the player's clock shows time: m:ss, or h:mm:ss past
 * an hour. Rounded to the nearest second, and at least 0:01: a skip
 * happened, so it never reads 0:00.
 */
const skippedLabel = (seconds) => {
    const whole = Math.max(1, Math.round(seconds));
    const h = Math.floor(whole / 3600);
    const m = Math.floor((whole % 3600) / 60);
    const s = whole % 60;
    const ss = String(s).padStart(2, '0');
    return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
};

/** Whether `state` is the outcome of a skip: over, and on its way out. */
const isOutcome = (state) => state.kind === 'skipped' || state.kind === 'failed';

/**
 * The state after a signal of the shell's. A malformed signal changes nothing
 * and is logged through `onError`: the shell is the only sender, so it is a
 * bug to see, but never one that takes the player down.
 */
const onHoleSignal = (state, payload, onError) => {
    const kind = payload !== null && typeof payload === 'object' ? payload.kind : undefined;
    if (kind === 'offer' && Number.isSafeInteger(payload.id)) {
        return { kind, id: payload.id };
    }
    if (kind === 'skipping') {
        // Already shown since the click: the same state, not a new one.
        return state !== null && state.kind === kind ? state : { kind };
    }
    if (kind === 'withdrawn') {
        // The outcome of a skip is not withdrawn; it stays its time.
        return state !== null && isOutcome(state) ? state : null;
    }
    if (kind === 'skipped' && Number.isFinite(payload.skippedSeconds) && payload.skippedSeconds > 0) {
        return { kind, skippedSeconds: payload.skippedSeconds };
    }
    if (kind === 'failed') {
        return { kind };
    }
    onError(`${HOLE_NOTICE_EVENT}: malformed signal ignored`, payload);
    return state;
};

/** How long `state` stays up by itself; null: until the shell says otherwise. */
const holeNoticeMs = (state) => state !== null && isOutcome(state) ? HOLE_OUTCOME_MS : null;

/**
 * The notice's owner: one state, fed by the shell's signals and the viewer's
 * click. `send(method, id)` is the shell bridge's: a promise of whether the
 * shell took it. `onChange(state)` is told every new state, `onError` logs.
 */
const createHoleNotice = ({ send, onChange, onError }) => {
    let state = null;
    let timer = null;
    let disposed = false;
    const set = (next) => {
        if (next === state) return;
        state = next;
        clearTimeout(timer);
        const ms = holeNoticeMs(state);
        timer = ms !== null ? setTimeout(() => set(null), ms) : null;
        onChange(state);
    };
    return {
        onSignal: (payload) => set(onHoleSignal(state, payload, onError)),
        // Takes the offer that stands, once: the skip is shown under way from
        // the click on, so a second click finds nothing to take. A click the
        // shell never got leaves its offer standing there: the button comes
        // back, unless the shell said something else meanwhile.
        onClick: () => {
            if (state === null || state.kind !== 'offer') return;
            const offer = state;
            const skipping = { kind: 'skipping' };
            set(skipping);
            const lost = (error) => {
                onError(`${HOLE_SKIP_COMMAND}: the click did not reach the shell`, error);
                if (!disposed && state === skipping) set(offer);
            };
            (async () => send(HOLE_SKIP_COMMAND, offer.id))().then((taken) => {
                if (!taken) lost('not taken; the shell bridge logged why');
            }, lost);
        },
        // Another stream loads (or none): what was said is about the last one.
        onNewStream: () => set(null),
        dispose: () => {
            disposed = true;
            clearTimeout(timer);
        },
    };
};

module.exports = { HOLE_NOTICE_EVENT, HOLE_SKIP_COMMAND, HOLE_OUTCOME_MS, skippedLabel, createHoleNotice };
