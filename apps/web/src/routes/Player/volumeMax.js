// Copyright (C) 2017-2026 Smart code 203358507

// The player's volume ceiling has ONE owner: the player itself. In the shell
// that is mpv's `volume-max` (the shell sets it at init, shell.rs VOLUME_MAX)
// as ShellVideo reports it (`maxVolume`); the slider, the keys and the wheel
// read it from there. The web used to hardcode 200 while mpv kept its default
// 130, so a slide to the top was clamped by mpv and the echoed volume snapped
// the thumb back.
//
// Nothing reported (a browser's HTMLVideo, or the shell before mpv answered)
// means the plain 100.
const PLAIN_MAX_VOLUME = 100;

const volumeMax = (reported) =>
    typeof reported === 'number' && isFinite(reported) && reported > 0 ? reported : PLAIN_MAX_VOLUME;

const VOLUME_STEP = 5;

// One step of the volume keys, the volume shortcut and the mouse wheel
// (`direction` 1 up, -1 down), all against the same ceiling as the slider.
// A step up never LOWERS the volume: a level above a ceiling that is not
// reported yet (it reads 100 for a moment) stays where it is.
const stepVolume = (volume, direction, reported) => direction > 0 ?
    Math.max(volume, Math.min(volume + VOLUME_STEP, volumeMax(reported)))
    :
    Math.max(volume - VOLUME_STEP, 0);

module.exports = { volumeMax, stepVolume, PLAIN_MAX_VOLUME };
