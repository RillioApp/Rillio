// How wide a subtitle line may run: a share of the picture as it is shown,
// never of the player area around it. The BBC subtitle guidelines give 68% of
// the width for a 16:9 picture and 90% for 4:3
// (docs/subtitles/standards-research.md). Both are the same box, about 1.2
// picture heights wide (0.68 x 16/9 = 1.21, 0.9 x 4/3 = 1.2), so a picture
// between the two keeps that width; a wider picture keeps 68% and a narrower
// one (square, vertical) keeps 90%.

var WIDE_SHARE = 0.68;
var NARROW_SHARE = 0.9;
var BOX_IN_HEIGHTS = 1.2;

// The picture as shown in the player area (width, height): letterboxed or
// pillarboxed for 'contain'; over the whole area for 'cover' (cropped) and
// 'fill' (stretched). An unknown aspect (before the first frame) is the area.
function shownPicture(area, aspect, videoScale) {
    if (!(aspect > 0) || videoScale === 'cover' || videoScale === 'fill') {
        return { width: area.width, height: area.height };
    }
    if (area.width / area.height > aspect) {
        return { width: area.height * aspect, height: area.height };
    }
    return { width: area.width, height: area.width / aspect };
}

/**
 * @param {{ width: number, height: number }} area the player area, px
 * @param {number | null} aspect the picture's display aspect (width / height)
 * @param {string} videoScale 'contain', 'cover' or 'fill'
 * @returns {number | null} the box width in px, null without an area
 */
function subtitleBoxWidth(area, aspect, videoScale) {
    if (!(area.width > 0) || !(area.height > 0)) {
        return null;
    }
    var picture = shownPicture(area, aspect, videoScale);
    var share = Math.min(NARROW_SHARE, Math.max(WIDE_SHARE, BOX_IN_HEIGHTS / (picture.width / picture.height)));
    return share * picture.width;
}

// A cue's padding on each side, in em (the renderer's; the box is border-box,
// so the text has the box less twice this).
var CUE_PADDING_EM = 0.2;
// The AI track's lines are laid out to the room less this: the layout adds
// up its words' widths, which can round differently from the browser's
// measure of the whole line, and a line a fraction of a pixel too wide wraps.
var ROUNDING_PX = 1;

/**
 * The width a line of the AI track may take in the box: the box less the
 * cue's padding, measured in the cue's font by the layout
 * (subtitleLayout.js `fit`), so the browser never wraps a laid-out line.
 * @param {number} boxWidth the box, px (subtitleBoxWidth)
 * @param {number} fontPx the cue's font size, px
 * @returns {number} px, at least 0
 */
function textRoom(boxWidth, fontPx) {
    if (!(boxWidth > 0) || !(fontPx > 0)) {
        throw new Error('textRoom: no box (' + boxWidth + ' px) or font (' + fontPx + ' px)');
    }
    return Math.max(0, boxWidth - 2 * CUE_PADDING_EM * fontPx - ROUNDING_PX);
}

/**
 * How many lines the page drew a cue's text on, from its client rects (a
 * Range over the cue: one rect per run of text per line). A rect starting
 * at least half a line below the line before starts a new one.
 * @param {ArrayLike<{ top: number, height: number }>} rects
 * @returns {number}
 */
function renderedLines(rects) {
    var boxes = Array.prototype.filter.call(rects, function(rect) { return rect.height > 0; });
    boxes.sort(function(a, b) { return a.top - b.top; });
    var lines = 0;
    var line = null;
    boxes.forEach(function(rect) {
        if (line === null || rect.top >= line.top + line.height / 2) {
            lines += 1;
            line = rect;
        }
    });
    return lines;
}

module.exports = {
    subtitleBoxWidth: subtitleBoxWidth,
    textRoom: textRoom,
    renderedLines: renderedLines,
    CUE_PADDING_EM: CUE_PADDING_EM,
    ROUNDING_PX: ROUNDING_PX
};
