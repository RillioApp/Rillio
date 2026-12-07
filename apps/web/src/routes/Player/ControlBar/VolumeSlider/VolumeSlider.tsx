// Copyright (C) 2017-2026 Smart code 203358507

import React, { useCallback, useEffect, useLayoutEffect, useState } from 'react';
import debounce from 'lodash.debounce';
import useRouteFocused from 'rillio/common/useRouteFocused';
import { Slider } from 'rillio/components';
import { cn } from 'rillio/components/ui/cn';

const { volumeMax, PLAIN_MAX_VOLUME } = require('../../volumeMax');

// The volume slider's track is a neutral overlay bar, its filled range + thumb are
// the foreground color, and the thumb grows (with a white inset glow) on hover or
// while sliding. These were the whole reason VolumeSlider had a .less reaching the
// Slider's hashed part classes; they are now passed via the Slider's per-part props.
// (The >100% audio-boost band is owned by the Slider itself via the audioBoost prop.)
// Ice family over the dark island (the old --overlay-color track was invisible
// dark-on-dark inside the black/25 pill); plain thumb, matching the seek bar.
const TRACK = 'bg-ice/15 opacity-100';
const FILLED = 'bg-ice';
const THUMB = 'bg-ice transition-transform duration-150 ' +
    'group-hover:scale-[1.2] group-[.active]:scale-[1.2]';

type Props = {
    className?: string;
    volume: number | null;
    // What the player reports as its ceiling (mpv's volume-max in the shell);
    // null or absent means the plain 100. Never assumed here: see volumeMax.js.
    maxVolume?: number | null;
    onVolumeChangeRequested?: (volume: number) => void;
    muted?: boolean;
};

const VolumeSlider = ({ className, volume, maxVolume: reportedMax, onVolumeChangeRequested, muted }: Props) => {
    const disabled = volume === null || isNaN(volume as number);
    const routeFocused = useRouteFocused();
    const [slidingVolume, setSlidingVolume] = useState<number | null>(null);
    const maxVolume = volumeMax(reportedMax);
    const resetVolumeDebounced = useCallback(debounce(() => {
        setSlidingVolume(null);
    }, 100), []);
    const onSlide = useCallback((value: number) => {
        resetVolumeDebounced.cancel();
        setSlidingVolume(value);
        if (typeof onVolumeChangeRequested === 'function') {
            onVolumeChangeRequested(value);
        }
    }, [onVolumeChangeRequested]);
    const onComplete = useCallback((value: number) => {
        resetVolumeDebounced();
        setSlidingVolume(value);
        if (typeof onVolumeChangeRequested === 'function') {
            onVolumeChangeRequested(value);
        }
    }, [onVolumeChangeRequested]);
    useLayoutEffect(() => {
        if (!routeFocused || disabled) {
            resetVolumeDebounced.cancel();
            setSlidingVolume(null);
        }
    }, [routeFocused, disabled]);
    useEffect(() => {
        return () => {
            resetVolumeDebounced.cancel();
        };
    }, []);
    return (
        <Slider
            className={cn({ 'active': slidingVolume !== null }, className)}
            trackClassName={!disabled ? TRACK : undefined}
            filledClassName={!disabled ? FILLED : undefined}
            thumbClassName={!disabled ? THUMB : undefined}
            value={
                !disabled ?
                    !muted ?
                        slidingVolume !== null ? slidingVolume : (volume as number)
                        : 0
                    :
                    100
            }
            minimumValue={0}
            maximumValue={maxVolume}
            disabled={disabled}
            onSlide={onSlide}
            onComplete={onComplete}
            audioBoost={maxVolume > PLAIN_MAX_VOLUME}
        />
    );
};

export default VolumeSlider;
