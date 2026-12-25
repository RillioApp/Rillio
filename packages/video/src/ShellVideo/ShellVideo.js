var EventEmitter = require('eventemitter3');
var cloneDeep = require('lodash.clonedeep');
var deepFreeze = require('deep-freeze');
var ERROR = require('../error');
var ShellChannel = require('./ShellChannel');

// Maps the profile's subtitlesSize percentage to mpv's sub-scale. Stremio shipped
// 0.0066 (100% -> 0.66, far too small); 0.01 makes the default 100% land exactly on
// mpv's own default sub-scale of 1.0. The observe path divides by the same factor,
// so the round-trip stays consistent.
var SUBS_SCALE_FACTOR = 0.01;
var EOF_END_TOLERANCE = 60000;
// How long a load waits for the shell's handshake (mpv's version and the
// byte-plane answer) before it fails with the error screen. Good launches
// answer in well under a second (dev-shell runs: 0.2 to 0.6 s after mpv is
// ready); a blank player with no word was the failure this bounds.
var LOAD_HANDSHAKE_TIMEOUT = 15000;

// The url that names this torrent's file on the shell's in-process byte plane,
// or null when this stream has no such form.
//
// Only a stream carrying an (infoHash, fileIdx) resolved against OUR streaming
// server gets one (withStreamingServer attaches those two, and only for its own
// stream route). The shell parses this grammar strictly - 40 lowercase hex and
// a non-negative integer, nothing else - so anything that does not fit exactly
// stays on the http url rather than being loaded as something else.
function bytePlaneUrl(stream) {
    if (!stream || typeof stream.infoHash !== 'string') {
        return null;
    }

    var infoHash = stream.infoHash.toLowerCase();
    if (!/^[0-9a-f]{40}$/.test(infoHash)) {
        return null;
    }

    var fileIdx = stream.fileIdx;
    if (typeof fileIdx !== 'number' || !isFinite(fileIdx) || fileIdx < 0 || Math.floor(fileIdx) !== fileIdx) {
        return null;
    }

    return 'rillio://' + infoHash + '/' + fileIdx;
}

// One kind of track from mpv's `track-list` (`type`: 'audio' or 'sub'), and
// the one playing. `track-list` is reported on every load (it empties on
// stop) and on every switch (mpv player/command.c: MP_EVENT_TRACK_SWITCHED
// notifies "track-list"), and its `selected` entry is the one source of which
// track plays; each track's `mode` follows that same entry. `describe(x,
// index)` gives what differs per kind (lang, and for subtitles title/SDH).
function embeddedTracks(trackList, type, describe) {
    var entries = trackList.filter(function(x) { return x.type === type; });
    var playing = entries.find(function(x) { return x.selected === true; });
    return {
        selectedId: playing ? 'EMBEDDED_' + playing.id : null,
        tracks: entries.map(function(x, index) {
            return Object.assign({
                id: 'EMBEDDED_' + x.id,
                label: x.title === undefined || x.lang === undefined ? '' : x.title || x.lang,
                origin: 'EMBEDDED',
                embedded: true,
                // `forced` / `default` ride along for the smart track
                // selector: forced tracks are partial translations (signs,
                // alien dialogue) that must not win normal selection but
                // SHOULD win when the audio language matches the viewer's
                // subtitle language.
                forced: x.forced === true,
                default: x['default'] === true,
                mode: x === playing ? 'showing' : 'disabled',
            }, describe(x, index));
        }),
    };
}

var stremioToMPVProps = {
    'loaded': 'loaded',
    'stream': null,
    'paused': 'pause',
    'time': 'time-pos',
    'duration': 'duration',
    'buffering': 'buffering',
    'buffered': 'demuxer-cache-time',
    'volume': 'volume',
    // The ceiling mpv holds the volume to (the shell sets it at init); the
    // slider reads it from here so it can never ask past what mpv accepts.
    'maxVolume': 'volume-max',
    'muted': 'mute',
    'playbackSpeed': 'speed',
    'audioTracks': 'audioTracks',
    'selectedAudioTrackId': 'aid',
    'subtitlesTracks': 'subtitlesTracks',
    'selectedSubtitlesTrackId': 'sid',
    'chapters': 'chapter-list',
    'subtitlesSize': 'sub-scale',
    'subtitlesOffset': 'sub-pos',
    'subtitlesDelay': 'sub-delay',
    // Milliseconds on the web side (like subtitlesDelay), seconds in mpv.
    'audioDelay': 'audio-delay',
    'subtitlesTextColor': 'sub-color',
    'subtitlesBackgroundColor': 'sub-back-color',
    'subtitlesOutlineColor': 'sub-border-color',
    'hdrInfo': null,
    'videoScale': null,
    // The picture's display aspect (width / height, rotation applied), from
    // mpv's video-params; null until the first frame. The HTML subtitle box
    // is a share of the picture as shown (withHTMLSubtitles/subtitleBox).
    'pictureAspect': null,
};

