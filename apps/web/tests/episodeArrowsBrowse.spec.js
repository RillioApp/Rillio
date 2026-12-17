// Copyright (C) 2017-2026 Smart code 203358507

// The streams view's previous/next arrows browse: they open the episode's
// streams without the auto-play flag, so landing on an episode never starts
// it (a pick in the player's episode drawer still plays). The component is TSX,
// which this jest setup does not load, so the wiring is read from its source.

const fs = require('fs');
const path = require('path');
const { autoPlayLink, wantsAutoPlay } = require('../src/common/episodeAutoPlay');

const source = fs.readFileSync(path.join(__dirname, '../src/routes/MetaDetails/EpisodeArrows.tsx'), 'utf8');

describe('EpisodeArrows', () => {
    it('never asks the episode it lands on to play', () => {
        expect(source).not.toMatch(/autoPlayLink/);
    });

    it('opens the episode streams deep link as it is', () => {
        expect(source).toMatch(/navigate\(toPath\(target\.link\),/);
    });

    it('a streams deep link as it is carries no auto-play request', () => {
        const link = '#/detail/series/tt1/tt1%3A1%3A2';
        expect(wantsAutoPlay(new URLSearchParams(link.split('?')[1] ?? ''))).toBe(false);
        expect(wantsAutoPlay(new URLSearchParams(autoPlayLink(link).split('?')[1]))).toBe(true);
    });
});
