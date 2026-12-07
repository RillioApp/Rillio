// Copyright (C) 2017-2026 Smart code 203358507

// A text's width in a CSS font, as the browser will draw it: the measure the
// AI subtitle layout fits its lines to the box with (subtitleLayout.js
// `fit`, withHTMLSubtitles' `extraSubtitlesFit`). One canvas for the page;
// each font's widths are kept, since a layout measures the same words again
// and again. `forget` drops them when a font finishes loading (until then
// the canvas measured a fallback face).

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

/**
 * @param {string} font a CSS font ("normal 400 43.2px Nunito Sans, ...")
 * @returns {(text: string) => number} a text's width in px
 */
const measureIn = (font) => {
    let widths = byFont.get(font);
    if (!widths) {
        widths = new Map();
        byFont.set(font, widths);
    }
    const known = widths;
    return (text) => {
        let width = known.get(text);
        if (width === undefined) {
            const canvas = canvasContext();
            canvas.font = font;
            width = canvas.measureText(text).width;
            known.set(text, width);
        }
        return width;
    };
};

const forget = () => byFont.clear();

module.exports = { measureIn, forget };
