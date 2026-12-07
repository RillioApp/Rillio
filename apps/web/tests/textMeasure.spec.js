// Copyright (C) 2017-2026 Smart code 203358507

// The canvas measure the AI subtitle layout fits its lines with
// (routes/Player/textMeasure.js). A canvas silently keeps its old font when
// it cannot parse the one it is given (10px sans-serif at first), and every
// width measured after that is wrong (review round 2): the measure reads the
// font back and fails loud.

// A 2D context as the browser's behaves for `font`: a font it can parse is
// kept, serialized the way Chromium does (style and weight left out when
// normal), anything else is ignored; a text is 0.5 em a character.
const fakeContext = () => {
    let font = '10px sans-serif';
    const context = {
        get font() {
            return font;
        },
        set font(value) {
            const parsed = /^(?:(?:normal|italic)\s+)?(?:(?:normal|bold|\d{3})\s+)?(\d*\.?\d+)px\s+(.+)$/.exec(value);
            if (parsed !== null) font = `${parsed[1]}px ${parsed[2]}`;
        },
        measureText: (text) => ({ width: [...text].length * 0.5 * Number(/(\d*\.?\d+)px/.exec(font)[1]) }),
    };
    return context;
};

beforeEach(() => {
    jest.resetModules();
    global.document = { createElement: () => ({ getContext: () => fakeContext() }) };
});

describe('text measure', () => {
    it('measures in the font it was asked for', () => {
        const { measureIn } = require('../src/routes/Player/textMeasure');
        const measure = measureIn('normal 400 40px "Nunito Sans", sans-serif');
        expect(measure('abcd')).toBe(80);
    });

    it('is the same measure for the same font until the fonts load again', () => {
        // The layout's cache holds while the box and its measure are the
        // same (subtitleLayout.js forContext): one font, one measure.
        const { measureIn, forget } = require('../src/routes/Player/textMeasure');
        const font = 'normal 400 40px "Nunito Sans", sans-serif';
        expect(measureIn(font)).toBe(measureIn(font));
        const before = measureIn(font);
        forget();
        expect(measureIn(font)).not.toBe(before);
    });

    it('refuses a font the canvas did not take, loudly, instead of measuring in 10px sans-serif', () => {
        const { measureIn } = require('../src/routes/Player/textMeasure');
        const measure = measureIn('normal 400 40 "Nunito Sans", sans-serif');
        expect(() => measure('abcd')).toThrow(/did not take the font/);
    });

    it('takes a size the canvas rounds as the same font', () => {
        const { measureIn } = require('../src/routes/Player/textMeasure');
        global.document = {
            createElement: () => ({
                getContext: () => {
                    const context = fakeContext();
                    const descriptor = Object.getOwnPropertyDescriptor(context, 'font');
                    // Chromium keeps 6 significant digits of a fractional size.
                    Object.defineProperty(context, 'font', {
                        get: () => descriptor.get().replace(/(\d*\.\d+)px/, (_, size) => `${Number(Number(size).toPrecision(6))}px`),
                        set: descriptor.set,
                    });
                    return context;
                },
            }),
        };
        const measure = measureIn('normal 400 26.666666666666668px "Nunito Sans", sans-serif');
        expect(measure('ab')).toBeCloseTo(26.6667, 3);
    });
});
