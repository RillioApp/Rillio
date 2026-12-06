// Copyright (C) 2017-2026 Smart code 203358507

// Picking an episode plays it: every episode entry point (the episode list on
// the details page and in the player's drawer, the streams view's episode
// arrows, the player's next-episode fallback) opens the episode's streams
// route with this flag, and that route plays the recommended stream on its
// own (StreamsList / CuratedStreams useAutoPick) instead of waiting for a
// click. The plain streams route, without the flag, is the "Choose source"
// path and behaves exactly as before.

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

module.exports = { AUTO_PLAY_PARAM, autoPlayLink, wantsAutoPlay };
