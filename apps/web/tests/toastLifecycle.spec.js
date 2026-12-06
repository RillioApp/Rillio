// Copyright (C) 2017-2026 Smart code 203358507

const { createCloseOnce, createCountdown } = require('../src/components/ui/toastLifecycle');

describe('createCloseOnce', () => {
    it('fires onClose once however many closes come in', () => {
        const onClose = jest.fn();
        const lifecycle = createCloseOnce(onClose);
        expect(lifecycle.isClosed()).toBe(false);
        expect(lifecycle.close()).toBe(true);
        expect(lifecycle.close()).toBe(false);
        expect(onClose).toHaveBeenCalledTimes(1);
        expect(lifecycle.isClosed()).toBe(true);
    });
});

describe('createCountdown', () => {
    it('runs down from the start time', () => {
        const countdown = createCountdown(6000, 1000);
        expect(countdown.remainingAt(1000)).toBe(6000);
        expect(countdown.remainingAt(4000)).toBe(3000);
        expect(countdown.remainingAt(9000)).toBe(0);
    });

    it('holds its remaining time while paused', () => {
        const countdown = createCountdown(6000, 0);
        countdown.pause(2000);
        expect(countdown.paused()).toBe(true);
        expect(countdown.remainingAt(50000)).toBe(4000);
        countdown.resume(50000);
        expect(countdown.remainingAt(51000)).toBe(3000);
    });

    it('ignores a second pause or resume', () => {
        const countdown = createCountdown(6000, 0);
        countdown.pause(1000);
        countdown.pause(3000);
        expect(countdown.remainingAt(3000)).toBe(5000);
        countdown.resume(3000);
        countdown.resume(5000);
        expect(countdown.remainingAt(5000)).toBe(3000);
    });

    it('never runs out with an infinite duration', () => {
        const countdown = createCountdown(Infinity, 0);
        expect(countdown.remainingAt(1e12)).toBe(Infinity);
    });

    it('fails loud on a bad duration', () => {
        expect(() => createCountdown(NaN, 0)).toThrow(/bad duration/);
        expect(() => createCountdown(-1, 0)).toThrow(/bad duration/);
    });
});
