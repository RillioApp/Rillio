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

module.exports = { subtitleBoxWidth: subtitleBoxWidth };
