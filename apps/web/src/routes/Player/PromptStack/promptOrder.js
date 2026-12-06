// Copyright (C) 2017-2026 Smart code 203358507

// Where each prompt sits in the player's prompt region (PromptStack). Pure,
// so the order is jest-covered (tests/promptOrder.spec.js).
//
// The region is a column anchored at the bottom-right corner, just above the
// control bar. Urgency decides the distance from the corner:
//   - 'timeBound': gone when its moment passes (skip intro, up next), so it
//     sits closest to the controls, where the eye and the pointer already are.
//   - 'offer': something to accept or decline with no deadline (preload).
//   - 'info': something to read (a toast without an action).
// Within one urgency the newest is closest to the corner.

const URGENCY_RANK = Object.freeze({ timeBound: 0, offer: 1, info: 2 });

const rankOf = (urgency) => {
    const rank = URGENCY_RANK[urgency];
    if (rank === undefined) {
        throw new Error(`promptOrder: unknown urgency ${JSON.stringify(urgency)}`);
    }
    return rank;
};

// items: [{ key, urgency, seq }] where seq grows with every registration.
// Returns them in DOM order for a bottom-anchored column: farthest from the
// corner first, closest to the corner last.
const orderPrompts = (items) => {
    return items
        .slice()
        .sort((a, b) => {
            const byRank = rankOf(b.urgency) - rankOf(a.urgency);
            if (byRank !== 0) return byRank;
            return a.seq - b.seq;
        });
};

// A toast's urgency follows from what it carries: one with a button to press
// is an offer, otherwise it is there to be read.
const toastUrgency = (item) => {
    return item.action !== undefined || typeof item.onSelect === 'function' ? 'offer' : 'info';
};

module.exports = { URGENCY_RANK, orderPrompts, toastUrgency };
