// Copyright (C) 2017-2026 Smart code 203358507

// How wide the subtitle box may be: a share of the picture as shown, 68% of a
// 16:9 or wider picture and 90% of a 4:3, square or vertical one (BBC
// subtitle guidelines; docs/subtitles/standards-research.md).

const { subtitleBoxWidth, textRoom, CUE_PADDING_EM, ROUNDING_PX } = require('../../../packages/video/src/withHTMLSubtitles/subtitleBox');

describe('textRoom', () => {
    it('is the box less the cue\'s padding on both sides, and a pixel for rounding', () => {
        expect(textRoom(1000, 40)).toBeCloseTo(1000 - 2 * CUE_PADDING_EM * 40 - ROUNDING_PX, 6);
    });

    it('is never negative', () => {
        expect(textRoom(10, 40)).toBe(0);
    });

    it('fails loud without a box or a font size', () => {
        expect(() => textRoom(0, 40)).toThrow(/no box/);
        expect(() => textRoom(1000, 0)).toThrow(/no box/);
    });
});

describe('subtitleBoxWidth', () => {
    it('is 68% of a 16:9 picture that fills a 16:9 window', () => {
        expect(subtitleBoxWidth({ width: 1920, height: 1080 }, 16 / 9, 'contain')).toBeCloseTo(0.68 * 1920, 6);
    });

    it('is 68% of a scope picture, letterboxed in a 16:9 window', () => {
        // 2.39:1 in 1920x1080: the picture is the full width, bars above and below.
        expect(subtitleBoxWidth({ width: 1920, height: 1080 }, 2.39, 'contain')).toBeCloseTo(0.68 * 1920, 6);
    });

    it('is 90% of a 4:3 picture, pillarboxed in a 16:9 window', () => {
        // 4:3 in 1920x1080 shows 1440 wide.
        expect(subtitleBoxWidth({ width: 1920, height: 1080 }, 4 / 3, 'contain')).toBeCloseTo(0.9 * 1440, 6);
    });

    it('is 90% of a vertical picture and of a square one', () => {
        // 9:16 in 1920x1080 shows 607.5 wide; 1:1 shows 1080 wide.
        expect(subtitleBoxWidth({ width: 1920, height: 1080 }, 9 / 16, 'contain')).toBeCloseTo(0.9 * 607.5, 6);
        expect(subtitleBoxWidth({ width: 1920, height: 1080 }, 1, 'contain')).toBeCloseTo(0.9 * 1080, 6);
    });

    it('keeps the same width, 1.2 picture heights, between 4:3 and 16:9', () => {
        // 1.5:1 in 1920x1080 shows 1620 wide; the box is 1.2 x 1080.
        expect(subtitleBoxWidth({ width: 1920, height: 1080 }, 1.5, 'contain')).toBeCloseTo(1.2 * 1080, 6);
    });

    it('follows the window: a 16:9 picture in a narrow window is as wide as the window', () => {
        // 16:9 in 1000x1000 shows 1000 wide (bars above and below).
        expect(subtitleBoxWidth({ width: 1000, height: 1000 }, 16 / 9, 'contain')).toBeCloseTo(680, 6);
    });

    it('measures a cropped or stretched picture by the window it fills', () => {
        // Cover and fill show the picture over the whole window.
        expect(subtitleBoxWidth({ width: 1920, height: 1080 }, 4 / 3, 'cover')).toBeCloseTo(0.68 * 1920, 6);
        expect(subtitleBoxWidth({ width: 1440, height: 1080 }, 16 / 9, 'fill')).toBeCloseTo(0.9 * 1440, 6);
    });

    it('measures the window until the picture size is known', () => {
        expect(subtitleBoxWidth({ width: 1920, height: 1080 }, null, 'contain')).toBeCloseTo(0.68 * 1920, 6);
    });

    it('has no width without a window', () => {
        expect(subtitleBoxWidth({ width: 0, height: 0 }, 16 / 9, 'contain')).toBeNull();
    });
});
