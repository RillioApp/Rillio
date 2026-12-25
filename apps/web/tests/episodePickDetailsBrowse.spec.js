// Copyright (C) 2017-2026 Smart code 203358507

// Picking an episode on the details page opens its streams and plays nothing;
// the same pick in the player's episode drawer still plays (Michael
// 2026-12-18: "in the sidepanel it's okay"). The component is TSX, which this
// jest setup does not load, so the wiring is read from its source.

const fs = require('fs');
const path = require('path');

const source = fs.readFileSync(path.join(__dirname, '../src/components/Video/Video.tsx'), 'utf8');
const play = source.slice(source.indexOf('const play = useCallback'), source.indexOf('}, [deepLinks, onSelect, navigate, inPlayer, location.state]);'));

describe('Video episode pick', () => {
    it('finds the pick handler', () => {
        expect(play.length).toBeGreaterThan(0);
    });

    it('on the details page opens the streams deep link as it is, before any player link', () => {
        const details = play.indexOf('if (inPlayer !== true && hasStreams)');
        expect(details).toBeGreaterThan(-1);
        expect(play.indexOf('deepLinks.player')).toBeGreaterThan(details);
        const branch = play.slice(details, play.indexOf('} else if', details));
        expect(branch).toMatch(/navigate\(toPath\(deepLinks\.metaDetailsStreams\),/);
        expect(branch).not.toMatch(/autoPlayLink/);
    });

    it('asks to play on its own only when replacing the player', () => {
        const auto = play.slice(play.indexOf('autoPlayLink('));
        expect(auto).toMatch(/^autoPlayLink\(deepLinks\.metaDetailsStreams\)\), \{ replace: true/);
    });
});
