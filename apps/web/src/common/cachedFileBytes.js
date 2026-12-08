// Copyright (C) 2017-2026 Smart code 203358507

// Whether a cached torrent's FILE is on this device, from a /cache/files row
// ({ length, downloaded, selected, sharedPieceBytes }). One rule for the
// Cached page (cacheRowModel) and the "On this device" matcher
// (MetaDetails/StreamsList/cachedEpisodeMatch), so a file never counts as
// here on one and missing on the other.
//
// On disk: a complete file; a partial one that is selected; or a partial
// unselected one holding MORE than its shared-piece bytes. librqbit credits a
// finished piece to every file it overlaps, so an unselected file beside a
// downloading one shows up to `sharedPieceBytes` (the server derives it from
// the piece length and the file's offset) it was never asked for; anything
// beyond that is its own data, kept when it was deselected part-way
// (deselecting never deletes bytes). Being selected alone (queued, or
// streaming) is not on disk; that is `playable`, what Play may start.
// Accepted miss: kept data no larger than the shared-piece bound (always under
// two pieces) reads as not on disk; exact would need the server to count
// whole pieces inside the file. A list without the bound counts nothing as
// kept short of complete, never everything.

const isNumber = (value) => typeof value === 'number' && Number.isFinite(value);

const isComplete = (file) => file.length > 0 && file.downloaded >= file.length;
const keptBeyondOverlap = (file) => file.downloaded > (isNumber(file.sharedPieceBytes) ? file.sharedPieceBytes : file.length);
const onDisk = (file) => isComplete(file) ||
    (file.downloaded > 0 && (file.selected === true || keptBeyondOverlap(file)));
const playable = (file) => file.selected === true;

module.exports = { isComplete, keptBeyondOverlap, onDisk, playable };
