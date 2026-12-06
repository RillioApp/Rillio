// Copyright (C) 2017-2026 Smart code 203358507

const { orderPrompts, toastUrgency, toastToDrop } = require('../src/routes/Player/PromptStack/promptOrder');

const keys = (items) => orderPrompts(items).map((item) => item.key);
const toast = (key, urgency, seq) => ({ key, isToast: true, urgency, seq });

describe('orderPrompts', () => {
    it('puts time-bound prompts closest to the corner, then offers, then info', () => {
        expect(keys([
            { key: 'skip' },
            toast('t1', 'info', 2),
            { key: 'preload' },
        ])).toEqual(['t1', 'preload', 'skip']);
    });

    it('keeps skip intro closest to the controls, up next above it, whatever arrived first', () => {
        expect(keys([{ key: 'skip' }, { key: 'up-next' }])).toEqual(['up-next', 'skip']);
        expect(keys([{ key: 'up-next' }, { key: 'skip' }])).toEqual(['up-next', 'skip']);
    });

    it('a newcomer never reorders the prompts already shown', () => {
        const before = keys([{ key: 'up-next' }, { key: 'preload' }, toast('t1', 'info', 1)]);
        const after = keys([{ key: 'up-next' }, { key: 'preload' }, toast('t1', 'info', 1), { key: 'skip' }, toast('t2', 'offer', 2)]);
        expect(after.filter((key) => before.includes(key))).toEqual(before);
    });

    it('puts toasts beyond the fixed prompts of their urgency, the newest closest to the corner', () => {
        expect(keys([
            toast('t5', 'offer', 5),
            { key: 'preload' },
            toast('t2', 'offer', 2),
            toast('i9', 'info', 9),
            toast('i3', 'info', 3),
        ])).toEqual(['i3', 'i9', 't2', 't5', 'preload']);
    });

    it('does not reorder its input', () => {
        const items = [{ key: 'skip' }, toast('t1', 'info', 2)];
        orderPrompts(items);
        expect(items.map((item) => item.key)).toEqual(['skip', 't1']);
    });

    it('fails loud on an unknown urgency or an unknown prompt', () => {
        expect(() => orderPrompts([toast('a', 'urgent', 1), toast('b', 'info', 2)])).toThrow(/unknown urgency/);
        expect(() => orderPrompts([{ key: 'mystery' }])).toThrow(/unknown prompt/);
    });
});

describe('toastToDrop (the column does not fit)', () => {
    it('drops the oldest informational toast first', () => {
        const ordered = orderPrompts([toast('o1', 'offer', 1), toast('i4', 'info', 4), toast('i2', 'info', 2), { key: 'up-next' }]);
        expect(toastToDrop(ordered).key).toBe('i2');
    });

    it('then the oldest offer toast, never a fixed prompt', () => {
        expect(toastToDrop(orderPrompts([toast('o3', 'offer', 3), toast('o1', 'offer', 1), { key: 'skip' }])).key).toBe('o1');
        expect(toastToDrop(orderPrompts([{ key: 'skip' }, { key: 'up-next' }, { key: 'preload' }]))).toBe(null);
    });
});

describe('toastUrgency', () => {
    it('makes a toast with an action an offer', () => {
        expect(toastUrgency({ title: 'Preloading', action: { label: 'Cancel', onSelect: () => {} } })).toBe('offer');
    });

    it('makes a click-anywhere toast an offer', () => {
        expect(toastUrgency({ title: 'Update', onSelect: () => {} })).toBe('offer');
    });

    it('makes a plain toast info', () => {
        expect(toastUrgency({ title: 'Saved' })).toBe('info');
    });
});
