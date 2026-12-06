// The history flag that lets the streams page's back button step back to the
// details page once (common/episodeAutoPlay): it is carried across every
// replace that follows a pick pushed on the details page, and nothing else
// sets it.

const { autoPlayLink, wantsAutoPlay, carryHistoryState, belowIsDetails, BELOW_IS_DETAILS } = require('../src/common/episodeAutoPlay');

describe('autoPlayLink / wantsAutoPlay', () => {
    it('adds the flag to a streams link, with or without a query', () => {
        expect(autoPlayLink('#/metadetails/series/tt1/tt1%3A1%3A2')).toBe('#/metadetails/series/tt1/tt1%3A1%3A2?autoplay=1');
        expect(autoPlayLink('#/x?season=1')).toBe('#/x?season=1&autoplay=1');
        expect(wantsAutoPlay(new URLSearchParams('autoplay=1'))).toBe(true);
        expect(wantsAutoPlay(new URLSearchParams(''))).toBe(false);
    });

    it('refuses a missing link', () => {
        expect(() => autoPlayLink(undefined)).toThrow();
    });
});

describe('carryHistoryState', () => {
    it('details page -> pick -> auto-pick -> choose another source keeps the flag', () => {
        const pick = carryHistoryState({ [BELOW_IS_DETAILS]: true });
        const player = carryHistoryState(pick, { autoPicked: true });
        expect(player).toEqual({ autoPicked: true, [BELOW_IS_DETAILS]: true });
        const list = carryHistoryState(player);
        // The list is not an auto-picked player: only the flag goes along.
        expect(list).toEqual({ [BELOW_IS_DETAILS]: true });
        expect(belowIsDetails(list)).toBe(true);
    });

    it('a route not reached from the details page never gains the flag', () => {
        expect(carryHistoryState(null, { autoPicked: true })).toEqual({ autoPicked: true });
        expect(carryHistoryState(undefined)).toEqual({});
        expect(carryHistoryState({ autoPicked: true })).toEqual({});
        expect(belowIsDetails(null)).toBe(false);
        expect(belowIsDetails({ [BELOW_IS_DETAILS]: 'yes' })).toBe(false);
    });
});