// mpv's display size (dw x dh: the frame scaled by its pixel aspect) turned
// a quarter: a rotated picture shows dh wide.
function pictureAspectOf(params) {
    var dw = params.dw;
    var dh = params.dh;
    if (typeof dw !== 'number' || typeof dh !== 'number' || dw <= 0 || dh <= 0) {
        return null;
    }
    return params.rotate === 90 || params.rotate === 270 ? dh / dw : dw / dh;
}

function parseVersion(version) {
    return version.split('.').slice(0, 2).map(function (v) { return parseInt(v); });
}

function versionGTE(a, b) {
    var versionA = parseVersion(a);
    var versionB = parseVersion(b);
    if (versionA[0] > versionB[0]) return true;
    if (versionA[0] < versionB[0]) return false;
    return versionA[1] >= versionB[1];
}

function ShellVideo(options) {
    options = options || {};

    var ipc = options.shellTransport;
    // This visit's link to the app-lifetime owner of the shell IPC. Nothing
    // here subscribes to the transport: mpv's events reach this instance only
    // while it is the attached player (see ShellChannel).
    var channel = ShellChannel.of(ipc);
    // This visit's handle on the channel, and the gate on driving the one
    // shared mpv: `drive` sends a command/prop ONLY while this visit is the
    // attached owner. A superseded or destroyed visit resets its own state and
    // emits its own prop updates (below), but must send nothing to mpv, or its
    // teardown `stop` would halt the visit that took over. The handle is
    // attached at the END of construction (see `channel.attach`); during
    // construction this visit is not yet the owner, so its initial stop is not
    // driven (the next load's `loadfile replace` resets mpv anyway).
    var attachment = { onPropChange: onPropChange, onEndFile: onEndFile };
    function drive() {
        if (!channel.isAttached(attachment)) {
            return;
        }
        ipc.send.apply(ipc, arguments);
    }
    var observedProps = {};
    var props = {};
    // `buffering` is the OR of two independent mpv signals; track them
    // separately so one going false cannot clobber the other being true
    // (mpv interleaves `seeking=true` with `paused-for-cache=false` while
    // seeking into a not-yet-downloaded torrent region, which used to hide
    // the loading overlay and leave a black screen for the whole stall).
    var stall = { 'seeking': false, 'paused-for-cache': false };
    var stremioProps = {};
    Object.keys(stremioToMPVProps).forEach(function(key) {
        if(stremioToMPVProps[key]) {
            stremioProps[stremioToMPVProps[key]] = key;
        }
    });
    // Which load is current. Every load and unload moves it on, so a load
    // whose handshake answers after it was superseded (another load, an
    // unload, destroy) is dropped instead of reaching mpv late.
    var loadSeq = 0;
    // The loadfile in flight, as the shell will name it on its END_FILE:
    // { id, fallback }. `fallback` is the same argv with the stream's http url,
    // armed only when this loadfile went out as rillio:// (the byte plane
    // refuses a torrent its engine does not have yet, at once), so that
    // refusal retries ONCE over the server route. It belongs to THIS loadfile:
    // an END_FILE carrying another load's id (older, or from a visit before)
    // can neither spend it nor be retried with it, and is not this load's
    // error or end at all.
    var currentLoad = null;
    command('unload');

    drive('mpv-command', ['stop']);

    var events = new EventEmitter();
    var destroyed = false;
    var stream = null;

    var avgDuration = 0;
    var minClipDuration = 30;

    function setBackground(visible) {
        // This is a bit of a hack but there is no better way so far
        var bg = visible ? '' : 'transparent';
        for(var container = options.containerElement; container; container = container.parentElement) {
            container.style.background = bg;
        }
        if (((window || {}).document || {}).getElementsByTagName) {
            var body = window.document.getElementsByTagName('body');
            if ((body || [])[0]) {
                body[0].style.background = bg;
            }
        }
    }
    function logProp(args) {
        // eslint-disable-next-line no-console
        console.log(args.name+': '+args.data);
    }
    function embeddedProp(args) {
        return args.data && args.data !== 'no' ? 'EMBEDDED_' + args.data.toString() : null;
    }

    var last_time = 0;
    function onPropChange(args) {
        switch (args.name) {
            case 'mpv-version':
                props[args.name] = logProp(args);
                break;
            case 'ffmpeg-version': {
                props[args.name] = logProp(args);
                break;
            }
            case 'duration': {
                var intDuration = args.data | 0;
                // Accumulate average duration over time. if it is greater than minClipDuration
                // and equal to the currently reported duration, it is returned as video length.
                // If the reported duration changes over time the average duration is always
                // smaller than the currently reported one so we set the video length to 0 as
                // this is a live stream.
                props[args.name] = args.data >= minClipDuration && (!avgDuration || intDuration === avgDuration) ? Math.round(args.data * 1000) : null;
                // The average duration is calculated using right bit shifting by one of the sum of
                // the previous average and the currently reported value. This method is not very precise
                // as we get integer value but we avoid floating point errors. JS uses 32 bit values
                // for bitwise maths so the maximum supported video duration is 1073741823 (2 ^ 30 - 1)
                // which is around 34 years of playback time.
                avgDuration = avgDuration ? (avgDuration + intDuration) >> 1 : intDuration;
                props.loaded = intDuration > 0;
                if(props.loaded) {
                    setBackground(false);
                    onPropChanged('loaded');
                }
                break;
            }
            case 'time-pos': {
                props[args.name] = Math.round(args.data*1000);
                break;
            }
            case 'sub-scale': {
                props[args.name] = Math.round(args.data / SUBS_SCALE_FACTOR);
                break;
            }
            case 'sub-pos': {
                props[args.name] = 100 - args.data;
                break;
            }
            case 'sub-delay':
            case 'audio-delay': {
                props[args.name] = Math.round(args.data*1000);
                break;
            }
            case 'volume': {
                if (typeof args.data === 'number' && isFinite(args.data)) {
                    props[args.name] = args.data;
                    onPropChanged('volume');
                }
                break;
            }
            case 'paused-for-cache':
            case 'seeking':
            {
                stall[args.name] = args.data === true;
                var buffering = stall['seeking'] || stall['paused-for-cache'];
                if(props.buffering !== buffering) {
                    props.buffering = buffering;
                    onPropChanged('buffering');
                }
                break;
            }
            case 'demuxer-cache-time': {
                var cacheTime = args.data || 0;
                props[args.name] = cacheTime > 0 ? Math.floor(cacheTime * 1000) : null;
                onPropChanged('buffered');
                break;
            }
            // The playing audio and subtitle tracks are read from
            // `track-list` below, never from `aid` / `sid`: mpv reports an
            // observed property only when it changes, and the web sets both
            // itself (which sets mpv's option), so the next file of the same
            // layout keeps the same id and mpv says nothing. The web's copy,
            // reset on unload, then stayed null while that track played ("No
            // audio track is selected"; tests/shellVideoAudioTrack.spec.js).
            case 'aid':
            case 'sid':
                return;
            case 'vid': {
                props[args.name] = embeddedProp(args);
                break;
            }
            case 'video-params': {
                props[args.name] = args.data;
                var params = args.data || {};
                var gamma = typeof params.gamma === 'string' ? params.gamma : null;
                if (gamma === 'pq' || gamma === 'hlg') {
                    props.hdrInfo = {
                        gamma: gamma,
                        primaries: typeof params.primaries === 'string' ? params.primaries : null,
                        maxCll: typeof params['max-cll'] === 'number' ? params['max-cll'] : null,
                        maxLuma: typeof params['max-luma'] === 'number' ? params['max-luma'] : null,
                    };
                } else {
                    props.hdrInfo = null;
                }
                onPropChanged('hdrInfo');
                var aspect = pictureAspectOf(params);
                if (aspect !== (props.pictureAspect || null)) {
                    props.pictureAspect = aspect;
                    onPropChanged('pictureAspect');
                }
                break;
            }
            // In that case onPropChanged() is manually invoked as track-list contains all
            // the tracks but we have different event for each track type
            case 'track-list': {
                // The tracks and the playing one of each kind, from the one
                // source (embeddedTracks says why).
                var audio = embeddedTracks(args.data, 'audio', function(x, index) {
                    return { lang: x.lang === undefined ? 'Track' + (index + 1) : x.lang };
                });
                props.aid = audio.selectedId;
                props.audioTracks = audio.tracks;
                onPropChanged('audioTracks');
                onPropChanged('selectedAudioTrackId');

                var subtitles = embeddedTracks(args.data, 'sub', function(x, index) {
                    return {
                        lang: x.lang === undefined ? 'Track ' + (index + 1) : x.lang,
                        // The raw title and the SDH flag (mpv >= 0.37)
                        // describe the track for the per-series subtitle
                        // choice (routes/Player/subtitleChoice.js): the
                        // label is empty for a track with no language,
                        // which is exactly when the title is all there is
                        // to match on.
                        title: typeof x.title === 'string' ? x.title : null,
                        hearingImpaired: x['hearing-impaired'] === true,
                    };
                });
                props.sid = subtitles.selectedId;
                props.subtitlesTracks = subtitles.tracks;
                onPropChanged('subtitlesTracks');
                onPropChanged('selectedSubtitlesTrackId');
                break;
            }
            // Chapters power the skip-intro pill (a chapter named "Opening"/
            // "Ending" is the most reliable segment source when present) and any
            // future chapter markers on the seek bar. mpv reports seconds;
            // everything time-shaped crossing this bridge is milliseconds.
            case 'chapter-list': {
                props[args.name] = (Array.isArray(args.data) ? args.data : [])
                    .map(function(x, index) {
                        return {
                            title: typeof x.title === 'string' ? x.title : 'Chapter ' + (index + 1),
                            time: typeof x.time === 'number' && isFinite(x.time) ? Math.round(x.time * 1000) : 0,
                        };
                    });
                break;
            }
            default: {
                props[args.name] = args.data;
                break;
            }
        }

        // Cap time update to update only when a second passes
        var current_time = args.name === 'time-pos' ? Math.floor(props['time-pos'] / 1000) : null;
        if((!current_time || last_time !== current_time)&& stremioProps[args.name]) {
            if(current_time) {
                last_time = current_time;
            }
            onPropChanged(stremioProps[args.name]);
        }
    }
    // Send a loadfile as a new load: the shell maps the mpv playlist entry it
    // creates to `id` and puts that id on the entry's END_FILE.
    function startLoad(loadfileArgs, fallback) {
        currentLoad = { id: channel.nextLoadId(), fallback: fallback };
        drive('mpv-command', loadfileArgs, { loadId: currentLoad.id });
    }
    function onEndFile(args) {
        // Another load's end: an older loadfile (superseded by a reload or an
        // unload before mpv got to end it) or a previous visit's. Not this
        // load's error, nor its end, and never a reason to spend its retry.
        // This used to be decided by nothing: one fallback slot, any END_FILE
        // (measured 2026-10-28: an unload between a rillio:// loadfile and its
        // immediate refusal emptied the slot, and that superseded END_FILE
        // showed the error screen over a stream that was fine).
        if (currentLoad === null || args.loadId !== currentLoad.id) {
            return;
        }
        // A playlist url ended by expanding into its entries: the shell carries
        // this load's id over to them, so the load is still the one playing.
        if (args.reason === 'redirect') {
            return;
        }
        var load = currentLoad;
        currentLoad = null;
        // older shells report 'other' for every non-error reason, including eof
        if (args.error) {
            if (load.fallback !== null) {
                // eslint-disable-next-line no-console
                console.warn('ShellVideo: rillio:// load failed (' + String(args.error) + '), retrying over http');
                startLoad(load.fallback, null);
                drive('mpv-set-prop', ['pause', false]);
                return;
            }
            // mpv reports a bare string ("loading failed"). Playback cannot
            // continue, so mark it critical: the player then shows its full
            // error screen (and can ask the streaming server for the real
            // cause) instead of a vague toast over a black screen.
            onError({
                critical: true,
                message: String(args.error),
                error: args.error,
            });
        } else if (!args.reason || args.reason === 'eof' || args.reason === 'other') {
            if (!isKnownEarlyEof()) onEnded();
        }
    }

    function getProp(propName) {
        if (propName === 'hdrInfo') return props.hdrInfo || null;
        if (propName === 'videoScale') return props.videoScale || 'contain';
        if (propName === 'pictureAspect') return props.pictureAspect || null;
        if(stremioToMPVProps[propName]) return props[stremioToMPVProps[propName]];
        // eslint-disable-next-line no-console
        console.log('Unsupported prop requested', propName);
        return null;
    }
    function onError(error) {
        events.emit('error', error);
        if (error.critical) {
            command('unload');
        }
    }
    function onEnded() {
        events.emit('ended');
    }
    function isKnownEarlyEof() {
        var time = props['time-pos'];
        var duration = props.duration;
        return typeof time === 'number' &&
            isFinite(time) &&
            typeof duration === 'number' &&
            isFinite(duration) &&
            time + EOF_END_TOLERANCE < duration;
    }
    function onPropChanged(propName) {
        if (observedProps[propName]) {
            events.emit('propChanged', propName, getProp(propName));
        }
    }
    function observeProp(propName) {
        events.emit('propValue', propName, getProp(propName));
        observedProps[propName] = true;
    }
    function setProp(propName, propValue) {
        switch (propName) {
            case 'paused': {
                if (stream !== null) {
                    drive('mpv-set-prop', ['pause', propValue]);
                    // Reflect the new state immediately instead of waiting for the
                    // mpv -> IPC round-trip (like volume/muted/videoScale below do).
                    // Otherwise the play/pause icon and the controls auto-hide
                    // (which keys off `paused`) lag ~200-300ms behind the click.
                    // mpv re-emits the observed `pause` prop, so this self-corrects.
                    props.pause = propValue;
                    onPropChanged('paused');
                }

                break;
            }
            case 'time': {
                if (stream !== null && propValue !== null && isFinite(propValue)) {
                    drive('mpv-set-prop', ['time-pos', propValue/1000]);
                }

                break;
            }
            case 'playbackSpeed': {
                if (stream !== null && propValue !== null && isFinite(propValue)) {
                    drive('mpv-set-prop', ['speed', propValue]);
                } else {
                    // Set too early (every load starts at 1x) or not a speed:
                    // said out loud, a remembered speed was once lost here.
                    // eslint-disable-next-line no-console
                    console.warn('ShellVideo: playback speed ' + String(propValue) + ' dropped, ' + (stream === null ? 'no file is open' : 'not a number'));
                }
                break;
            }
            case 'videoScale': {
                if (stream !== null) {
                    switch (propValue) {
                        case 'cover':
                            drive('mpv-set-prop', ['keepaspect', true]);
                            drive('mpv-set-prop', ['panscan', 1.0]);
                            break;
                        case 'fill':
                            drive('mpv-set-prop', ['keepaspect', false]);
                            drive('mpv-set-prop', ['panscan', 0.0]);
                            break;
                        default:
                            drive('mpv-set-prop', ['keepaspect', true]);
                            drive('mpv-set-prop', ['panscan', 0.0]);
                            break;
                    }
                    props.videoScale = propValue;
                    onPropChanged('videoScale');
                }
                break;
            }
            case 'volume': {
                if (stream !== null && propValue !== null && isFinite(propValue)) {
                    props.mute = false;
                    drive('mpv-set-prop', ['mute', 'no']);
                    drive('mpv-set-prop', ['volume', propValue]);
                    onPropChanged('muted');
                    onPropChanged('volume');
                }
                break;
            }
            case 'muted': {
                if (stream !== null) {
                    drive('mpv-set-prop', ['mute', propValue ? 'yes' : 'no']);
                    props.mute = propValue;
                    onPropChanged('muted');
                }
                break;
            }
            case 'selectedAudioTrackId': {
                if (stream !== null) {
                    var actualId = propValue.slice('EMBEDDED_'.length);
                    drive('mpv-set-prop', ['aid', actualId]);
                }
                break;
            }
            case 'selectedSubtitlesTrackId': {
                if (stream !== null) {
                    if(propValue) {
                        var actualId = propValue.slice('EMBEDDED_'.length);
                        drive('mpv-set-prop', ['sid', actualId]);
                        events.emit('subtitlesTrackLoaded', propValue);
                    } else {
                        // turn off subs
                        drive('mpv-set-prop', ['sid', 'no']);
                        props.sid = null;
                    }
                }
                onPropChanged('selectedSubtitlesTrackId');
                break;
            }
            case 'subtitlesSize': {
                drive('mpv-set-prop', [stremioToMPVProps[propName], propValue * SUBS_SCALE_FACTOR]);
                break;
            }
            case 'subtitlesDelay':
            case 'audioDelay': {
                // The web keeps delays in MILLISECONDS (the observe handler above
                // converts mpv's seconds the same way); mpv wants seconds. Sending
                // the raw value here would have set a 250ms nudge to 250 SECONDS,
                // which is why embedded-track delay was never wired before.
                if (propValue !== null && isFinite(propValue)) {
                    drive('mpv-set-prop', [stremioToMPVProps[propName], propValue / 1000]);
                }
                break;
            }
            case 'subtitlesOffset': {
                drive('mpv-set-prop', [stremioToMPVProps[propName], 100 - propValue]);
                break;
            }
            case 'subtitlesTextColor':
            case 'subtitlesBackgroundColor':
            case 'subtitlesOutlineColor':
            {
                // MPV accepts color in #AARRGGBB
                var argb = propValue.replace(/^#(\w{6})(\w{2})$/, '#$2$1');
                drive('mpv-set-prop', [stremioToMPVProps[propName], argb]);
                break;
            }
            default: {
                // eslint-disable-next-line no-console
                console.log('Unhandled setProp for', propName);
            }
        }
    }
    function command(commandName, commandArgs) {
        switch (commandName) {
            case 'load': {
                command('unload');
                var thisLoad = loadSeq;
                if (commandArgs && commandArgs.stream && typeof commandArgs.stream.url === 'string') {
                    // The handshake is mpv's answer to the channel's observes:
                    // if that answer never comes, the player must not sit
                    // blank. THIS load fails with the error screen; the wait
                    // is this load's own, and the next load asks again
                    // (ShellChannel `awaitHandshake`).
                    channel.awaitHandshake(LOAD_HANDSHAKE_TIMEOUT).then(function (handshake) {
                        if (destroyed || thisLoad !== loadSeq) {
                            return;
                        }
                        var mpvVersion = handshake[0];
                        var streamCbAvailable = handshake[1];
                        stream = commandArgs.stream;
                        onPropChanged('stream');

                        // What mpv is asked to open. `stream.url` (the http form)
                        // stays the stream's public identity - the thumbnail
                        // shadow, the subtitle routes and the cast gate all read
                        // it - and only the loadfile target moves to the
                        // in-process byte plane.
                        var loadURL = stream.url;
                        if (streamCbAvailable) {
                            var bytePlane = bytePlaneUrl(stream);
                            if (bytePlane !== null) {
                                loadURL = bytePlane;
                            }
                        }

                        var subAssOverride = commandArgs.assSubtitlesStyling ? 'strip' : 'no';
                        drive('mpv-set-prop', ['sub-ass-override', subAssOverride]);

                        var gpuProcessing = !!commandArgs.gpuVideoProcessing &&
                            !!commandArgs.hardwareDecoding;

                        // Hardware decoding
                        var hwdecValue = commandArgs.hardwareDecoding ? (gpuProcessing ? 'd3d11va' : 'auto-copy') : 'no';
                        drive('mpv-set-prop', ['hwdec', hwdecValue]);

                        // GPU video processing
                        if (typeof commandArgs.gpuVideoProcessing === 'boolean') {
                            drive('mpv-set-gpu-video-processing', gpuProcessing);
                        }

                        // Video output
                        var videoOutput = commandArgs.platform === 'windows' ? (commandArgs.videoMode === null ? 'gpu-next' : 'gpu') : 'libmpv';
                        drive('mpv-set-prop', ['vo', videoOutput]);

                        var separateWindow = options.mpvSeparateWindow ? 'yes' : 'no';
                        drive('mpv-set-prop', ['osc', separateWindow]);
                        drive('mpv-set-prop', ['input-default-bindings', separateWindow]);
                        drive('mpv-set-prop', ['input-vo-keyboard', separateWindow]);

                        var startAt = Math.floor(parseInt(commandArgs.time, 10) / 1000) || 0;
                        var loadfileArgs;
                        if (startAt !== 0) {
                            if (versionGTE(mpvVersion, '0.39')) {
                                loadfileArgs = ['loadfile', loadURL, 'replace', '-1', 'start=+' + startAt];
                            } else {
                                loadfileArgs = ['loadfile', loadURL, 'replace', 'start=+' + startAt];
                            }
                        } else {
                            loadfileArgs = ['loadfile', loadURL];
                        }
                        startLoad(loadfileArgs, loadURL !== stream.url ?
                            loadfileArgs.map(function(arg) { return arg === loadURL ? stream.url : arg; })
                            :
                            null);
                        drive('mpv-set-prop', ['sid', 'no']);
                        drive('mpv-set-prop', ['pause', false]);
                        drive('mpv-set-prop', ['speed', props.speed]);
                        if (props.aid) {
                            if (typeof props.aid === 'string' && props.aid.startsWith('EMBEDDED_')) {
                                drive('mpv-set-prop', ['aid', props.aid.slice('EMBEDDED_'.length)]);
                            } else {
                                drive('mpv-set-prop', ['aid', props.aid]);
                            }
                        }
                        drive('mpv-set-prop', ['mute', 'no']);

                        onPropChanged('paused');
                        onPropChanged('time');
                        onPropChanged('duration');
                        onPropChanged('buffering');
                        onPropChanged('buffered');
                        onPropChanged('muted');
                        onPropChanged('subtitlesTracks');
                        onPropChanged('selectedSubtitlesTrackId');
                    }, function (timedOut) {
                        // A late answer starts nothing behind this error: the
                        // load is moved on, so its `then` above finds it stale.
                        if (destroyed || thisLoad !== loadSeq) {
                            return;
                        }
                        loadSeq++;
                        onError(Object.assign({}, ERROR.STREAM_FAILED_TO_LOAD, {
                            critical: true,
                            message: timedOut.message,
                            stream: commandArgs.stream
                        }));
                    });
                } else {
                    onError(Object.assign({}, ERROR.UNSUPPORTED_STREAM, {
                        critical: true,
                        stream: commandArgs ? commandArgs.stream : null
                    }));
                }
                break;
            }
            case 'unload': {
                loadSeq++;
                currentLoad = null;
                props = {
                    loaded: false,
                    pause: false,
                    mute: false,
                    speed: 1,
                    subtitlesTracks: [],
                    audioTracks: [],
                    'chapter-list': [],
                    buffering: false,
                    buffered: null,
                    aid: null,
                    sid: null,
                };
                stall = { 'seeking': false, 'paused-for-cache': false };
                avgDuration = 0;
                drive('mpv-command', ['stop']);
                onPropChanged('loaded');
                onPropChanged('stream');
                onPropChanged('paused');
                onPropChanged('time');
                onPropChanged('duration');
                onPropChanged('buffering');
                onPropChanged('buffered');
                onPropChanged('muted');
                onPropChanged('subtitlesTracks');
                onPropChanged('selectedSubtitlesTrackId');
                // The audio list too: the web must not read the previous
                // file's tracks until mpv reports the next one's (the
                // series' AI default picks an aid from this list).
                onPropChanged('audioTracks');
                onPropChanged('selectedAudioTrackId');
                onPropChanged('chapters');
                onPropChanged('pictureAspect');
                setBackground(true);
                break;
            }
            case 'destroy': {
                command('unload');
                destroyed = true;
                channel.detach(attachment);
                events.removeAllListeners();
                break;
            }
        }
    }

    // Become the owner now that this visit is fully built. Attaching detaches
    // the previous visit, so from here its teardown drives nothing (see `drive`).
    channel.attach(attachment);

    this.on = function (eventName, listener) {
        if (destroyed) {
            throw new Error('Video is destroyed');
        }

        events.on(eventName, listener);
    };
    this.dispatch = function (action) {
        if (destroyed) {
            throw new Error('Video is destroyed');
        }

        if (action) {
            action = deepFreeze(cloneDeep(action));
            switch (action.type) {
                case 'observeProp': {
                    observeProp(action.propName);
                    break;
                }
                case 'setProp': {
                    setProp(action.propName, action.propValue);
                    return;
                }
                case 'command': {
                    command(
                        action.commandName,
                        action.commandArgs
                    );
                    return;
                }
            }
        }
    };
}
ShellVideo.canPlayStream = function() {
    return Promise.resolve(true);
};

ShellVideo.canPlayWithoutStreamingServer = true;

ShellVideo.manifest = {
    name: 'ShellVideo',
    external: false,
    props: Object.keys(stremioToMPVProps),
    commands: ['load', 'unload', 'destroy'],
    events: [
        'propValue',
        'propChanged',
        'ended',
        'error',
        'subtitlesTrackLoaded',
    ],
};

module.exports = ShellVideo;
