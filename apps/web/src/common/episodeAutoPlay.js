// Copyright (C) 2017-2026 Smart code 203358507

// Picking an episode in the player plays it: the player's episode drawer and
// its next-episode fallback open the episode's streams route with this flag,
// and that route plays the recommended stream on its own (StreamsList /
// CuratedStreams useAutoPick) instead of waiting for a click. The plain
// streams route, without the flag, is what the details page's episode list,
// "Choose source" and the streams view's episode arrows open, so picking or
// stepping through episodes there shows the streams and plays nothing.

const AUTO_PLAY_PARAM = 'autoplay';

/** The streams deep link of an episode, asking it to play on its own. */
const autoPlayLink = (metaDetailsStreams) => {
    if (typeof metaDetailsStreams !== 'string' || metaDetailsStreams.length === 0) {
        throw new Error(`autoPlayLink: not a streams deep link: ${JSON.stringify(metaDetailsStreams)}`);
    }
    return `${metaDetailsStreams}${metaDetailsStreams.includes('?') ? '&' : '?'}${AUTO_PLAY_PARAM}=1`;
};

/** Whether a route's search params ask for auto-play. */
const wantsAutoPlay = (searchParams) => searchParams.get(AUTO_PLAY_PARAM) === '1';

// History-state flag: "the entry below this one is the title's details page".
// Set when an episode pick is PUSHED on the details page and carried across
// every replace that follows (auto-pick to the player, "Choose another
// source" back to the list, the list fallback), so the streams page's back
// button can step back to that entry instead of adding a second copy of it.
const BELOW_IS_DETAILS = 'belowIsDetails';

/** A navigation state that keeps the flag from `state` (a location.state), plus `extra`. */
const carryHistoryState = (state, extra = {}) => (
    state !== null && typeof state === 'object' && state[BELOW_IS_DETAILS] === true ?
        { ...extra, [BELOW_IS_DETAILS]: true }
        :
        { ...extra }
);

/** Whether the history entry under the current one is the details page. */
const belowIsDetails = (state) => state !== null && typeof state === 'object' && state[BELOW_IS_DETAILS] === true;

module.exports = { AUTO_PLAY_PARAM, autoPlayLink, wantsAutoPlay, BELOW_IS_DETAILS, carryHistoryState, belowIsDetails };
