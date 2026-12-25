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
 *   { kind: 'withdrawn' }                  it no longer stands (the piece came,
 *                                          a pause, a seek, another load)
 *   { kind: 'skipped', skippedSeconds }    the skip the viewer asked for plays
 *   { kind: 'failed' }                     it found no way past the gap;
 *                                          playback is back where it stalled
 * and a click sends one `rillio-hole-skip` with the offer's id. The shell
 * judges the offer again before it moves anything.
 *
 * Pure, so the spec can pin what the viewer sees without a player. The state
 * is null (no notice) or one of
 *   { kind: 'offer', id } | { kind: 'skipped', skippedSeconds } | { kind: 'failed' }.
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
    if (kind === 'withdrawn') {
        // Only an offer is withdrawn; the outcome of a skip stays its time.
        return state !== null && state.kind === 'offer' ? null : state;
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
const holeNoticeMs = (state) => state !== null && state.kind !== 'offer' ? HOLE_OUTCOME_MS : null;

/**
 * The notice's owner: one state, fed by the shell's signals and the viewer's
 * click. `send(method, id)` is the shell bridge's, `onChange(state)` is told
 * every new state, `onError` logs.
 */
const createHoleNotice = ({ send, onChange, onError }) => {
    let state = null;
    let timer = null;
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
        // Takes the offer that stands, once: the notice goes with the click,
        // so a second click finds nothing to take.
        onClick: () => {
            if (state === null || state.kind !== 'offer') return;
            const { id } = state;
            set(null);
            send(HOLE_SKIP_COMMAND, id);
        },
        dispose: () => clearTimeout(timer),
    };
};

module.exports = { HOLE_NOTICE_EVENT, HOLE_SKIP_COMMAND, HOLE_OUTCOME_MS, skippedLabel, createHoleNotice };
