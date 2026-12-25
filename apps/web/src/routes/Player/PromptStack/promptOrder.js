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
// Inside one urgency the order never depends on arrival for the player's own
// prompts: each has a fixed place (PROMPT_SLOTS), so one showing up never
// moves another past it. Toasts sit beyond the fixed prompts of their urgency,
// oldest first, the newest closest to the corner.

const URGENCY_RANK = Object.freeze({ timeBound: 0, offer: 1, info: 2 });

// The player's own prompts: their urgency and their fixed place inside it,
// 0 = closest to the controls. Skip intro is the shortest-lived and the
// smallest, so it sits right on the controls; up next above it. The hole
// notice (playback stuck at a part no peer has) goes the moment it no longer
// holds; it sits above both, so it moves neither.
const PROMPT_SLOTS = Object.freeze({
    'skip': Object.freeze({ urgency: 'timeBound', place: 0 }),
    'up-next': Object.freeze({ urgency: 'timeBound', place: 1 }),
    'hole': Object.freeze({ urgency: 'timeBound', place: 2 }),
    'preload': Object.freeze({ urgency: 'offer', place: 0 }),
});

const rankOf = (urgency) => {
    const rank = URGENCY_RANK[urgency];
    if (rank === undefined) {
        throw new Error(`promptOrder: unknown urgency ${JSON.stringify(urgency)}`);
    }
    return rank;
};

const slotOf = (key) => {
    const slot = PROMPT_SLOTS[key];
    if (slot === undefined) {
        throw new Error(`promptOrder: unknown prompt ${JSON.stringify(key)} (add it to PROMPT_SLOTS)`);
    }
    return slot;
};

// The place of an item, as a tuple compared left to right, larger = farther
// from the corner: [urgency rank, toast (1) or fixed prompt (0), place].
// A fixed prompt's place is its PROMPT_SLOTS place; a toast's is its arrival,
// reversed (an older toast is farther).
const placeOf = (item) => {
    if (item.isToast === true) {
        return [rankOf(item.urgency), 1, -item.seq];
    }
    const slot = slotOf(item.key);
    return [rankOf(slot.urgency), 0, slot.place];
};

// items: fixed prompts { key } (a PROMPT_SLOTS key) and toasts
// { key, isToast: true, urgency, seq } where seq grows with every arrival.
// Returns them in DOM order for a bottom-anchored column: farthest from the
// corner first, closest to the corner last.
const orderPrompts = (items) => {
    return items
        .map((item) => ({ item, place: placeOf(item) }))
        .sort((a, b) => {
            for (let i = 0; i < a.place.length; i += 1) {
                if (a.place[i] !== b.place[i]) return b.place[i] - a.place[i];
            }
            return 0;
        })
        .map(({ item }) => item);
};

// A toast's urgency follows from what it carries: one with a button to press
// is an offer, otherwise it is there to be read.
const toastUrgency = (item) => {
    return item.action !== undefined || typeof item.onSelect === 'function' ? 'offer' : 'info';
};

// When the column does not fit above the control bar, which item leaves:
// the oldest informational toast, else the oldest offer toast, never one of
// the player's own prompts (they have their own lifetimes). `ordered` is
// orderPrompts' output; returns an item of it, or null.
const toastToDrop = (ordered) => {
    const toasts = ordered.filter((item) => item.isToast === true);
    const oldest = (urgency) => toasts
        .filter((item) => item.urgency === urgency)
        .reduce((best, item) => (best === null || item.seq < best.seq ? item : best), null);
    return oldest('info') ?? oldest('offer') ?? null;
};

module.exports = { URGENCY_RANK, PROMPT_SLOTS, orderPrompts, toastUrgency, toastToDrop };
