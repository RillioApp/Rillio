// Copyright (C) 2017-2026 Smart code 203358507

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { animate } from 'motion';
import { useTranslation } from 'react-i18next';
import { CONSTANTS, onFileDrop, onShortcut, useToast } from 'rillio/common';
import { getTauri } from 'rillio/common/Platform/shell/isShell';
import { getSubtitleLayout, onSubtitleLayoutChange, type SubtitleLayout } from 'rillio/common/subtitleLayoutPrefs';
import { langMatches, pickSubtitlesTrack } from './smartTracks';
import type { AiModelsRequest } from './AiModelsDialog/AiModelsDialog';
import type {
    AiVariantLayout,
    SelectedSubtitleTrack,
    SubtitleTrack,
    SubtitlesGenerateState,
    UseSubtitlesArgs,
    UseSubtitlesResult,
} from './useSubtitles.types';

// The per-series subtitle choice: its shape, the matcher and the default
// order (jest-covered in tests/subtitleChoice.spec.js).
const { describeTrack, readChoice, decideDefault, mayAutoGenerate, trackLanguage, OFF } = require('./subtitleChoice');
// Starting AI subtitles: start order, what a refusal gives back, and the
// default's fallback (jest-covered in tests/aiStart.spec.js).
const { createStartQueue, selectionToRestore, choiceForDefault, aiStillChosen } = require('./aiStart');

// What the shell's `subtitles_autosync` command answers (src-tauri autosync.rs).
type AutoSyncOutcome =
    | { kind: 'synced', delayMs: number, confidence: number, margin: number, speechFraction: number }
    | { kind: 'no-dialogue', speechFraction: number }
    | { kind: 'no-cues' }
    | { kind: 'ambiguous', delayMs: number, confidence: number, margin: number };

const formatDelaySeconds = (ms: number) => `${ms >= 0 ? '+' : ''}${(ms / 1000).toFixed(2)}`;

// What the shell's AI subtitles worker sends on `subtitles-generate` (src-tauri
// transcribe.rs). `audioTrack`: the audio track (mpv aid) the transcript is of.
// `segments` are recognized SENTENCES with their speech span and the onsets
// inside it (transcribe.rs `Sentence`), not cues: subtitleLayout.js makes
// the cues, here, under the viewer's settings. `filler`: fillers alone
// ("Hmm."), shown only while the viewer's setting says so (fillers.rs).
// `language`: the ISO code it was heard in (null: none named), compared with
// the track's `language` by the layout under the viewer's setting.
type GeneratedSentence = { startMs: number, endMs: number, text: string, onsets: number[], filler: boolean, language: string | null };
type GenerateEvent =
    | { kind: 'status', url: string, audioTrack: number, state: 'downloading' | 'loading' | 'running' | 'done' | 'idle' | 'error', detail: string | null, progress: number | null }
    | { kind: 'segments', url: string, audioTrack: number, language: string | null, segments: GeneratedSentence[] };

// The start's refusal while the speech model is not installed (jest-covered
// in tests/modelMissing.spec.js).
const { modelMissingBytes, noGpuMessage } = require('./modelMissing');

// AI subtitles' variants, one transcript per audio track, chosen apart from
// the track heard (jest-covered in tests/aiVariants.spec.js).
const { audioTrackAid, reduceVariants, variantRows, addableTracks, aiChoice, variantForChoice, withSpokenLanguage, EMPTY_VARIANTS, withLayoutResult, withLayoutState } = require('./aiVariants');
type AiVariants = { variants: number[], selected: number | null };

// The offset applied against the player's controls (jest-covered in
// tests/subtitleOffset.spec.js).
const { appliedSubtitlesOffset } = require('./subtitleOffset');
const { toVtt } = require('./generatedVtt');
// The one layout of AI subtitles: sentences to cues (jest-covered in
// tests/subtitleLayout.spec.js), under the viewer's settings.
const { layoutTrack, createLayoutCache } = require('./subtitleLayout');
// The AI track's lines are measured in the font they are drawn in.
const { measureIn, forget: forgetMeasures } = require('./textMeasure');
const { settleTimer } = require('./settleTimer');
const { createLayoutGuard, messageOf } = require('./layoutGuard');

const GENERATED_TRACK_ID = 'GENERATED';
// The box on screen changes many times a second while a window is dragged:
// the AI track is laid out again at the first change and then once the box
// has held still this long (settleTimer).
const RELAYOUT_AFTER_FIT_MS = 150;

// `font` rides along so the renderer can tell which box a layout was for.
type BoxFit = { room: number, font: string, measure: (text: string) => number };
const boxFit = (fit: { room: number, font: string } | null): BoxFit | null =>
    fit === null ? null : { room: fit.room, font: fit.font, measure: measureIn(fit.font) };

const withFallbackLabels = (tracks?: SubtitleTrack[] | null): SubtitleTrack[] => {
    if (!Array.isArray(tracks)) {
        return [];
    }

    return tracks.map((track) => ({
        ...track,
        label: track.label || track.url || '',
    }));
};

const findTrackById = (tracks: SubtitleTrack[], id?: string | null) => {
    if (!id) {
        return undefined;
    }

    return tracks.find((track) => track.id === id);
};

// The offset (% from the bottom) the subtitles lift to while the chrome is up,
// derived from the control bar's REAL height (--player-chrome-clearance, a
// fixed rem value) against the CURRENT window height. A hardcoded percentage
// was wrong twice over: it landed at a different pixel height on every window
// size, and a value below the user's own offset made the fade change nothing.
const chromeLiftPercent = (): number => {
    const root = document.documentElement;
    const raw = getComputedStyle(root).getPropertyValue('--player-chrome-clearance').trim();
    const rem = parseFloat(getComputedStyle(root).fontSize) || 16;
    const px = raw.endsWith('rem') ? parseFloat(raw) * rem : parseFloat(raw) || 7.5 * rem;
    return Math.min(30, (px / Math.max(1, window.innerHeight)) * 100);
};

