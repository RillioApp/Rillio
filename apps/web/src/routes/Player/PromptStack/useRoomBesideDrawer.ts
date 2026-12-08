// Copyright (C) 2017-2026 Smart code 203358507

/**
 * Whether the window has room for the prompt region beside the open episode
 * drawer (promptPlacement.js). The drawer's width is read from the stylesheet
 * (--player-drawer-width), so it stays one value; the query follows window
 * resizes.
 */

import { useEffect, useState } from 'react';

const { roomBesideDrawerQuery } = require('./promptPlacement');

const query = (): string => roomBesideDrawerQuery(
    getComputedStyle(document.documentElement).getPropertyValue('--player-drawer-width'),
);

const useRoomBesideDrawer = (): boolean => {
    const [room, setRoom] = useState<boolean>(() => window.matchMedia(query()).matches);

    useEffect(() => {
        const mql = window.matchMedia(query());
        const onChange = () => setRoom(mql.matches);
        onChange();
        mql.addEventListener('change', onChange);
        return () => mql.removeEventListener('change', onChange);
    }, []);

    return room;
};

export default useRoomBesideDrawer;
