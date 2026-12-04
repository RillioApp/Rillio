// Copyright (C) 2017-2025 Smart code 203358507

// The picker's side of colour probing, as pure rules (the hook that runs them
// is useStreamColours). Which stream to probe is streamQuality's
// probeCandidates; this decides WHEN, and when a result may move the tiles.

const { colourKey } = require('../../../common/colourKind');

// The next stream to probe, or null: the first candidate not asked about yet
// on this title, while the title's budget lasts. One at a time (the shell
// runs one probe; the next waits for its answer, which may change the
// candidates).
const nextProbe = (candidates, attempted, spent, limit) => {
    if (spent >= limit) return null;
    return candidates.find((entry) => !attempted.has(colourKey(entry.stream))) || null;
};

// The colours the tiles are drawn from. Answers arrive while the viewer is
// choosing; one that re-tiers a stream moves tiles, and a tile that moves
// under the pointer turns a click on one stream into a play of another. So
// while the pointer is over the streams, the drawn colours hold, and every
// answer that arrived meanwhile applies when it leaves.
const heldColours = (drawn, live, pointerOver) => (pointerOver ? drawn : live);

module.exports = { nextProbe, heldColours };
