// Copyright (C) 2017-2026 Smart code 203358507

// The playback speed the viewer picks is kept for the next episode (Michael
// 2026-12-18): the player saves it in the stream state, which the core
// carries to every later episode of the series (StreamsItem::adjusted_state,
// pinned by the core's own tests), and applies the remembered speed once a
// stream is loaded. The hold-to-2x boost is never saved. The player is TSX,
// which this jest setup does not load, so the wiring is read from its source.

const fs = require('fs');
const path = require('path');

const source = fs.readFileSync(path.join(__dirname, '../src/routes/Player/Player.tsx'), 'utf8');
const between = (from, to) => {
    const start = source.indexOf(from);
    expect(start).toBeGreaterThan(-1);
    return source.slice(start, source.indexOf(to, start));
};

describe('playback speed across episodes', () => {
    it('a real speed choice is saved, after the boost returns early', () => {
        const handler = between('const onPlaybackSpeedChanged = React.useCallback', '}, [streamStateChanged]);');
        const boost = handler.indexOf('if (skipUpdate) return;');
        const save = handler.indexOf('streamStateChanged({ playbackSpeed: rate });');
        expect(boost).toBeGreaterThan(-1);
        expect(save).toBeGreaterThan(boost);
    });

    it('the remembered speed is applied once the stream is loaded', () => {
        const effect = between('const storedSpeed = player.streamState?.playbackSpeed;', '}, [storedSpeed, video.state.stream]);');
        expect(effect).toMatch(/if \(video\.state\.stream === null\) \{\s*return;/);
        expect(effect).toMatch(/video\.setPlaybackSpeed\(rate\)/);
        expect(effect).toMatch(/playbackSpeed\.current = rate;/);
    });
});
