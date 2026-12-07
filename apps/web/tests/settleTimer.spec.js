// Copyright (C) 2017-2026 Smart code 203358507

// When the AI track is laid out again for a new box on screen
// (routes/Player/settleTimer.js, used by useSubtitles): a single change (a
// window snapped, fullscreen) at once, so no cue is shown wrapped for the
// wait; a stream of changes (a drag) once more when it stops. Review round 2:
// every change waited 150 ms.

const { settleTimer } = require('../src/routes/Player/settleTimer');

describe('settle timer', () => {
    beforeEach(() => jest.useFakeTimers());
    afterEach(() => jest.useRealTimers());

    it('runs at once on a change after a quiet spell', () => {
        const run = jest.fn();
        const timer = settleTimer(run, 150);
        timer.changed();
        expect(run).toHaveBeenCalledTimes(1);
        jest.advanceTimersByTime(1000);
        expect(run).toHaveBeenCalledTimes(1);
        timer.changed();
        expect(run).toHaveBeenCalledTimes(2);
    });

    it('runs a stream of changes once at its start and once when it stops', () => {
        const run = jest.fn();
        const timer = settleTimer(run, 150);
        for (let k = 0; k < 20; k += 1) {
            timer.changed();
            jest.advanceTimersByTime(16);
        }
        expect(run).toHaveBeenCalledTimes(1);
        jest.advanceTimersByTime(150);
        expect(run).toHaveBeenCalledTimes(2);
    });

    it('runs nothing after it is cancelled', () => {
        const run = jest.fn();
        const timer = settleTimer(run, 150);
        timer.changed();
        jest.advanceTimersByTime(16);
        timer.changed();
        timer.cancel();
        jest.advanceTimersByTime(1000);
        expect(run).toHaveBeenCalledTimes(1);
    });
});
