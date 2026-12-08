// Copyright (C) 2017-2026 Smart code 203358507

// Where the player's prompt region (PromptStack) sits. Pure, so the rule is
// jest-covered (tests/promptPlacement.spec.js).
//
//  - 'corner': its place, bottom-right above the control bar.
//  - 'hidden': a corner menu (options, subtitles, audio, speed, statistics)
//    sits in that same corner, so the region steps aside (hidden, inert, the
//    toast countdowns wait) instead of overlapping it. That is why it hid at
//    all (da43895).
//  - 'besideDrawer': the episode drawer covers the right side of the window,
//    full height, so the region moves left of it and stays live. The drawer's
//    own actions (Preload, Remove from device, Media details) answer with
//    toasts, and the answer has to show while the drawer is open.
// When the window is too narrow for a column beside the drawer there is no
// free place left, and the region steps aside as it does for a corner menu.

const promptPlacement = ({ cornerMenuOpen, drawerOpen, roomBesideDrawer }) => {
    [['cornerMenuOpen', cornerMenuOpen], ['drawerOpen', drawerOpen], ['roomBesideDrawer', roomBesideDrawer]].forEach(([name, value]) => {
        if (typeof value !== 'boolean') {
            throw new Error(`promptPlacement: ${name} must be a boolean, got ${String(value)}`);
        }
    });
    if (cornerMenuOpen) return 'hidden';
    if (drawerOpen) return roomBesideDrawer ? 'besideDrawer' : 'hidden';
    return 'corner';
};

// The narrowest window with room for the column beside the drawer: the
// drawer (--player-drawer-width), the column's 2rem gap to it, one toast card
// (22rem, ToastCard) and the column's 4rem inset from the left edge (the same
// inset it keeps on the right in its corner). Chromium evaluates calc() in a
// media query, so the drawer width stays the stylesheet's one value.
const roomBesideDrawerQuery = (drawerWidth) => {
    if (typeof drawerWidth !== 'string' || drawerWidth.trim().length === 0) {
        throw new Error('roomBesideDrawerQuery: --player-drawer-width is not set on the document (tailwind.css)');
    }
    return `(min-width: calc(${drawerWidth.trim()} + 2rem + 22rem + 4rem))`;
};

// The prompt region's element (PromptStack's column).
const PROMPT_REGION_SELECTOR = '[data-prompt-stack]';

// Whether a press leaves the open drawer open: a press on a prompt beside the
// drawer is about what was done in it (a drawer action's toast, or a prompt
// the viewer answers without leaving the list). Judged by where the press
// landed in the DOM: the player's own prompts render through React portals,
// so React's tree (where the column's handlers would see them) does not hold
// them, but the DOM does, inside the column.
const pressKeepsDrawer = (target) => {
    return target !== null && typeof target === 'object' && typeof target.closest === 'function' &&
        target.closest(PROMPT_REGION_SELECTOR) !== null;
};

module.exports = { promptPlacement, roomBesideDrawerQuery, pressKeepsDrawer, PROMPT_REGION_SELECTOR };
