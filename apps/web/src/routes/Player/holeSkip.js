// Copyright (C) 2017-2026 Smart code 203358507

/**
 * The player's notice when the shell skips a hole in a torrent: a part of
 * the file no connected peer has (crates/streaming-server/src/holes.rs). The
 * shell moves playback past the gap and sends `rillio-hole-skipped`
 * `{ skippedSeconds }`; the viewer reads "Skipped 0:04, no peer has this
 * part" for a few seconds.
 *
 * Pure, so the spec can pin what the viewer reads without a player.
 */

// How long the notice stays up. Long enough to read one short line twice
// while the picture comes back; it is information, not a question, so it
// leaves by itself.
const HOLE_NOTICE_MS = 4000;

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
 * The seconds a `rillio-hole-skipped` signal reports. Throws on anything
 * else: the shell is the only sender, so a malformed signal is a bug to
 * see, not a notice to guess at.
 */
const skippedSeconds = (payload) => {
    const seconds = payload && payload.skippedSeconds;
    if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds <= 0) {
        throw new Error(`rillio-hole-skipped: skippedSeconds must be a positive number, got ${JSON.stringify(payload)}`);
    }
    return seconds;
};

module.exports = { HOLE_NOTICE_MS, skippedLabel, skippedSeconds };
