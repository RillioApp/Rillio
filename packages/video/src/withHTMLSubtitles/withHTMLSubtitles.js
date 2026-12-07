var EventEmitter = require('eventemitter3');
var cloneDeep = require('lodash.clonedeep');
var deepFreeze = require('deep-freeze');
var Color = require('color');
var ERROR = require('../error');
var binarySearchUpperBound = require('./binarySearchUpperBound');
var subtitlesParser = require('./subtitlesParser');
var subtitlesRenderer = require('./subtitlesRenderer');
var subtitlesConverter = require('./subtitlesConverter');
var subtitleBox = require('./subtitleBox');

// The cue's font size: `size` / 25 vmin, in whole vmin (100 is 4 vmin), and
// larger on a 720p screen.
var SIZE_PER_VMIN = 25;
var SCREEN_720P_FONT_SCALE = 1.538;

// Subtitle text (SRT or WebVTT) to cues. The converter is synchronous and may
// throw; starting from a resolved promise turns a throw into a rejection, so
// every caller handles a bad file in its own catch. A generated (AI) track may
// be empty: it has no lines until the recognizer sends its first.
function textToCues(text, track) {
    return Promise.resolve(text)
        .then(subtitlesConverter.convert)
        .then(function(vtt) {
            return subtitlesParser.parse(vtt, { allowEmpty: Boolean(track && track.generated) });
        });
}

