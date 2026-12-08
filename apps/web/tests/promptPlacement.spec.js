// Copyright (C) 2017-2026 Smart code 203358507

const { promptPlacement, roomBesideDrawerQuery } = require('../src/routes/Player/PromptStack/promptPlacement');

describe('promptPlacement', () => {
    it('keeps the region in its corner while nothing covers it', () => {
        expect(promptPlacement({ cornerMenuOpen: false, drawerOpen: false, roomBesideDrawer: true })).toBe('corner');
        expect(promptPlacement({ cornerMenuOpen: false, drawerOpen: false, roomBesideDrawer: false })).toBe('corner');
    });

    it('moves the region beside the open episode drawer, still showing, so a drawer action is answered while it is open', () => {
        expect(promptPlacement({ cornerMenuOpen: false, drawerOpen: true, roomBesideDrawer: true })).toBe('besideDrawer');
    });

    it('steps aside for a corner menu, which sits in the region\'s own corner', () => {
        expect(promptPlacement({ cornerMenuOpen: true, drawerOpen: false, roomBesideDrawer: true })).toBe('hidden');
        expect(promptPlacement({ cornerMenuOpen: true, drawerOpen: true, roomBesideDrawer: true })).toBe('hidden');
    });

    it('steps aside when the window leaves no room beside the drawer, rather than overlapping it', () => {
        expect(promptPlacement({ cornerMenuOpen: false, drawerOpen: true, roomBesideDrawer: false })).toBe('hidden');
    });

    it('fails loud on a missing input instead of guessing a place', () => {
        expect(() => promptPlacement({ cornerMenuOpen: false, drawerOpen: true })).toThrow(/roomBesideDrawer/);
    });
});

describe('roomBesideDrawerQuery', () => {
    it('asks for the drawer, the gap to it, one toast card and the column\'s left inset', () => {
        expect(roomBesideDrawerQuery('35rem')).toBe('(min-width: calc(35rem + 2rem + 22rem + 4rem))');
    });

    it('refuses an empty drawer width (the token is missing from the stylesheet)', () => {
        expect(() => roomBesideDrawerQuery('')).toThrow(/--player-drawer-width/);
    });
});
