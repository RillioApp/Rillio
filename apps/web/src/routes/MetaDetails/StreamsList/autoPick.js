// Copyright (C) 2017-2026 Smart code 203358507

// When to play the recommended stream on its own (picking an episode plays it
// directly; the streams list is one click away). Addons answer one by one, so
// the recommendation (streamQuality.recommendStream, the one ranking) can
// still change while the list fills in. This decides when it is safe to stop
// waiting. Pure, with the clock passed in (jest-covered in
// tests/autoPick.spec.js); useAutoPick in CuratedStreams drives it.

// How long the best candidate must stay the same, while other addons are
// still loading, before it is played. The addons a viewer installs for
// streams typically answer within a second or two of each other; a
// recommendation that held for this long while the rest stayed silent is
// waiting on a slow addon, which is unlikely to change it. Chosen, not
// measured: shorter risks playing a stream a moment before a better one
// lands, longer is dead air on a click that should feel instant.
const AUTO_PICK_SETTLE_MS = 1500;

// The most time spent waiting once there is any candidate at all, however
// the recommendation moves: a hung or very slow addon must not hold playback
// hostage. Chosen, not measured (a few settle windows' worth); the viewer
// can always open the streams list instead.
const AUTO_PICK_MAX_WAIT_MS = 6000;

const IDLE = Object.freeze({ bestKey: null, bestSince: null, firstSeenAt: null });

/** Record the current best candidate (its key, or null when there is none). */
const observe = (state, { now, bestKey }) => {
    if (bestKey === state.bestKey) return state;
    return {
        bestKey,
        bestSince: bestKey === null ? null : now,
        firstSeenAt: state.firstSeenAt ?? (bestKey === null ? null : now),
    };
};

/**
 * What to do now: { verdict: 'pick' } plays the best candidate; 'fallback'
 * opens the streams list (every addon answered and nothing can be played);
 * 'wait' carries `recheckAt` (when the verdict can next change by time alone,
 * null when only a new answer can change it).
 */
const decide = (state, { now, loadingAddons }) => {
    if (loadingAddons === 0) {
        return state.bestKey !== null ? { verdict: 'pick' } : { verdict: 'fallback' };
    }
    if (state.bestKey === null) {
        return { verdict: 'wait', recheckAt: null };
    }
    const settledAt = state.bestSince + AUTO_PICK_SETTLE_MS;
    const deadline = state.firstSeenAt + AUTO_PICK_MAX_WAIT_MS;
    if (now >= settledAt || now >= deadline) {
        return { verdict: 'pick' };
    }
    return { verdict: 'wait', recheckAt: Math.min(settledAt, deadline) };
};

/**
 * The pick request for the streams route, or null when no pick may happen:
 * the route must ask for auto-play AND the core's model must already be on
 * the route's video. Until the model has taken the route's load its streams
 * are the previous episode's (or none), and picking from them would play the
 * wrong episode. One request per navigation (`locationKey`): picking the same
 * episode again is a new request.
 */
const pickRequestKey = ({ autoPlay, routeVideoId, modelVideoId, locationKey }) => (
    autoPlay && typeof routeVideoId === 'string' && routeVideoId === modelVideoId ?
        `${routeVideoId}@${locationKey}`
        :
        null
);

const SESSION = Object.freeze({ forRequest: null, state: IDLE, finished: false });

/**
 * One step of an auto-pick session (CuratedStreams useAutoPick runs it on
 * every change): `request` is { requestKey, loadingAddons } or null (off),
 * `bestKey` the current recommendation's key. A new or vanished request
 * starts over; a finished request does nothing more. Returns
 * { session, action: 'none' | 'wait' | 'pick' | 'fallback', recheckAt }.
 */
const step = (session, { request, bestKey, now }) => {
    const requestKey = request !== null ? request.requestKey : null;
    let next = session;
    if (requestKey !== session.forRequest) {
        next = { forRequest: requestKey, state: IDLE, finished: false };
    }
    if (request === null || next.finished) {
        return { session: next, action: 'none', recheckAt: null };
    }
    const state = observe(next.state, { now, bestKey });
    const verdict = decide(state, { now, loadingAddons: request.loadingAddons });
    if (verdict.verdict === 'wait') {
        return { session: { ...next, state }, action: 'wait', recheckAt: verdict.recheckAt };
    }
    return { session: { ...next, state, finished: true }, action: verdict.verdict, recheckAt: null };
};

// The viewer's auto-pick preference (Settings, common/autoPickPrefs) and the
// streams preset it ranks with (streamQuality.recommendStream, the one
// comparator). 'quality' is what auto-pick always did (Auto: the best tier the
// screen can show); 'speed' is the Speed preset (what starts soonest). The
// streams page opens on the same preset, so what it highlights is what an
// episode pick plays.
const AUTO_PICK_PREFERENCES = Object.freeze({ quality: 'auto', speed: 'speed' });
const DEFAULT_AUTO_PICK_PREFERENCE = 'quality';

const presetForPreference = (preference) => {
    if (!Object.prototype.hasOwnProperty.call(AUTO_PICK_PREFERENCES, preference)) {
        throw new Error(`autoPick: unknown preference ${JSON.stringify(preference)}`);
    }
    return AUTO_PICK_PREFERENCES[preference];
};

module.exports = {
    observe,
    decide,
    step,
    pickRequestKey,
    presetForPreference,
    AUTO_PICK_PREFERENCES,
    DEFAULT_AUTO_PICK_PREFERENCE,
    IDLE,
    SESSION,
    AUTO_PICK_SETTLE_MS,
    AUTO_PICK_MAX_WAIT_MS,
};
