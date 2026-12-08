// Copyright (C) 2017-2026 Smart code 203358507

/**
 * Whether the window has room for the prompt region beside the open episode
 * drawer (promptPlacement.js). Read on every window resize from the document
 * itself: the drawer width (--player-drawer-width) and the root font size,
 * which the stylesheet steps with the window width, so a media query (whose
 * rem is always 16px) cannot answer it.
 */

import { useEffect, useState } from 'react';

const { hasRoomBesideDrawer } = require('./promptPlacement');

const measure = (): boolean => {
    const root = getComputedStyle(document.documentElement);
    return hasRoomBesideDrawer({
        windowWidth: window.innerWidth,
        drawerWidth: root.getPropertyValue('--player-drawer-width'),
        rootFontSize: parseFloat(root.fontSize),
    });
};

const useRoomBesideDrawer = (): boolean => {
    const [room, setRoom] = useState<boolean>(measure);

    useEffect(() => {
        const onResize = () => setRoom(measure());
        onResize();
        window.addEventListener('resize', onResize);
        return () => window.removeEventListener('resize', onResize);
    }, []);

    return room;
};

export default useRoomBesideDrawer;
