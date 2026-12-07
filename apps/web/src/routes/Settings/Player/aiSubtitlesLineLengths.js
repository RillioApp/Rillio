// Copyright (C) 2017-2026 Smart code 203358507

// The AI subtitle line lengths Settings offers, inside the layout's 32-50
// (Netflix and Prime Video's 42 in the middle), and the one the select shows
// for a stored length that is not among them (jest-covered in
// tests/aiSubtitlesLineLengths.spec.js).

const AI_SUBTITLES_LINE_LENGTHS = Object.freeze([32, 37, 42, 46, 50]);

/**
 * The offered length to show for a stored one: itself when offered, else the
 * nearest (the shorter of two equally near, the safer line). The layout
 * keeps using the stored length until the viewer picks one.
 * @param {number} stored
 */
const shownLineLength = (stored) => AI_SUBTITLES_LINE_LENGTHS.reduce((best, length) =>
    (Math.abs(length - stored) < Math.abs(best - stored) ? length : best));

module.exports = { AI_SUBTITLES_LINE_LENGTHS, shownLineLength };
