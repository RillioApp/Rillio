// Copyright (C) 2017-2026 Smart code 203358507

// A text's width in a CSS font, as the browser will draw it: the measure the
// AI subtitle layout fits its lines to the box with (subtitleLayout.js
// `fit`, withHTMLSubtitles' `extraSubtitlesFit`). One canvas for the page;
// one measure per font, keeping its widths, since a layout measures the same
// words again and again. `forget` drops them when a font finishes loading
// (until then the canvas measured a fallback face).

let context = null;
const byFont = new Map();

const canvasContext = () => {
    if (context === null) {
        context = document.createElement('canvas').getContext('2d');
        if (context === null) {
            throw new Error('textMeasure: the browser gave no 2D canvas to measure text with');
        }
    }
    return context;
};

// A font's size in px and its families (quotes and spacing aside).
const SIZE_AND_FAMILIES = /(\d*\.?\d+)px\s+(.+)$/;
const familiesOf = (list) => list.split(',').map((family) => family.trim().replace(/^["']|["']$/g, '')).join(',');

/**
 * The canvas keeps its old font, silently, when it cannot parse the one it
 * is set to (10px sans-serif at first): every width after that would be
 * wrong. So the font is read back, and a canvas without the size and
 * families asked for fails loud. The canvas serializes a font its own way
 * (normal style and weight left out, a fractional size to 6 digits), so
 * those two are what is compared.
 */
const checkFont = (asked, canvas) => {
    const want = SIZE_AND_FAMILIES.exec(asked), got = SIZE_AND_FAMILIES.exec(canvas.font);
    const same = want !== null && got !== null && Math.abs(Number(want[1]) - Number(got[1])) < 0.01 &&
        familiesOf(want[2]) === familiesOf(got[2]);
    if (!same) {
        throw new Error(`textMeasure: the canvas did not take the font ${JSON.stringify(asked)} (it has ${JSON.stringify(canvas.font)})`);
    }
};

/**
 * @param {string} font a CSS font ("normal 400 43.2px Nunito Sans, ...")
 * @returns {(text: string) => number} a text's width in px
 */
const measureIn = (font) => {
    // One measure per font, until `forget`: the layout's cache holds while
    // the measure is the same (subtitleLayout.js forContext).
    const kept = byFont.get(font);
    if (kept) return kept;
    const known = new Map();
    let checked = false;
    const measure = (text) => {
        let width = known.get(text);
        if (width === undefined) {
            const canvas = canvasContext();
            canvas.font = font;
            if (!checked) {
                checkFont(font, canvas);
                checked = true;
            }
            width = canvas.measureText(text).width;
            known.set(text, width);
        }
        return width;
    };
    byFont.set(font, measure);
    return measure;
};

const forget = () => byFont.clear();

module.exports = { measureIn, forget };
