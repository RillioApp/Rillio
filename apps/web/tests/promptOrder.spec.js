// Copyright (C) 2017-2026 Smart code 203358507

const { orderPrompts, toastUrgency } = require('../src/routes/Player/PromptStack/promptOrder');

const keys = (items) => orderPrompts(items).map((item) => item.key);

describe('orderPrompts', () => {
    it('puts time-bound items closest to the corner, then offers, then info', () => {
        expect(keys([
            { key: 'skip', urgency: 'timeBound', seq: 1 },
            { key: 'toast', urgency: 'info', seq: 2 },
            { key: 'preload', urgency: 'offer', seq: 3 },
        ])).toEqual(['toast', 'preload', 'skip']);
    });

    it('puts the newest of one urgency closest to the corner', () => {
        expect(keys([
            { key: 'b', urgency: 'info', seq: 5 },
            { key: 'a', urgency: 'info', seq: 2 },
            { key: 'c', urgency: 'info', seq: 9 },
        ])).toEqual(['a', 'b', 'c']);
    });

    it('does not reorder its input', () => {
        const items = [
            { key: 'skip', urgency: 'timeBound', seq: 1 },
            { key: 'toast', urgency: 'info', seq: 2 },
        ];
        orderPrompts(items);
        expect(items.map((item) => item.key)).toEqual(['skip', 'toast']);
    });

    it('fails loud on an unknown urgency', () => {
        expect(() => orderPrompts([
            { key: 'a', urgency: 'urgent', seq: 1 },
            { key: 'b', urgency: 'info', seq: 2 },
        ])).toThrow(/unknown urgency/);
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
