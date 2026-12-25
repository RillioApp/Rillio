// Copyright (C) 2017-2026 Smart code 203358507

import React from 'react';

type SpeedVideo = {
    state: any;
    setPlaybackSpeed: (rate: number) => void;
};

// The speed a file plays at when nothing is remembered (a load starts there).
const NORMAL_SPEED = 1;

const usePlaybackSpeed = (video: SpeedVideo, storedSpeed: number | undefined, streamStateChanged: (state: { playbackSpeed: number }) => void) => {
    const playbackSpeed = React.useRef<number>(video.state.playbackSpeed || NORMAL_SPEED);

    // `skipUpdate` is the hold-to-2x boost: played, never remembered. A real
    // choice is saved in the stream state, which the core carries to every
    // later episode of the series (StreamsBucket::series_choices).
    const onPlaybackSpeedChanged = React.useCallback((rate: number, skipUpdate?: boolean) => {
        video.setPlaybackSpeed(rate);

        if (skipUpdate) return;

        if (rate !== playbackSpeed.current) {
            streamStateChanged({ playbackSpeed: rate });
        }
        playbackSpeed.current = rate;
    }, [streamStateChanged]);

    // The remembered speed, applied once the file is open: `loaded` is the
    // player's own word that it has one. `stream` is not: withStreamingServer
    // reports it the moment a load is asked for, and the load that follows
    // starts at 1x, so a speed set on it was dropped or undone. A remembered
    // 1x is applied too: it can replace another speed in an open file.
    React.useEffect(() => {
        if (video.state.loaded !== true) {
            return;
        }
        playbackSpeed.current = storedSpeed ?? NORMAL_SPEED;
        if (typeof storedSpeed === 'number') {
            video.setPlaybackSpeed(storedSpeed);
        }
    }, [storedSpeed, video.state.loaded]);

    return { playbackSpeed, onPlaybackSpeedChanged };
};

export default usePlaybackSpeed;
