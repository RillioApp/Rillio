// Copyright (C) 2017-2026 Smart code 203358507

// Where the subtitles sit (an offset in % of the player's height, from the
// bottom) against the player's controls. The viewer sets their own offset
// (the Position control); the controls take the bottom of the picture while
// they are up, and the line must never sit under them.
//
// - controls faded: the viewer's offset, as set.
// - controls up: lifted clear of them; an offset already above them stays.
// - controls up with the subtitles menu open: the viewer's offset measured
//   from the TOP of the controls, so every step of the Position control moves
//   the line (max() would swallow every step below the lift) and the line
//   never sits under the bar. The lift used to be switched off here so the
//   control showed the applied value; the line then sat on the seek bar.
//   The control shows the viewer's own offset instead (useSubtitles).

/**
 * The offset to apply.
 * @param {number} base the viewer's own offset
 * @param {number} lift the controls' clearance, in the same units
 * @param {'hidden' | 'shown' | 'editing'} chrome the controls faded out, up,
 *   or up with the subtitles menu open (the Position control in hand)
 * @returns {number}
 */
const appliedSubtitlesOffset = (base, lift, chrome) => {
    switch (chrome) {
        case 'hidden': return base;
        case 'shown': return Math.min(100, Math.max(base, lift));
        case 'editing': return Math.min(100, base + lift);
        default: throw new Error(`appliedSubtitlesOffset: unknown chrome state ${String(chrome)}`);
    }
};

module.exports = { appliedSubtitlesOffset };