const useSubtitles = ({
    player,
    video,
    settings,
    streamStateChanged,
    menusOpen,
    closeMenus,
    closeSubtitlesMenu,
    toggleSubtitlesMenu,
    chrome,
}: UseSubtitlesArgs): UseSubtitlesResult => {
    const { t } = useTranslation();
    const toast = useToast();
    const videoRef = useRef(video);
    const settingsRef = useRef(settings);
    const defaultTrackSelected = useRef(false);
    const lastSelectedTrack = useRef<SelectedSubtitleTrack | null>(null);
    // The offset the USER means (settings default / their menu tweak / the
    // per-stream restore) - as opposed to what is currently applied, which may
    // be lifted above the control bar while the chrome is visible. Every write
    // path records intent here so the chrome fading can restore it; the state
    // copy is what the menu's Position control shows and steps from.
    const intendedOffset = useRef<number | null>(null);
    const [subtitlesPosition, setSubtitlesPosition] = useState<number | null>(null);
    const chromeRef = useRef(chrome);
    chromeRef.current = chrome;
    // The selected external track's cue intervals, as the renderer parsed
    // them (handed over with extraSubtitlesTrackLoaded): the subtitle half of
    // auto-sync. Keyed by track id so a stale list never syncs a new track;
    // the id is state as well so the menu button follows availability.
    const loadedCues = useRef<{ trackId: string, cues: [number, number][] } | null>(null);
    const [cuesTrackId, setCuesTrackId] = useState<string | null>(null);
    const [autoSyncRunning, setAutoSyncRunning] = useState(false);
    // AI subtitles: the shell transcribes (on the GPU) ahead of the
    // playhead and streams lines; they accumulate here (keyed by start time,
    // so a re-sent batch never duplicates) and go to the renderer as one VTT.
    const [generate, setGenerate] = useState<SubtitlesGenerateState>(() => ({
        supported: Boolean(getTauri()?.core?.invoke),
        state: 'idle',
        progress: null,
        detail: null,
    }));
    const generateRef = useRef(generate);
    generateRef.current = generate;
    // The variants (audio tracks transcribed) and the one shown, which is
    // also the one generating; each variant's lines and spoken language are
    // kept here so switching back shows them at once.
    const [aiVariants, setAiVariants] = useState<AiVariants>(EMPTY_VARIANTS);
    const aiVariantsRef = useRef<AiVariants>(aiVariants);
    const variantSegments = useRef<Map<number, Map<number, GeneratedSentence>>>(new Map());
    const variantLang = useRef<Map<number, string>>(new Map());
    // Each variant's layout state (aiVariants.withLayoutResult): the error
    // that holds its layout back, and how many malformed sentences it dropped.
    const [layoutState, setLayoutState] = useState<Map<number, AiVariantLayout>>(() => new Map());
    // The viewer's AI subtitle layout (common/subtitleLayoutPrefs), kept
    // current by its change events below. Read once, on the first render:
    // `useRef(getSubtitleLayout())` read the stored prefs on every render
    // and threw the value away.
    const subtitleLayoutRef = useRef<SubtitleLayout | null>(null);
    if (subtitleLayoutRef.current === null) {
        subtitleLayoutRef.current = getSubtitleLayout();
    }
    // The box on screen the AI track is laid out to (see its effect below).
    const fitRef = useRef<BoxFit | null>(null);
    // Each variant's laid-out sentences, reused by the next layout.
    const layoutCaches = useRef<Map<number, object>>(new Map());
    // Each variant's last good layout, kept when a layout fails (layoutGuard.js).
    const layoutGuard = useRef<ReturnType<typeof createLayoutGuard> | null>(null);
    if (layoutGuard.current === null) layoutGuard.current = createLayoutGuard();
    const updateVariants = useCallback((action: object): AiVariants => {
        const next: AiVariants = reduceVariants(aiVariantsRef.current, action);
        if (next !== aiVariantsRef.current) {
            aiVariantsRef.current = next;
            setAiVariants(next);
        }
        return next;
    }, []);
    // Set by a fresh Generate press: select the track as soon as it has lines
    // (it does not exist before the first batch). `pendingFrom` remembers what
    // was selected at the press, so a viewer picking a different track while
    // the first lines are still coming reads as "stop", not as "waiting".
    const selectGeneratedWhenReady = useRef(false);
    const pendingFrom = useRef<{ embedded: string | null, extra: string | null }>({ embedded: null, extra: null });
    // Explicit picks of another track (or Off) so far: an AI start accepted
    // after one must not save AI for the series (aiStillChosen).
    const explicitPicks = useRef(0);
    // stopGenerate, for the explicit picks declared above it.
    const stopGenerateRef = useRef<() => void>(() => {});
    // An explicit pick of another track or Off while the AI selection is
    // still on the way: that pick is the viewer's last word, so the start
    // stops here (its selection would otherwise land over the pick with the
    // first lines). Once the AI track was seen selected, the
    // stop-on-other-track effect below does this.
    const pickedOtherTrack = useCallback(() => {
        explicitPicks.current += 1;
        if (selectGeneratedWhenReady.current) {
            selectGeneratedWhenReady.current = false;
            stopGenerateRef.current();
        }
    }, []);

    videoRef.current = video;
    settingsRef.current = settings;

    // The offset actually applied to the video right now (may be mid-tween),
    // and the running tween. Fractional values go through as-is: mpv >= 0.36
    // made sub-pos a float, and integer rounding turned the glide into ~7
    // visible one-percent jumps.
    const appliedOffset = useRef<number | null>(null);
    const offsetTween = useRef<{ stop: () => void } | null>(null);
    const writeOffset = useCallback((value: number, animated: boolean) => {
        offsetTween.current?.stop();
        offsetTween.current = null;
        const from = appliedOffset.current;
        if (!animated || from === null || from === value) {
            appliedOffset.current = value;
            videoRef.current.setSubtitlesOffset(value);
            return;
        }
        offsetTween.current = animate(from, value, {
            duration: 0.3,
            ease: 'easeOut',
            onUpdate: (v: number) => {
                appliedOffset.current = v;
                videoRef.current.setSubtitlesOffset(v);
            },
        });
    }, []);

    const applyOffset = useCallback((base: number) => {
        intendedOffset.current = base;
        setSubtitlesPosition(base);
        writeOffset(appliedSubtitlesOffset(base, chromeLiftPercent(), chromeRef.current), false);
    }, [writeOffset]);

    const streamSubtitles = useMemo(() => {
        return withFallbackLabels(player.selected?.stream.subtitles);
    }, [player.selected]);

    const externalSubtitles = useMemo(() => {
        return withFallbackLabels(player.subtitles);
    }, [player.subtitles]);

    const allTracks = useMemo(() => {
        return video.state.subtitlesTracks.concat(video.state.extraSubtitlesTracks);
    }, [video.state.subtitlesTracks, video.state.extraSubtitlesTracks]);

    const hasTracks = allTracks.length > 0;

    const applySubtitleStyle = useCallback(() => {
        const currentSettings = settingsRef.current;
        const currentVideo = videoRef.current;

        currentVideo.setSubtitlesSize(currentSettings.subtitlesSize);
        applyOffset(currentSettings.subtitlesOffset);
        currentVideo.setSubtitlesTextColor(currentSettings.subtitlesTextColor);
        currentVideo.setSubtitlesBackgroundColor(currentSettings.subtitlesBackgroundColor);
        currentVideo.setSubtitlesOutlineColor(currentSettings.subtitlesOutlineColor);
    }, [applyOffset]);

    // Only EXPLICIT picks come through here (the menu, the toggle shortcut):
    // the automatic default below never records anything, so it can never
    // overwrite what the viewer chose. Two records: the track itself, by id,
    // for this very source; and the series choice, by traits, which the core
    // carries to the next episodes whatever they play from.
    const rememberTrack = useCallback((track: SubtitleTrack, embedded: boolean) => {
        if (track.id !== GENERATED_TRACK_ID) pickedOtherTrack();
        lastSelectedTrack.current = { id: track.id, embedded };
        streamStateChanged({
            subtitleTrack: {
                id: track.id,
                embedded,
                language: trackLanguage(track) ?? undefined,
            },
            subtitleChoice: describeTrack(track, embedded),
        });
    }, [pickedOtherTrack, streamStateChanged]);

    // "No subtitles" is a choice too, remembered for the series as off (it
    // used to clear the record, which read back as "no choice" and brought
    // the default language back on the next episode).
    const rememberOff = useCallback(() => {
        pickedOtherTrack();
        streamStateChanged({ subtitleTrack: null, subtitleChoice: OFF });
    }, [pickedOtherTrack, streamStateChanged]);

    const disableSubtitles = useCallback(() => {
        defaultTrackSelected.current = true;
        video.setSubtitlesTrack(null);
        video.setExtraSubtitlesTrack(null);
        rememberOff();
    }, [rememberOff, video]);

    const selectEmbeddedTrack = useCallback((track: SubtitleTrack | null) => {
        if (!track) {
            disableSubtitles();
            return;
        }

        defaultTrackSelected.current = true;
        video.setSubtitlesTrack(track.id);
        rememberTrack(track, true);
    }, [disableSubtitles, rememberTrack, video]);

    const selectExtraTrack = useCallback((track: SubtitleTrack | null) => {
        if (!track) {
            disableSubtitles();
            return;
        }

        defaultTrackSelected.current = true;
        video.setExtraSubtitlesTrack(track.id);
        rememberTrack(track, false);
    }, [disableSubtitles, rememberTrack, video]);

    const changeDelay = useCallback((delay: number) => {
        video.setSubtitlesDelay(delay);
        streamStateChanged({ subtitleDelay: delay });
    }, [streamStateChanged, video]);

    const increaseDelay = useCallback(() => {
        changeDelay((video.state.extraSubtitlesDelay ?? 0) + 250);
    }, [changeDelay, video.state.extraSubtitlesDelay]);

    const decreaseDelay = useCallback(() => {
        changeDelay((video.state.extraSubtitlesDelay ?? 0) - 250);
    }, [changeDelay, video.state.extraSubtitlesDelay]);

    const changeSize = useCallback((size: number) => {
        video.setSubtitlesSize(size);
        streamStateChanged({ subtitleSize: size });
    }, [streamStateChanged, video]);

    const updateSize = useCallback((delta: number) => {
        const sizes = CONSTANTS.SUBTITLES_SIZES as number[];
        const sizeIndex = sizes.indexOf(video.state.subtitlesSize ?? -1);
        const nextIndex = Math.max(0, Math.min(sizes.length - 1, sizeIndex + delta));

        changeSize(sizes[nextIndex]);
    }, [changeSize, video.state.subtitlesSize]);

    const changeOffset = useCallback((offset: number) => {
        applyOffset(offset);
        streamStateChanged({ subtitleOffset: offset });
    }, [applyOffset, streamStateChanged]);

    // Auto-sync: the shell listens to the audio around the CURRENT position
    // and correlates it with this track's cues; a confident answer lands
    // through changeDelay, so it persists per stream exactly like a manual
    // nudge. Anchored at the position on purpose: drift is not always
    // uniform, so Sync is pressed where it is wrong and answers for here.
    const autoSync = useCallback(() => {
        const tauri = getTauri();
        const current = videoRef.current;
        const trackId = current.state.selectedExtraSubtitlesTrackId;
        const streamUrl = current.state.stream?.url;
        const cues = loadedCues.current;
        if (!tauri?.core?.invoke || typeof trackId !== 'string' || typeof streamUrl !== 'string' ||
            cues === null || cues.trackId !== trackId || typeof current.state.time !== 'number') {
            return;
        }
        // The speech is the track being HEARD: the one the lines must match.
        const audioTrack = audioTrackAid(current.state.selectedAudioTrackId);
        if (audioTrack === null) {
            toast.show({ type: 'error', title: t('SUBTITLES_AUTO_SYNC_FAILED'), message: t('PLAYER_NO_AUDIO_TRACK'), timeout: 5000 });
            return;
        }
        setAutoSyncRunning(true);
        (tauri.core.invoke('subtitles_autosync', {
            url: streamUrl,
            audioTrack,
            positionMs: current.state.time,
            cues: cues.cues,
        }) as Promise<AutoSyncOutcome>)
            .then((outcome) => {
                switch (outcome.kind) {
                    case 'synced':
                        changeDelay(outcome.delayMs);
                        toast.show({
                            type: 'success',
                            title: t('SUBTITLES_AUTO_SYNC_DONE'),
                            message: t('SUBTITLES_AUTO_SYNC_DONE_DETAIL', { delay: formatDelaySeconds(outcome.delayMs) }),
                            timeout: 4000,
                        });
                        break;
                    case 'no-dialogue':
                        toast.show({
                            type: 'info',
                            title: t('SUBTITLES_AUTO_SYNC_NO_DIALOGUE'),
                            message: t('SUBTITLES_AUTO_SYNC_NO_DIALOGUE_DETAIL'),
                            timeout: 4000,
                        });
                        break;
                    case 'no-cues':
                        toast.show({
                            type: 'info',
                            title: t('SUBTITLES_AUTO_SYNC_NO_CUES'),
                            message: t('SUBTITLES_AUTO_SYNC_NO_CUES_DETAIL'),
                            timeout: 4000,
                        });
                        break;
                    case 'ambiguous':
                        toast.show({
                            type: 'alert',
                            title: t('SUBTITLES_AUTO_SYNC_AMBIGUOUS'),
                            message: t('SUBTITLES_AUTO_SYNC_AMBIGUOUS_DETAIL'),
                            timeout: 4000,
                        });
                        break;
                }
            })
            .catch((error: unknown) => {
                console.error('subtitles_autosync failed', error);
                toast.show({
                    type: 'error',
                    title: t('SUBTITLES_AUTO_SYNC_FAILED'),
                    message: String(error),
                    timeout: 5000,
                });
            })
            .finally(() => setAutoSyncRunning(false));
    }, [changeDelay, t, toast]);

    // The renderer has one generated track; it shows the selected variant,
    // laid out in its spoken language (its line-break rules) under the
    // viewer's AI subtitle settings. The frame rate is not known here, so
    // the gap between cues is two frames at 24 fps (the layout's default).
    const pushGenerated = useCallback(() => {
        const aid = aiVariantsRef.current.selected;
        const segments = aid === null ? undefined : variantSegments.current.get(aid);
        const language = aid === null ? null : variantLang.current.get(aid) ?? null;
        // One cache per variant: each batch lays out only its new sentences.
        let cache = null;
        if (aid !== null) {
            cache = layoutCaches.current.get(aid) ?? createLayoutCache();
            layoutCaches.current.set(aid, cache);
        }
        const fit = fitRef.current;
        // A layout error (the layout and its canvas measure throw on purpose)
        // must not unmount the player from inside an effect: it is reported
        // loudly and the track keeps its last good layout, or shows none.
        // Malformed sentences are dropped (loudly, by the layout) and counted,
        // so the variant's menu row shows the drop instead of hiding it.
        let dropped = 0;
        const onDropped = () => { dropped += 1; };
        const { shown, error, firstReport } = layoutGuard.current.lay(aid, () => {
            const cues = layoutTrack(segments ? segments.values() : [], subtitleLayoutRef.current, { language, fit, cache, onDropped });
            return { vtt: toVtt(cues), laidFor: fit === null ? null : { room: fit.room, font: fit.font } };
        });
        if (error !== null) {
            console.error('AI subtitles: the layout failed; the last good layout stays shown', error);
            if (firstReport) {
                toast.show({ type: 'error', title: t('SUBTITLES_GENERATE_FAILED'), message: messageOf(error), timeout: 6000 });
            }
        }
        // The failed state stays on the variant while the error holds and
        // clears on the next layout that succeeds. A failed run keeps the
        // last known drop count (it did not get far enough to count).
        if (aid !== null) {
            setLayoutState((state) => withLayoutResult(state, aid, error === null
                ? { error: null, dropped }
                : { error: messageOf(error), dropped: null }));
        }
        videoRef.current.setGeneratedSubtitles(shown === null ? toVtt([]) : shown.vtt, language, t('SUBTITLES_GENERATED_LABEL'), shown === null ? null : shown.laidFor);
    }, [t, toast]);

    // The box on screen (the renderer's `extraSubtitlesFit`): its width and
    // the cue's font. A new box (a resize, a new picture, a new size) or a
    // font that finished loading lays the AI track out again, so no line is
    // ever wider than the box and the browser never wraps one.
    const fitValue = video.state.extraSubtitlesFit;
    const relayoutForBox = useRef<(() => void) | null>(null);
    relayoutForBox.current = () => {
        fitRef.current = boxFit(videoRef.current.state.extraSubtitlesFit);
        if (aiVariantsRef.current.selected !== null) pushGenerated();
    };
    // A single change (fullscreen, a snapped window) is laid out at once, a
    // drag at its start and again when it stops (review round 2: every
    // change waited 150 ms, showing wrapped cues meanwhile).
    const boxTimer = useRef<{ changed: () => void, cancel: () => void } | null>(null);
    if (boxTimer.current === null) boxTimer.current = settleTimer(() => relayoutForBox.current?.(), RELAYOUT_AFTER_FIT_MS);
    useEffect(() => {
        boxTimer.current?.changed();
    }, [fitValue]);
    useEffect(() => () => boxTimer.current?.cancel(), []);
    useEffect(() => {
        const fonts = document.fonts;
        const onFontsLoaded = () => {
            forgetMeasures();
            fitRef.current = boxFit(videoRef.current.state.extraSubtitlesFit);
            if (aiVariantsRef.current.selected !== null) pushGenerated();
        };
        fonts.addEventListener('loadingdone', onFontsLoaded);
        return () => fonts.removeEventListener('loadingdone', onFontsLoaded);
    }, [pushGenerated]);

    // A layout setting saved in Settings (a modal over this player) lays the
    // AI track out again at once, from the sentences already here: no
    // recognition runs again. Only while there is an AI track to lay out:
    // pushing with none would add an empty AI track to the menu.
    useEffect(() => onSubtitleLayoutChange((layout) => {
        subtitleLayoutRef.current = layout;
        if (aiVariantsRef.current.selected !== null) pushGenerated();
    }), [pushGenerated]);

    // The model download's dialog: open while the viewer is asked (and,
    // after the yes, while it downloads, until they hide it).
    const [modelRequest, setModelRequest] = useState<AiModelsRequest | null>(null);

    // Starts and stops reach the shell one at a time, in order, the newest
    // start winning; a stop clears a start still waiting (aiStart.js).
    const startQueue = useRef<{
        start: (args: object) => Promise<{ superseded: boolean }>,
        stop: () => Promise<unknown>,
    } | null>(null);
    if (startQueue.current === null) {
        startQueue.current = createStartQueue(
            (args: object) => getTauri().core.invoke('subtitles_generate_start', args),
            () => getTauri().core.invoke('subtitles_generate_stop'),
        );
    }

    const stopGenerate = useCallback(() => {
        const tauri = getTauri();
        if (tauri?.core?.invoke && generateRef.current.state !== 'idle') {
            startQueue.current!.stop().catch((error: unknown) => {
                console.error('subtitles_generate_stop failed', error);
            });
        }
        setGenerate((current) => ({ ...current, state: 'idle', progress: null, detail: null }));
    }, []);
    stopGenerateRef.current = stopGenerate;

    // An explicit AI pick is remembered for the series: "AI" and the audio
    // language of the variant (an automatic start records nothing). Only once
    // the shell has ACCEPTED the start: a refused one (no model and "Not now",
    // no usable GPU) recorded AI for the series, and every later episode then
    // played with no subtitles at all.
    const rememberAi = useCallback((aid: number) => {
        streamStateChanged({ subtitleTrack: null, subtitleChoice: aiChoice(videoRef.current.state.audioTracks, aid) });
    }, [streamStateChanged]);

    // This episode's series AI default was refused: the default decision then
    // reads the AI choice as none and falls back to the language default.
    const [aiDefaultRefused, setAiDefaultRefused] = useState(false);

    // Generates the SELECTED variant (the shell runs one engine at a time: a
    // start for another track supersedes the running one, saving its lines).
    // `manual`: the viewer picked AI (an auto-start never asks about the
    // download, it just does not start). `download`: the viewer said yes to
    // the model download. `onAccepted` / `onRefused`: the shell's answer, for
    // the newest start only (`onAccepted` only while AI is still the pick).
    const startGenerate = useCallback(({ manual, download = false, onAccepted, onRefused }: {
        manual: boolean,
        download?: boolean,
        onAccepted?: () => void,
        onRefused?: () => void,
    }) => {
        const tauri = getTauri();
        const url = videoRef.current.state.stream?.url;
        const audioTrack = aiVariantsRef.current.selected;
        if (!tauri?.core?.invoke || typeof url !== 'string' || audioTrack === null) return;
        // The generated track (the selected variant's lines, possibly none
        // yet) is shown at once. Selection is pending until the player
        // REPORTS it selected (see the stop-on-other-track effect).
        selectGeneratedWhenReady.current = true;
        const from = {
            embedded: videoRef.current.state.selectedSubtitlesTrackId,
            extra: videoRef.current.state.selectedExtraSubtitlesTrackId,
        };
        pendingFrom.current = from;
        pushGenerated();
        defaultTrackSelected.current = true;
        videoRef.current.setExtraSubtitlesTrack(GENERATED_TRACK_ID);
        setGenerate((current) => ({ ...current, state: 'loading', progress: null, detail: null }));
        // A refusal gives the viewer back what they had before the pick
        // (unless they have chosen something else since).
        const restore = () => {
            selectGeneratedWhenReady.current = false;
            const back = selectionToRestore({
                current: {
                    embedded: videoRef.current.state.selectedSubtitlesTrackId,
                    extra: videoRef.current.state.selectedExtraSubtitlesTrackId,
                },
                from,
                generatedId: GENERATED_TRACK_ID,
            });
            if (back === null) return;
            if (back.extra !== null) {
                videoRef.current.setExtraSubtitlesTrack(back.extra);
            } else if (back.embedded !== null) {
                videoRef.current.setSubtitlesTrack(back.embedded);
            } else {
                videoRef.current.setSubtitlesTrack(null);
                videoRef.current.setExtraSubtitlesTrack(null);
            }
        };
        const picksAtStart = explicitPicks.current;
        startQueue.current!.start({ url, audioTrack, download }).then(({ superseded }) => {
            if (superseded) return;
            // Accepted: AI is saved for the series only if it is still the
            // viewer's pick (they may have picked Off or a track meanwhile).
            const still = aiStillChosen({
                current: {
                    embedded: videoRef.current.state.selectedSubtitlesTrackId,
                    extra: videoRef.current.state.selectedExtraSubtitlesTrackId,
                },
                from,
                generatedId: GENERATED_TRACK_ID,
                picksSince: explicitPicks.current - picksAtStart,
            });
            if (still) onAccepted?.();
        }, (error: unknown) => {
            restore();
            onRefused?.();
            const message = String(error);
            const missing = modelMissingBytes(message);
            if (missing !== null) {
                // Not installed: ask (the yes starts again with the download
                // allowed); an auto-start stays quiet.
                setGenerate((current) => ({ ...current, state: 'idle', progress: null, detail: null }));
                if (manual) setModelRequest({ bytes: missing, installing: false, progress: null, error: null });
                return;
            }
            const noGpu = noGpuMessage(message);
            if (noGpu !== null && !manual) {
                // No graphics card that can run it: an automatic start stays
                // quiet (every stream without subtitles would toast it), a
                // pick of AI says why.
                setGenerate((current) => ({ ...current, state: 'idle', progress: null, detail: null }));
                return;
            }
            const shown = noGpu ?? message;
            console.error('subtitles_generate_start failed', error);
            setGenerate((current) => ({ ...current, state: 'error', progress: null, detail: shown }));
            setModelRequest((current) => current === null ? null : { ...current, installing: false, error: shown });
            toast.show({ type: 'error', title: t('SUBTITLES_GENERATE_FAILED'), message: shown, timeout: 5000 });
        });
    }, [pushGenerated, t, toast]);

    // The viewer's yes to the model download: a manual pick, remembered once
    // the shell accepts it.
    const downloadModel = useCallback(() => {
        setModelRequest((current) => current === null ? null : { ...current, installing: true, progress: 0, error: null });
        const aid = aiVariantsRef.current.selected;
        startGenerate({ manual: true, download: true, onAccepted: aid === null ? undefined : () => rememberAi(aid) });
    }, [rememberAi, startGenerate]);

    // Shows and generates variant `aid` after the variants changed (`from`
    // is the variant shown before). Never touches the audio heard.
    // `onRefused`: the shell refused the start (the series default uses it to
    // fall back to the language default).
    const showVariant = useCallback((from: number | null, manual: boolean, onRefused?: () => void) => {
        const { selected } = aiVariantsRef.current;
        if (selected === null) return;
        const running = ['downloading', 'loading', 'running'].includes(generateRef.current.state);
        if (selected === from && running) {
            // Accepted already (it is running): a manual pick is remembered now.
            if (manual) rememberAi(selected);
            // Already the one generating: just show it again.
            pushGenerated();
            selectGeneratedWhenReady.current = true;
            pendingFrom.current = {
                embedded: videoRef.current.state.selectedSubtitlesTrackId,
                extra: videoRef.current.state.selectedExtraSubtitlesTrackId,
            };
            defaultTrackSelected.current = true;
            videoRef.current.setExtraSubtitlesTrack(GENERATED_TRACK_ID);
            return;
        }
        startGenerate({
            manual,
            download: generateRef.current.state === 'downloading',
            onAccepted: manual ? () => rememberAi(selected) : undefined,
            onRefused,
        });
    }, [pushGenerated, rememberAi, startGenerate]);

    // A variant row in the menu.
    const selectAiVariant = useCallback((aid: number) => {
        const from = aiVariantsRef.current.selected;
        updateVariants({ type: 'select', aid });
        showVariant(from, true);
    }, [showVariant, updateVariants]);

    // A track from the "+" picker: added, selected and started. Also the
    // series' AI default (`manual` false: started, not recorded).
    const addAiVariant = useCallback((aid: number, manual = true, onRefused?: () => void) => {
        const from = aiVariantsRef.current.selected;
        updateVariants({ type: 'add', aid });
        showVariant(from, manual, onRefused);
    }, [showVariant, updateVariants]);

    // The AI language row (or an automatic start): the selected variant, or
    // the playing track's when there is none yet.
    const startAi = useCallback((manual: boolean) => {
        const from = aiVariantsRef.current.selected;
        const playing = audioTrackAid(videoRef.current.state.selectedAudioTrackId);
        const next = updateVariants({ type: 'pick-ai', playing });
        if (next.selected === null) {
            if (manual) {
                toast.show({ type: 'error', title: t('SUBTITLES_GENERATE_FAILED'), message: t('PLAYER_NO_AUDIO_TRACK'), timeout: 5000 });
            }
            return;
        }
        showVariant(from === next.selected ? from : null, manual);
    }, [showVariant, t, toast, updateVariants]);

    const closeModelRequest = useCallback(() => setModelRequest(null), []);

    // AI subtitles are never the default while any other track exists. When
    // NOTHING is offered (no embedded track, no addon track, a few seconds into
    // playback so both have had time to show up) and the viewer wants
    // subtitles at all (a language set), generation starts on its own, once
    // per stream.
    const autoStarted = useRef(false);
    // The series choice as stored by the core. An unreadable record (an older
    // or damaged shape) is dropped to the global default, and said so. Read
    // here, before the auto-start: a series set to Off never auto-generates.
    const storedChoice = useMemo(() => readChoice(player.streamState?.subtitleChoice), [player.streamState?.subtitleChoice]);
    useEffect(() => {
        if (storedChoice.problem !== null) {
            console.warn('useSubtitles: ignoring the remembered subtitle choice:', storedChoice.problem);
        }
    }, [storedChoice]);
    // The position playback was at when this stream loaded: the "few seconds"
    // are counted from there, not from zero, because a resumed stream starts
    // mid-film and its tracks are still being reported at that moment.
    const loadTime = useRef<number | null>(null);
    useEffect(() => {
        autoStarted.current = false;
        loadTime.current = null;
    }, [video.state.stream]);
    useEffect(() => {
        if (video.state.stream === null || typeof video.state.time !== 'number') return;
        if (loadTime.current === null) {
            loadTime.current = video.state.time;
            return;
        }
        if (autoStarted.current || !generate.supported || generate.state !== 'idle') return;
        if (!mayAutoGenerate({ hasTracks, globalLang: settings.subtitlesLanguage, choice: storedChoice.choice })) return;
        if (video.state.time - loadTime.current < 3000) return;
        // The track to transcribe must be known (mpv reports it on load).
        if (audioTrackAid(video.state.selectedAudioTrackId) === null) return;
        autoStarted.current = true;
        startAi(false);
    }, [generate.supported, generate.state, hasTracks, settings.subtitlesLanguage, storedChoice.choice, startAi, video.state.selectedAudioTrackId, video.state.stream, video.state.time]);

    // The AI row behaves like a language: pick it to start (or, while a run
    // is in flight, to come back to its track). Stopping is picking any
    // other language, handled below. Which audio track it transcribes is
    // its variant (selectAiVariant / addAiVariant).
    const selectGenerate = useCallback(() => startAi(true), [startAi]);

    // The shell's status / line batches for the CURRENT stream.
    useEffect(() => {
        const tauri = getTauri();
        if (!tauri?.event?.listen) return;
        let unlisten: (() => void) | null = null;
        let cancelled = false;
        tauri.event.listen('subtitles-generate', (event: { payload: GenerateEvent }) => {
            const payload = event.payload;
            const url = videoRef.current.state.stream?.url;
            if (typeof url !== 'string' || payload.url !== url) return;
            const { variants, selected } = aiVariantsRef.current;
            if (payload.kind === 'status') {
                // The run's phase is the selected variant's; a late status
                // of a run superseded by a switch is not.
                if (payload.audioTrack !== selected) return;
                setGenerate((current) => ({ ...current, state: payload.state, progress: payload.progress, detail: payload.detail }));
                // The download's dialog follows the run: its progress while
                // downloading, closed once the model is in, the error kept.
                setModelRequest((current) => {
                    if (current === null || !current.installing) return current;
                    if (payload.state === 'downloading') return { ...current, progress: payload.progress };
                    if (payload.state === 'error') return { ...current, installing: false, error: payload.detail ?? '' };
                    return null;
                });
                if (payload.state === 'error') {
                    toast.show({ type: 'error', title: t('SUBTITLES_GENERATE_FAILED'), message: payload.detail ?? '', timeout: 6000 });
                }
                return;
            }
            // Lines belong to their own variant, whichever is shown.
            if (!variants.includes(payload.audioTrack)) return;
            let segments = variantSegments.current.get(payload.audioTrack);
            if (!segments) {
                segments = new Map();
                variantSegments.current.set(payload.audioTrack, segments);
            }
            for (const segment of payload.segments) {
                segments.set(segment.startMs, segment);
            }
            variantLang.current = withSpokenLanguage(variantLang.current, payload.audioTrack, payload.language);
            if (payload.audioTrack !== selected) return;
            pushGenerated();
            if (selectGeneratedWhenReady.current &&
                videoRef.current.state.selectedExtraSubtitlesTrackId !== GENERATED_TRACK_ID) {
                // The track exists as of pushGenerated; the flag stays up until
                // the selection is observed in state (a render later).
                defaultTrackSelected.current = true;
                videoRef.current.setExtraSubtitlesTrack(GENERATED_TRACK_ID);
            }
        }).then((fn: () => void) => {
            if (cancelled) fn(); else unlisten = fn;
        });
        return () => {
            cancelled = true;
            unlisten?.();
        };
    }, [pushGenerated, t, toast]);

    // A new stream: forget the old transcript and stop the worker. Also the
    // unmount path (leaving the player must not leave the recognizer running).
    useEffect(() => {
        variantSegments.current = new Map();
        variantLang.current = new Map();
        layoutCaches.current = new Map();
        layoutGuard.current.reset();
        setLayoutState(new Map());
        updateVariants({ type: 'reset' });
        selectGeneratedWhenReady.current = false;
        // The dialog belongs to the stream it was opened on: the stop below
        // ends its download, which sends no further status to close it.
        setModelRequest(null);
        return () => stopGenerate();
    }, [video.state.stream, stopGenerate, updateVariants]);

    // Picking another track (or OFF) while generating stops the worker: the
    // CPU is not worth a track nobody is reading. Not before the generated
    // track has been observed selected once (it does not exist until the
    // first batch, and the selection lands a render after it is requested):
    // clearing the pending flag any earlier stopped the run on its own first
    // lines.
    useEffect(() => {
        if (generate.state === 'idle' || generate.state === 'error' || generate.state === 'done') return;
        if (video.state.selectedExtraSubtitlesTrackId === GENERATED_TRACK_ID) {
            selectGeneratedWhenReady.current = false;
            return;
        }
        const unchanged = video.state.selectedExtraSubtitlesTrackId === pendingFrom.current.extra &&
            video.state.selectedSubtitlesTrackId === pendingFrom.current.embedded;
        if (selectGeneratedWhenReady.current && unchanged) return;
        selectGeneratedWhenReady.current = false;
        stopGenerate();
    }, [generate.state, stopGenerate, video.state.selectedExtraSubtitlesTrackId, video.state.selectedSubtitlesTrackId]);

    const subtitlesAutoSync: 'unsupported' | 'unavailable' | 'ready' | 'running' = useMemo(() => {
        if (!getTauri()?.core?.invoke) return 'unsupported';
        if (autoSyncRunning) return 'running';
        const trackId = video.state.selectedExtraSubtitlesTrackId;
        return typeof trackId === 'string' && trackId === cuesTrackId ? 'ready' : 'unavailable';
    }, [autoSyncRunning, cuesTrackId, video.state.selectedExtraSubtitlesTrackId]);

    onFileDrop(CONSTANTS.SUPPORTED_LOCAL_SUBTITLES, (file: File, buffer: ArrayBuffer) => {
        videoRef.current.addLocalSubtitles(file.name, buffer);
    });

    useEffect(() => {
        if (video.state.stream !== null) {
            video.addExtraSubtitlesTracks(externalSubtitles);
        }
    }, [externalSubtitles, video.state.stream]);

    // The default track for a freshly loaded stream (see decideDefault for
    // the order). Re-decided as tracks arrive until an answer is final; it
    // never records anything (only explicit picks do, see rememberTrack).
    useEffect(() => {
        if (defaultTrackSelected.current) {
            return;
        }

        const decision = decideDefault({
            savedTrack: player.streamState?.subtitleTrack ?? null,
            choice: choiceForDefault(storedChoice.choice, aiDefaultRefused),
            globalLang: settings.subtitlesLanguage,
            embeddedTracks: video.state.subtitlesTracks,
            extraTracks: video.state.extraSubtitlesTracks,
            langEquals: langMatches,
            pickByLanguage: pickSubtitlesTrack,
        });

        if (decision.action === 'ai') {
            // The series' AI choice: generate from this episode's track in the
            // remembered audio language (or the playing one), once the audio
            // tracks are known. Nothing is recorded: it is the default, not a pick.
            if (!generate.supported) return;
            const aid = variantForChoice({
                audioTracks: video.state.audioTracks,
                audioLanguage: decision.audioLanguage,
                playing: audioTrackAid(video.state.selectedAudioTrackId),
                langEquals: langMatches,
            });
            if (aid === null) return;
            defaultTrackSelected.current = true;
            // Refused (no model, no usable GPU): decide again without the AI
            // choice, so the language default still picks a track.
            addAiVariant(aid, false, () => {
                defaultTrackSelected.current = false;
                setAiDefaultRefused(true);
            });
            return;
        }
        if (decision.action === 'off') {
            if (video.state.selectedSubtitlesTrackId !== null || video.state.selectedExtraSubtitlesTrackId !== null) {
                video.setSubtitlesTrack(null);
                video.setExtraSubtitlesTrack(null);
            }
        } else if (decision.action === 'select' && decision.embedded) {
            if (video.state.selectedSubtitlesTrackId !== decision.id ||
                video.state.selectedExtraSubtitlesTrackId !== null) {
                video.setSubtitlesTrack(decision.id);
            }
        } else if (decision.action === 'select') {
            if (video.state.selectedExtraSubtitlesTrackId !== decision.id ||
                video.state.selectedSubtitlesTrackId !== null) {
                video.setExtraSubtitlesTrack(decision.id);
            }
        }

        if (decision.final) {
            defaultTrackSelected.current = true;
        }
    }, [
        addAiVariant,
        aiDefaultRefused,
        generate.supported,
        player.streamState,
        storedChoice,
        settings.subtitlesLanguage,
        video.state.audioTracks,
        video.state.selectedAudioTrackId,
        video.state.extraSubtitlesTracks,
        video.state.selectedExtraSubtitlesTrackId,
        video.state.selectedSubtitlesTrackId,
        video.state.subtitlesTracks,
    ]);

    useEffect(() => {
        if (video.state.stream === null) {
            return;
        }

        const delay = player.streamState?.subtitleDelay;
        if (typeof delay === 'number') {
            video.setSubtitlesDelay(delay);
        }

        const size = player.streamState?.subtitleSize;
        if (typeof size === 'number') {
            video.setSubtitlesSize(size);
        }

        const offset = player.streamState?.subtitleOffset;
        if (typeof offset === 'number') {
            applyOffset(offset);
        }
    }, [applyOffset, player.streamState, video.state.stream]);

    // The chrome changed (faded, up, subtitles menu opened or closed):
    // re-apply the intended offset for it, riding a short easeOut tween so the
    // subtitles glide with the chrome instead of jumping. Falls back to the
    // settings default when nothing has been applied yet.
    useEffect(() => {
        const base = intendedOffset.current ?? settingsRef.current.subtitlesOffset;
        if (typeof base === 'number') {
            writeOffset(appliedSubtitlesOffset(base, chromeLiftPercent(), chrome), true);
        }
    }, [chrome, writeOffset]);

    useEffect(() => () => offsetTween.current?.stop(), []);

    useEffect(() => {
        defaultTrackSelected.current = false;
        lastSelectedTrack.current = null;
        setAiDefaultRefused(false);
    }, [video.state.stream]);

    useEffect(() => {
        if (!hasTracks) {
            closeSubtitlesMenu();
        }
    }, [closeSubtitlesMenu, hasTracks]);

    useEffect(() => {
        const onSubtitlesTrackLoaded = () => {
            toast.show({
                type: 'success',
                title: t('PLAYER_SUBTITLES_LOADED'),
                message: t('PLAYER_SUBTITLES_LOADED_EMBEDDED'),
                timeout: 3000,
            });
        };

        const onExtraSubtitlesTrackLoaded = (track: SubtitleTrack, cues: [number, number][]) => {
            // The AI track is timed from the speech itself, so auto-sync has
            // nothing to correct; its cues also change with every batch, so a
            // snapshot here would go stale (empty at its first load). It reports
            // its own progress on its menu row, so no "loaded" toast either.
            if (track.generated) return;
            loadedCues.current = { trackId: track.id, cues: Array.isArray(cues) ? cues : [] };
            setCuesTrackId(track.id);
            toast.show({
                type: 'success',
                title: t('PLAYER_SUBTITLES_LOADED'),
                message: track.exclusive ?
                    t('PLAYER_SUBTITLES_LOADED_EXCLUSIVE')
                    :
                    track.local ?
                        t('PLAYER_SUBTITLES_LOADED_LOCAL')
                        :
                        t('PLAYER_SUBTITLES_LOADED_ORIGIN', { origin: track.origin }),
                timeout: 3000,
            });
        };

        const onExtraSubtitlesTrackAdded = (track: SubtitleTrack) => {
            if (track.local) {
                videoRef.current.setExtraSubtitlesTrack(track.id);
            }
        };

        video.events.on('subtitlesTrackLoaded', onSubtitlesTrackLoaded);
        video.events.on('extraSubtitlesTrackLoaded', onExtraSubtitlesTrackLoaded);
        video.events.on('extraSubtitlesTrackAdded', onExtraSubtitlesTrackAdded);
        video.events.on('implementationChanged', applySubtitleStyle);

        return () => {
            video.events.off('subtitlesTrackLoaded', onSubtitlesTrackLoaded);
            video.events.off('extraSubtitlesTrackLoaded', onExtraSubtitlesTrackLoaded);
            video.events.off('extraSubtitlesTrackAdded', onExtraSubtitlesTrackAdded);
            video.events.off('implementationChanged', applySubtitleStyle);
        };
    }, [applySubtitleStyle, t, toast, video.events]);

    onShortcut('subtitlesDelay', (combo) => {
        combo === 1 ? increaseDelay() : decreaseDelay();
    }, [increaseDelay, decreaseDelay], !menusOpen);

    onShortcut('subtitlesSize', (combo) => {
        combo === 1 ? updateSize(1) : updateSize(-1);
    }, [updateSize], !menusOpen);

    onShortcut('toggleSubtitles', () => {
        const subtitlesEnabled = video.state.selectedSubtitlesTrackId !== null ||
            video.state.selectedExtraSubtitlesTrackId !== null;

        // The shortcut is an explicit pick like the menu: off is remembered
        // as off, and turning back on remembers the track it restores.
        if (subtitlesEnabled) {
            if (video.state.selectedSubtitlesTrackId) {
                lastSelectedTrack.current = {
                    id: video.state.selectedSubtitlesTrackId,
                    embedded: true,
                };
            } else if (video.state.selectedExtraSubtitlesTrackId) {
                lastSelectedTrack.current = {
                    id: video.state.selectedExtraSubtitlesTrackId,
                    embedded: false,
                };
            }

            disableSubtitles();
            return;
        }

        const savedTrack = player.streamState?.subtitleTrack ?? lastSelectedTrack.current;
        const track = savedTrack?.id ?
            findTrackById(savedTrack.embedded ? video.state.subtitlesTracks : video.state.extraSubtitlesTracks, savedTrack.id)
            :
            undefined;
        if (track !== undefined && savedTrack) {
            savedTrack.embedded ? selectEmbeddedTrack(track) : selectExtraTrack(track);
        }
    }, [
        disableSubtitles,
        player.streamState,
        selectEmbeddedTrack,
        selectExtraTrack,
        video.state.extraSubtitlesTracks,
        video.state.selectedExtraSubtitlesTrackId,
        video.state.selectedSubtitlesTrackId,
        video.state.subtitlesTracks,
    ], !menusOpen);

    onShortcut('subtitlesMenu', () => {
        closeMenus();
        if (hasTracks) {
            toggleSubtitlesMenu();
        }
    }, [closeMenus, hasTracks, toggleSubtitlesMenu]);

    const menuProps = useMemo(() => ({
        subtitlesLanguage: settings.subtitlesLanguage,
        interfaceLanguage: settings.interfaceLanguage,
        subtitlesTracks: video.state.subtitlesTracks,
        selectedSubtitlesTrackId: video.state.selectedSubtitlesTrackId,
        // The viewer's own offset, one for both renderers (useVideo sets
        // both): the applied one may be lifted over the controls or mid-glide.
        subtitlesPosition,
        subtitlesSize: video.state.subtitlesSize,
        extraSubtitlesTracks: video.state.extraSubtitlesTracks,
        selectedExtraSubtitlesTrackId: video.state.selectedExtraSubtitlesTrackId,
        extraSubtitlesDelay: video.state.extraSubtitlesDelay,
        subtitlesDelay: video.state.subtitlesDelay,
        extraSubtitlesSize: video.state.extraSubtitlesSize,
        onSubtitlesTrackSelected: selectEmbeddedTrack,
        onExtraSubtitlesTrackSelected: selectExtraTrack,
        onSubtitlesPositionChanged: changeOffset,
        onSubtitlesSizeChanged: changeSize,
        onExtraSubtitlesDelayChanged: changeDelay,
        onExtraSubtitlesSizeChanged: changeSize,
        subtitlesAutoSync,
        onSubtitlesAutoSync: autoSync,
        subtitlesGenerate: generate,
        onSubtitlesGenerateSelect: selectGenerate,
        aiVariants: withLayoutState(variantRows(video.state.audioTracks, aiVariants.variants), layoutState),
        aiAddableTracks: addableTracks(video.state.audioTracks, aiVariants.variants),
        selectedAiVariant: aiVariants.selected,
        onAiVariantSelect: selectAiVariant,
        onAiVariantAdd: addAiVariant,
    }), [
        addAiVariant,
        aiVariants,
        selectAiVariant,
        video.state.audioTracks,
        autoSync,
        generate,
        selectGenerate,
        changeDelay,
        changeOffset,
        changeSize,
        selectEmbeddedTrack,
        subtitlesAutoSync,
        selectExtraTrack,
        settings.interfaceLanguage,
        settings.subtitlesLanguage,
        video.state.extraSubtitlesDelay,
        video.state.subtitlesDelay,
        video.state.extraSubtitlesSize,
        video.state.extraSubtitlesTracks,
        video.state.selectedExtraSubtitlesTrackId,
        video.state.selectedSubtitlesTrackId,
        subtitlesPosition,
        video.state.subtitlesSize,
        video.state.subtitlesTracks,
    ]);

    return {
        streamSubtitles,
        allSubtitleTracks: allTracks,
        extraSubtitleTracks: video.state.extraSubtitlesTracks,
        selectedExtraSubtitleTrackId: video.state.selectedExtraSubtitlesTrackId,
        subtitlesMenuProps: menuProps,
        subtitlesModelDialog: { request: modelRequest, onDownload: downloadModel, onCancel: closeModelRequest },
    };
};

export default useSubtitles;