function withHTMLSubtitles(Video) {
    function VideoWithHTMLSubtitles(options) {
        options = options || {};

        var video = new Video(options);
        video.on('error', onVideoError);
        video.on('propValue', onVideoPropEvent.bind(null, 'propValue'));
        video.on('propChanged', onVideoPropEvent.bind(null, 'propChanged'));
        Video.manifest.events
            .filter(function(eventName) {
                return !['error', 'propValue', 'propChanged'].includes(eventName);
            })
            .forEach(function(eventName) {
                video.on(eventName, onOtherVideoEvent(eventName));
            });

        var containerElement = options.containerElement;
        if (!(containerElement instanceof HTMLElement)) {
            throw new Error('Container element required to be instance of HTMLElement');
        }

        var subtitlesElement = document.createElement('div');
        subtitlesElement.style.position = 'absolute';
        subtitlesElement.style.right = '0';
        subtitlesElement.style.bottom = '0';
        subtitlesElement.style.left = '0';
        subtitlesElement.style.zIndex = '1';
        subtitlesElement.style.textAlign = 'center';
        // Text only: re-rendered cue nodes under a resting pointer fire
        // mouseover, which the player reads as activity, so the controls never
        // faded while the pointer sat on a line.
        subtitlesElement.style.pointerEvents = 'none';
        containerElement.style.position = 'relative';
        containerElement.style.zIndex = '0';
        containerElement.appendChild(subtitlesElement);

        var videoElement = containerElement.querySelector('video');
        var nativeTextTrack = null;
        var syntheticNativeTextTracks = [];

        function createNativeTrack() {
            removeNativeTrack();
            if (cuesByTime === null || selectedTrackId === null) return false;
            var selectedTrack = tracks.find(function(track) { return track.id === selectedTrackId; });
            if (!selectedTrack) return false;
            var delayMs = delay || 0;
            nativeTextTrack = videoElement.addTextTrack('subtitles', selectedTrack.label || selectedTrack.lang, selectedTrack.lang || '');
            syntheticNativeTextTracks.push(nativeTextTrack);
            cuesByTime.times.forEach(function(time) {
                cuesByTime[time].forEach(function(cue) {
                    if (cue.startTime !== time) return;
                    var start = (cue.startTime + delayMs) / 1000;
                    var end = (cue.endTime + delayMs) / 1000;
                    if (start < 0) start = 0;
                    if (end <= start) return;
                    nativeTextTrack.addCue(new VTTCue(start, end, cue.text));
                });
            });
            nativeTextTrack.mode = 'showing';
            return true;
        }
        function removeNativeTrack() {
            if (nativeTextTrack !== null) {
                nativeTextTrack.mode = 'disabled';
                nativeTextTrack = null;
            }
        }
        function isNativeTextTrack(track) {
            return syntheticNativeTextTracks.includes(track);
        }
        function getEmbeddedTrackIndex(trackId) {
            if (typeof trackId !== 'string' || !trackId.startsWith('EMBEDDED_')) {
                return null;
            }
            var index = parseInt(trackId.replace('EMBEDDED_', ''), 10);
            return isNaN(index) ? null : index;
        }
        function isWebkitDisplayingFullscreen() {
            return videoElement && videoElement.webkitDisplayingFullscreen === true;
        }
        function onWebkitBeginFullscreen() {
            createNativeTrack();
            subtitlesElement.style.display = 'none';
        }
        function onWebkitEndFullscreen() {
            removeNativeTrack();
            subtitlesElement.style.display = '';
        }
        // The AI track's lines wrap in a box that follows the picture as shown
        // (subtitleBox): its aspect comes from the player (the shell's
        // `pictureAspect`) or, with an HTML video, from the element; a resize
        // of the window or of the picture lays the shown cues out again.
        // Other tracks keep the full width (their lines are the author's).
        var pictureAspect = null;
        var videoScale = 'contain';
        function shownPictureAspect() {
            if (pictureAspect !== null) {
                return pictureAspect;
            }
            if (videoElement && videoElement.videoWidth > 0 && videoElement.videoHeight > 0) {
                return videoElement.videoWidth / videoElement.videoHeight;
            }
            return null;
        }
        function boxWidth() {
            return subtitleBox.subtitleBoxWidth({ width: containerElement.clientWidth, height: containerElement.clientHeight }, shownPictureAspect(), videoScale);
        }
        function cueFontVmin() {
            return Math.floor((size / SIZE_PER_VMIN) * (window.screen720p ? SCREEN_720P_FONT_SCALE : 1));
        }
        // What the AI track is laid out to (`extraSubtitlesFit`): the width a
        // line may take in the box and the cue's font as a CSS font, so the
        // layout measures its lines as they will be drawn (subtitleLayout.js
        // `fit`) and the browser never wraps one. Null without a box.
        var fit = null;
        function updateFit() {
            if (destroyed) {
                return;
            }
            var box = boxWidth();
            var fontPx = cueFontVmin() * Math.min(window.innerWidth, window.innerHeight) / 100;
            var next = null;
            if (box !== null && fontPx > 0) {
                var style = window.getComputedStyle(subtitlesElement);
                next = {
                    room: subtitleBox.textRoom(box, fontPx),
                    font: style.fontStyle + ' ' + style.fontWeight + ' ' + fontPx + 'px ' + style.fontFamily
                };
            }
            var same = next === null ? fit === null : fit !== null && fit.room === next.room && fit.font === next.font;
            if (!same) {
                fit = next;
                onPropChanged('extraSubtitlesFit');
            }
        }
        function onBoxResize() {
            forceRender = true;
            updateFit();
        }
        window.addEventListener('resize', onBoxResize);
        // The player area can change size with the window unchanged (the
        // page's layout); where the browser can tell, that is a resize too.
        var areaObserver = typeof ResizeObserver === 'function' ? new ResizeObserver(onBoxResize) : null;
        if (areaObserver !== null) {
            areaObserver.observe(containerElement);
        }
        if (videoElement) {
            videoElement.addEventListener('webkitbeginfullscreen', onWebkitBeginFullscreen);
            videoElement.addEventListener('webkitendfullscreen', onWebkitEndFullscreen);
            videoElement.addEventListener('resize', onBoxResize);
        }

        var videoState = {
            time: null,
            paused: false,
            buffering: false,
            lastSyncAt: null,
            playbackSpeed: 1
        };
        var rafId = null;
        var lastTimeIndex = null;
        var forceRender = false;
        var cuesByTime = null;
        // The box (extraSubtitlesFit) the shown cues were laid out for: an AI
        // track's `fit` from setGeneratedSubtitles, null for any other track.
        var shownLaidOutFor = null;
        var events = new EventEmitter();
        var destroyed = false;
        var tracks = [];
        var selectedTrackId = null;
        var delay = null;
        var size = 100;
        var offset = 0;
        var textColor = 'rgb(255, 255, 255)';
        var backgroundColor = 'rgba(0, 0, 0, 0)';
        var outlineColor = 'rgb(34, 34, 34)';
        var opacity = 1;

        var observedProps = {
            extraSubtitlesTracks: false,
            selectedExtraSubtitlesTrackId: false,
            extraSubtitlesDelay: false,
            extraSubtitlesSize: false,
            extraSubtitlesOffset: false,
            extraSubtitlesTextColor: false,
            extraSubtitlesBackgroundColor: false,
            extraSubtitlesOutlineColor: false,
            extraSubtitlesOpacity: false,
            extraSubtitlesFit: false
        };

        function getCurrentTime() {
            if (videoState.time === null || !isFinite(videoState.time)) {
                return null;
            }
            if (videoState.paused || videoState.buffering || videoState.lastSyncAt === null) {
                return videoState.time;
            }
            return videoState.time + (Date.now() - videoState.lastSyncAt) * videoState.playbackSpeed;
        }
        function startRenderLoop() {
            if (rafId !== null) {
                return;
            }
            (function loop() {
                renderSubtitles();
                rafId = requestAnimationFrame(loop);
            })();
        }
        function stopRenderLoop() {
            if (rafId !== null) {
                cancelAnimationFrame(rafId);
                rafId = null;
            }
        }
        function renderSubtitles() {
            var time = getCurrentTime();

            if (cuesByTime === null || time === null) {
                if (lastTimeIndex !== null) {
                    while (subtitlesElement.hasChildNodes()) {
                        subtitlesElement.removeChild(subtitlesElement.lastChild);
                    }
                    lastTimeIndex = null;
                }
                forceRender = false;
                return;
            }

            var timeIndex = binarySearchUpperBound(cuesByTime.times, time - delay);
            if (timeIndex === lastTimeIndex && !forceRender) {
                return;
            }
            lastTimeIndex = timeIndex;
            forceRender = false;

            while (subtitlesElement.hasChildNodes()) {
                subtitlesElement.removeChild(subtitlesElement.lastChild);
            }

            if (timeIndex === -1) {
                return;
            }

            subtitlesElement.style.bottom = offset + '%';
            subtitlesElement.style.opacity = opacity;
            var generated = tracks.some(function(track) { return track.id === selectedTrackId && track.generated; });
            var box = generated ? boxWidth() : null;
            subtitlesRenderer.render(cuesByTime, timeIndex).forEach(function(cueNode) {
                cueNode.style.display = 'inline-block';
                cueNode.style.padding = subtitleBox.CUE_PADDING_EM + 'em';
                cueNode.style.whiteSpace = 'pre-wrap';
                if (box !== null) {
                    cueNode.style.boxSizing = 'border-box';
                    cueNode.style.maxWidth = box + 'px';
                }
                cueNode.style.fontSize = cueFontVmin() + 'vmin';
                cueNode.style.color = textColor;
                cueNode.style.backgroundColor = backgroundColor;
                cueNode.style.textShadow = '-0.15rem -0.15rem 0.15rem ' + outlineColor + ', 0px -0.15rem 0.15rem ' + outlineColor + ', 0.15rem -0.15rem 0.15rem ' + outlineColor + ', -0.15rem 0px 0.15rem ' + outlineColor + ', 0.15rem 0px 0.15rem ' + outlineColor + ', -0.15rem 0.15rem 0.15rem ' + outlineColor + ', 0px 0.15rem 0.15rem ' + outlineColor + ', 0.15rem 0.15rem 0.15rem ' + outlineColor;
                subtitlesElement.appendChild(cueNode);
                subtitlesElement.appendChild(document.createElement('br'));
                if (generated) {
                    checkLaidOutLines(cueNode);
                }
            });
        }
        // The AI track is laid out to the box by a canvas measure
        // (extraSubtitlesFit); the page must draw each cue on the lines it
        // was laid out on. When it does not, the measure and the page
        // disagree (a font, a zoom, a rounding), and that is reported loudly
        // rather than shown as a third line nobody counted.
        function checkLaidOutLines(cueNode) {
            // Only cues laid out for the box shown now: during a resize the
            // renderer takes the new box at once while the layout waits for
            // it to settle, and the old layout in the new box is no fault.
            var laidFor = shownLaidOutFor;
            if (laidFor === null || fit === null || laidFor.room !== fit.room || laidFor.font !== fit.font) {
                return;
            }
            var range = document.createRange();
            range.selectNodeContents(cueNode);
            var shown = subtitleBox.renderedLines(range.getClientRects());
            var laid = cueNode.textContent.split('\n').length;
            if (shown !== laid) {
                console.error('withHTMLSubtitles: an AI subtitle laid out on ' + laid + ' lines is shown on ' + shown + ' (fit ' + JSON.stringify(fit) + '): ' + JSON.stringify(cueNode.textContent));
            }
        }
        function onVideoError(error) {
            events.emit('error', error);
            if (error.critical) {
                command('unload');
            }
        }
        function onVideoPropEvent(eventName, propName, propValue) {
            switch (propName) {
                case 'time': {
                    videoState.time = propValue;
                    videoState.lastSyncAt = Date.now();
                    break;
                }
                case 'paused': {
                    if (propValue && !videoState.paused && !videoState.buffering && videoState.lastSyncAt !== null && videoState.time !== null) {
                        videoState.time = videoState.time + (Date.now() - videoState.lastSyncAt) * videoState.playbackSpeed;
                        videoState.lastSyncAt = Date.now();
                    } else if (!propValue && videoState.paused) {
                        videoState.lastSyncAt = Date.now();
                    }
                    videoState.paused = propValue;
                    break;
                }
                case 'buffering': {
                    if (propValue && !videoState.buffering && !videoState.paused && videoState.lastSyncAt !== null && videoState.time !== null) {
                        videoState.time = videoState.time + (Date.now() - videoState.lastSyncAt) * videoState.playbackSpeed;
                        videoState.lastSyncAt = Date.now();
                    } else if (!propValue && videoState.buffering) {
                        videoState.lastSyncAt = Date.now();
                    }
                    videoState.buffering = propValue;
                    break;
                }
                case 'playbackSpeed': {
                    if (propValue !== null && isFinite(propValue)) {
                        if (!videoState.paused && !videoState.buffering && videoState.lastSyncAt !== null && videoState.time !== null) {
                            videoState.time = videoState.time + (Date.now() - videoState.lastSyncAt) * videoState.playbackSpeed;
                            videoState.lastSyncAt = Date.now();
                        }
                        videoState.playbackSpeed = propValue;
                    }
                    break;
                }
                case 'pictureAspect': {
                    pictureAspect = typeof propValue === 'number' && propValue > 0 ? propValue : null;
                    forceRender = true;
                    updateFit();
                    break;
                }
                case 'videoScale': {
                    videoScale = typeof propValue === 'string' ? propValue : 'contain';
                    forceRender = true;
                    updateFit();
                    break;
                }
            }

            events.emit(eventName, propName, getProp(propName, propValue));

            if (propName === 'selectedSubtitlesTrackId' && propValue !== null && selectedTrackId !== null && nativeTextTrack === null) {
                setProp('selectedExtraSubtitlesTrackId', null);
            }
        }
        function onOtherVideoEvent(eventName) {
            return function() {
                events.emit.apply(events, [eventName].concat(Array.from(arguments)));
            };
        }
        function onPropChanged(propName) {
            if (observedProps[propName]) {
                events.emit('propChanged', propName, getProp(propName, null));
            }
        }
        function onError(error) {
            events.emit('error', error);
            if (error.critical) {
                command('unload');
                video.dispatch({ type: 'command', commandName: 'unload' });
            }
        }
        function getProp(propName, videoPropValue) {
            switch (propName) {
                case 'extraSubtitlesTracks': {
                    if (destroyed) {
                        return [];
                    }

                    return tracks.slice();
                }
                case 'selectedExtraSubtitlesTrackId': {
                    if (destroyed) {
                        return null;
                    }

                    return selectedTrackId;
                }
                case 'extraSubtitlesDelay': {
                    if (destroyed) {
                        return null;
                    }

                    return delay;
                }
                case 'extraSubtitlesSize': {
                    if (destroyed) {
                        return null;
                    }

                    return size;
                }
                case 'extraSubtitlesOffset': {
                    if (destroyed) {
                        return null;
                    }

                    return offset;
                }
                case 'extraSubtitlesTextColor': {
                    if (destroyed) {
                        return null;
                    }

                    return textColor;
                }
                case 'extraSubtitlesBackgroundColor': {
                    if (destroyed) {
                        return null;
                    }

                    return backgroundColor;
                }
                case 'extraSubtitlesOutlineColor': {
                    if (destroyed) {
                        return null;
                    }

                    return outlineColor;
                }
                case 'extraSubtitlesOpacity': {
                    if (destroyed) {
                        return null;
                    }

                    return opacity;
                }
                case 'extraSubtitlesFit': {
                    if (destroyed) {
                        return null;
                    }

                    return fit;
                }
                case 'subtitlesTracks': {
                    if (Array.isArray(videoPropValue) && videoElement && videoElement.textTracks) {
                        return videoPropValue.filter(function(track) {
                            var index = getEmbeddedTrackIndex(track.id);
                            return index === null || !isNativeTextTrack(videoElement.textTracks[index]);
                        });
                    }

                    return videoPropValue;
                }
                case 'selectedSubtitlesTrackId': {
                    if (typeof videoPropValue === 'string' && videoElement && videoElement.textTracks) {
                        var index = getEmbeddedTrackIndex(videoPropValue);
                        return index !== null && isNativeTextTrack(videoElement.textTracks[index]) ? null : videoPropValue;
                    }

                    return videoPropValue;
                }
                default: {
                    return videoPropValue;
                }
            }
        }
        function observeProp(propName) {
            switch (propName) {
                case 'extraSubtitlesTracks':
                case 'selectedExtraSubtitlesTrackId':
                case 'extraSubtitlesDelay':
                case 'extraSubtitlesSize':
                case 'extraSubtitlesOffset':
                case 'extraSubtitlesTextColor':
                case 'extraSubtitlesBackgroundColor':
                case 'extraSubtitlesOutlineColor':
                case 'extraSubtitlesOpacity': {
                    events.emit('propValue', propName, getProp(propName, null));
                    observedProps[propName] = true;
                    return true;
                }
                case 'extraSubtitlesFit': {
                    observedProps[propName] = true;
                    updateFit();
                    events.emit('propValue', propName, getProp(propName, null));
                    return true;
                }
                default: {
                    return false;
                }
            }
        }
        function setProp(propName, propValue) {
            switch (propName) {
                case 'selectedExtraSubtitlesTrackId': {
                    if (propValue !== null) {
                        video.dispatch({
                            type: 'setProp',
                            propName: 'selectedSubtitlesTrackId',
                            propValue: null,
                        });
                    }
                    if (propValue !== null && selectedTrackId === propValue) {
                        return true;
                    }
                    cuesByTime = null;
                    shownLaidOutFor = null;
                    selectedTrackId = null;
                    delay = null;
                    var selectedTrack = tracks.find(function(track) {
                        return track.id === propValue;
                    });
                    if (!selectedTrack) {
                        stopRenderLoop();
                    }
                    if (selectedTrack) {
                        selectedTrackId = selectedTrack.id;
                        delay = 0;

                        function getSubtitlesData(track, isFallback) {
                            var url = isFallback ? track.fallbackUrl : track.url;

                            if (typeof url === 'string') {
                                return fetch(url)
                                    .then(function(resp) {
                                        if (resp.ok) {
                                            return resp.text();
                                        }

                                        throw new Error(resp.status + ' (' + resp.statusText + ')');
                                    });
                            }

                            if (track.buffer instanceof ArrayBuffer) {
                                try {
                                    const uInt8Array = new Uint8Array(track.buffer);
                                    const text = new TextDecoder().decode(uInt8Array);
                                    return Promise.resolve(text);
                                } catch(e) {
                                    return Promise.reject(e);
                                }
                            }

                            return Promise.reject('No `url` or `buffer` field available for this track');
                        }

                        function loadSubtitles(track, isFallback) {
                            // Read with the buffer: the box this text was laid out for.
                            var laidFor = track.generated ? track.fit : null;
                            getSubtitlesData(track, isFallback)
                                .then(function(text) {
                                    return textToCues(text, track);
                                })
                                .then(function(result) {
                                    if (selectedTrackId !== selectedTrack.id) {
                                        return;
                                    }

                                    cuesByTime = result;
                                    shownLaidOutFor = laidFor;
                                    startRenderLoop();
                                    if (isWebkitDisplayingFullscreen() && nativeTextTrack === null) {
                                        createNativeTrack();
                                    }
                                    // Second argument: the track's cue intervals
                                    // (ms), the input to subtitle auto-sync.
                                    events.emit('extraSubtitlesTrackLoaded', selectedTrack, result.cues.map(function(cue) {
                                        return [cue.startTime, cue.endTime];
                                    }));
                                })
                                .catch(function(error) {
                                    if (selectedTrackId !== selectedTrack.id) {
                                        return;
                                    }

                                    if (!isFallback && typeof selectedTrack.fallbackUrl === 'string') {
                                        loadSubtitles(selectedTrack, true);
                                        return;
                                    }

                                    onError(Object.assign({}, ERROR.WITH_HTML_SUBTITLES.LOAD_FAILED, {
                                        error: error,
                                        track: selectedTrack,
                                        critical: false
                                    }));
                                });
                        }
                        loadSubtitles(selectedTrack);
                    }
                    renderSubtitles();
                    onPropChanged('selectedExtraSubtitlesTrackId');
                    onPropChanged('extraSubtitlesDelay');
                    return true;
                }
                case 'extraSubtitlesDelay': {
                    if (selectedTrackId !== null && propValue !== null && isFinite(propValue)) {
                        delay = parseInt(propValue, 10);
                        forceRender = true;
                        renderSubtitles();
                        onPropChanged('extraSubtitlesDelay');
                    }

                    return true;
                }
                case 'extraSubtitlesSize': {
                    if (propValue !== null && isFinite(propValue)) {
                        size = Math.max(0, parseInt(propValue, 10));
                        forceRender = true;
                        renderSubtitles();
                        onPropChanged('extraSubtitlesSize');
                        updateFit();
                    }

                    return true;
                }
                case 'extraSubtitlesOffset': {
                    if (propValue !== null && isFinite(propValue)) {
                        // Fractional, like mpv's sub-pos: the player glides the
                        // offset when its controls come and go, and the lift
                        // over them is a fraction of the height (parseInt
                        // stepped the glide and dropped the line by up to 1%).
                        offset = Math.max(0, Math.min(100, parseFloat(propValue)));
                        forceRender = true;
                        renderSubtitles();
                        onPropChanged('extraSubtitlesOffset');
                    }

                    return true;
                }
                case 'extraSubtitlesTextColor': {
                    if (typeof propValue === 'string') {
                        try {
                            textColor = Color(propValue).rgb().string();
                        } catch (error) {
                            // eslint-disable-next-line no-console
                            console.error('withHTMLSubtitles', error);
                        }

                        forceRender = true;
                        renderSubtitles();
                        onPropChanged('extraSubtitlesTextColor');
                    }

                    return true;
                }
                case 'extraSubtitlesBackgroundColor': {
                    if (typeof propValue === 'string') {
                        try {
                            backgroundColor = Color(propValue).rgb().string();
                        } catch (error) {
                            // eslint-disable-next-line no-console
                            console.error('withHTMLSubtitles', error);
                        }

                        forceRender = true;
                        renderSubtitles();
                        onPropChanged('extraSubtitlesBackgroundColor');
                    }

                    return true;
                }
                case 'extraSubtitlesOutlineColor': {
                    if (typeof propValue === 'string') {
                        try {
                            outlineColor = Color(propValue).rgb().string();
                        } catch (error) {
                            // eslint-disable-next-line no-console
                            console.error('withHTMLSubtitles', error);
                        }

                        forceRender = true;
                        renderSubtitles();
                        onPropChanged('extraSubtitlesOutlineColor');
                    }

                    return true;
                }
                case 'extraSubtitlesOpacity': {
                    if (typeof propValue === 'number') {
                        try {
                            opacity = Math.min(Math.max(propValue / 100, 0), 1);
                        } catch (error) {
                            // eslint-disable-next-line no-console
                            console.error('withHTMLSubtitles', error);
                        }

                        forceRender = true;
                        renderSubtitles();
                        onPropChanged('extraSubtitlesOpacity');
                    }

                    return true;
                }
                default: {
                    return false;
                }
            }
        }
        function command(commandName, commandArgs) {
            switch (commandName) {
                case 'addExtraSubtitlesTracks': {
                    if (commandArgs && Array.isArray(commandArgs.tracks)) {
                        tracks = tracks
                            .concat(commandArgs.tracks)
                            .filter(function(track, index, tracks) {
                                return track &&
                                    typeof track.id === 'string' &&
                                    typeof track.lang === 'string' &&
                                    typeof track.label === 'string' &&
                                    typeof track.origin === 'string' &&
                                    !track.embedded &&
                                    index === tracks.findIndex(function(t) { return t.id === track.id; });
                            });
                        onPropChanged('extraSubtitlesTracks');
                    }

                    return true;
                }
                case 'addLocalSubtitles': {
                    if (commandArgs && typeof commandArgs.filename === 'string' && commandArgs.buffer instanceof ArrayBuffer) {
                        var id = 'LOCAL_' + tracks
                            .filter(function(track) { return track.local; })
                            .length;

                        var track = {
                            id: id,
                            url: null,
                            buffer: commandArgs.buffer,
                            lang: 'local',
                            label: commandArgs.filename,
                            origin: 'LOCAL',
                            local: true,
                            embedded: false,
                        };

                        tracks.push(track);

                        onPropChanged('extraSubtitlesTracks');
                        events.emit('extraSubtitlesTrackAdded', track);
                    }

                    return true;
                }
                case 'setGeneratedSubtitles': {
                    // The live "Generated" track (the shell's speech recognizer): the whole
                    // VTT so far, replaced on every batch. Upserted as a buffer
                    // track so selecting it works like a local file; when it IS
                    // the selected track the cues swap in place, no reload.
                    if (commandArgs && typeof commandArgs.text === 'string') {
                        var generated = tracks.find(function(track) { return track.generated; });
                        var buffer = new TextEncoder().encode(commandArgs.text).buffer;
                        // The box the text was laid out for ({ room, font }, or
                        // null: laid out without one); kept with the buffer.
                        var laidFor = commandArgs.fit && typeof commandArgs.fit.room === 'number' && typeof commandArgs.fit.font === 'string' ?
                            { room: commandArgs.fit.room, font: commandArgs.fit.font } : null;
                        if (!generated) {
                            generated = {
                                id: 'GENERATED',
                                url: null,
                                buffer: buffer,
                                lang: typeof commandArgs.lang === 'string' ? commandArgs.lang : 'auto',
                                label: typeof commandArgs.label === 'string' ? commandArgs.label : 'Generated',
                                origin: 'GENERATED',
                                generated: true,
                                embedded: false,
                                fit: laidFor,
                            };
                            tracks.push(generated);
                            onPropChanged('extraSubtitlesTracks');
                        } else {
                            generated.buffer = buffer;
                            generated.fit = laidFor;
                            // No language (the recognizer has not settled one)
                            // is 'auto', as at creation, never the last one.
                            var lang = typeof commandArgs.lang === 'string' ? commandArgs.lang : 'auto';
                            if (generated.lang !== lang) {
                                generated.lang = lang;
                                onPropChanged('extraSubtitlesTracks');
                            }
                        }
                        if (selectedTrackId === generated.id) {
                            textToCues(commandArgs.text, generated)
                                .then(function(result) {
                                    if (selectedTrackId !== generated.id) {
                                        return;
                                    }
                                    cuesByTime = result;
                                    shownLaidOutFor = laidFor;
                                    forceRender = true;
                                    startRenderLoop();
                                })
                                .catch(function(error) {
                                    // eslint-disable-next-line no-console
                                    console.error('Generated subtitles parse failed', error);
                                });
                        }
                    }

                    return true;
                }
                case 'load': {
                    command('unload');
                    if (commandArgs.stream && Array.isArray(commandArgs.stream.subtitles)) {
                        command('addExtraSubtitlesTracks', {
                            tracks: commandArgs.stream.subtitles.map(function(track) {
                                return Object.assign({}, track, {
                                    origin: 'EXCLUSIVE',
                                    exclusive: true,
                                    embedded: false
                                });
                            })
                        });
                    }

                    return false;
                }
                case 'unload': {
                    removeNativeTrack();
                    stopRenderLoop();
                    lastTimeIndex = null;
                    cuesByTime = null;
                    shownLaidOutFor = null;
                    tracks = [];
                    selectedTrackId = null;
                    delay = null;
                    renderSubtitles();
                    onPropChanged('extraSubtitlesTracks');
                    onPropChanged('selectedExtraSubtitlesTrackId');
                    onPropChanged('extraSubtitlesDelay');
                    return false;
                }
                case 'destroy': {
                    command('unload');
                    destroyed = true;
                    window.removeEventListener('resize', onBoxResize);
                    if (areaObserver !== null) {
                        areaObserver.disconnect();
                    }
                    if (videoElement) {
                        videoElement.removeEventListener('webkitbeginfullscreen', onWebkitBeginFullscreen);
                        videoElement.removeEventListener('webkitendfullscreen', onWebkitEndFullscreen);
                        videoElement.removeEventListener('resize', onBoxResize);
                    }
                    onPropChanged('extraSubtitlesSize');
                    onPropChanged('extraSubtitlesOffset');
                    onPropChanged('extraSubtitlesTextColor');
                    onPropChanged('extraSubtitlesBackgroundColor');
                    onPropChanged('extraSubtitlesOutlineColor');
                    onPropChanged('extraSubtitlesOpacity');
                    onPropChanged('extraSubtitlesFit');
                    video.dispatch({ type: 'command', commandName: 'destroy' });
                    events.removeAllListeners();
                    containerElement.removeChild(subtitlesElement);
                    return true;
                }
                default: {
                    return false;
                }
            }
        }

        this.on = function(eventName, listener) {
            if (destroyed) {
                throw new Error('Video is destroyed');
            }

            events.on(eventName, listener);
        };
        this.dispatch = function(action) {
            if (destroyed) {
                throw new Error('Video is destroyed');
            }

            if (action) {
                action = deepFreeze(cloneDeep(action));
                switch (action.type) {
                    case 'observeProp': {
                        if (observeProp(action.propName)) {
                            return;
                        }

                        break;
                    }
                    case 'setProp': {
                        if (setProp(action.propName, action.propValue)) {
                            return;
                        }

                        break;
                    }
                    case 'command': {
                        if (command(action.commandName, action.commandArgs)) {
                            return;
                        }

                        break;
                    }
                }
            }

            video.dispatch(action);
        };
    }

    VideoWithHTMLSubtitles.canPlayStream = function(stream) {
        return Video.canPlayStream(stream);
    };

    VideoWithHTMLSubtitles.canPlayWithoutStreamingServer = Video.canPlayWithoutStreamingServer;

    VideoWithHTMLSubtitles.manifest = {
        name: Video.manifest.name + 'WithHTMLSubtitles',
        external: Video.manifest.external,
        props: Video.manifest.props.concat(['extraSubtitlesTracks', 'selectedExtraSubtitlesTrackId', 'extraSubtitlesDelay', 'extraSubtitlesSize', 'extraSubtitlesOffset', 'extraSubtitlesTextColor', 'extraSubtitlesBackgroundColor', 'extraSubtitlesOutlineColor', 'extraSubtitlesOpacity', 'extraSubtitlesFit'])
            .filter(function(value, index, array) { return array.indexOf(value) === index; }),
        commands: Video.manifest.commands.concat(['load', 'unload', 'destroy', 'addExtraSubtitlesTracks', 'addLocalSubtitles', 'setGeneratedSubtitles'])
            .filter(function(value, index, array) { return array.indexOf(value) === index; }),
        events: Video.manifest.events.concat(['propValue', 'propChanged', 'error', 'extraSubtitlesTrackLoaded', 'extraSubtitlesTrackAdded'])
            .filter(function(value, index, array) { return array.indexOf(value) === index; })
    };

    return VideoWithHTMLSubtitles;
}

module.exports = withHTMLSubtitles;
