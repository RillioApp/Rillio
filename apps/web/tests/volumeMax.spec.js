// Copyright (C) 2017-2026 Smart code 203358507

// The volume ceiling has one owner (mpv's volume-max in the shell); the web
// only reads it. See src/routes/Player/volumeMax.js.

const fs = require('fs');
const path = require('path');
const { volumeMax, PLAIN_MAX_VOLUME } = require('../src/routes/Player/volumeMax');

describe('volumeMax', () => {
    it('is what the player reports', () => {
        expect(volumeMax(200)).toBe(200);
        expect(volumeMax(130)).toBe(130);
    });

    it('is the plain 100 when the player reports nothing (a browser, or mpv not answered yet)', () => {
        for (const reported of [null, undefined, NaN, Infinity, 0, -5, '200']) {
            expect(volumeMax(reported)).toBe(PLAIN_MAX_VOLUME);
        }
        expect(PLAIN_MAX_VOLUME).toBe(100);
    });
});

describe('the shell player reports mpv volume-max as maxVolume', () => {
    const video = path.join(__dirname, '../../../packages/video/src/ShellVideo');
    const shellVideo = fs.readFileSync(path.join(video, 'ShellVideo.js'), 'utf8');
    const channel = fs.readFileSync(path.join(video, 'ShellChannel.js'), 'utf8');

    it('maps maxVolume to volume-max', () => {
        expect(shellVideo).toMatch(/'maxVolume':\s*'volume-max'/);
    });

    it('observes volume-max on the one channel', () => {
        const list = /var OBSERVED_PROPS = \[([\s\S]*?)\];/.exec(channel);
        expect(list).not.toBeNull();
        expect(list[1]).toMatch(/'volume-max'/);
    });

    it('keeps no hardcoded ceiling in the player web code', () => {
        const player = path.join(__dirname, '../src/routes/Player');
        for (const file of ['Player.tsx', 'ControlBar/VolumeSlider/VolumeSlider.tsx']) {
            const source = fs.readFileSync(path.join(player, file), 'utf8');
            // The old forms: `shell.active ? 200 : 100` and `Math.min(volume + 5, 200)`.
            expect(source).not.toMatch(/\?\s*200\s*:/);
            expect(source).not.toMatch(/Math\.min\([^)]*,\s*200\)/);
        }
    });
});
