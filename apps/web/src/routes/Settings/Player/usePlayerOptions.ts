import { useCallback, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useCore } from 'rillio/core';
import { CONSTANTS, languageNames, useLanguageSorting, usePlatform, useToast } from 'rillio/common';
import { getPreloadPromptEnabled, setPreloadPromptEnabled } from 'rillio/common/nextEpisodePreloadPrefs';
import { getAutoPickPreference, setAutoPickPreference, type AutoPickPreference } from 'rillio/common/autoPickPrefs';
import { getSubtitleLayout, setSubtitleLayout, type OtherLanguages, type ReadingSpeed, type SubtitleLayout } from 'rillio/common/subtitleLayoutPrefs';
import { ORIGINAL } from 'rillio/common/wantedStreamAudio';

const LANGUAGES_NAMES: Record<string, string> = languageNames;

// The AI subtitle line lengths offered, and the one shown for a stored
// length that is not offered.
const { AI_SUBTITLES_LINE_LENGTHS, shownLineLength } = require('./aiSubtitlesLineLengths') as {
    AI_SUBTITLES_LINE_LENGTHS: readonly number[],
    shownLineLength: (stored: number) => number,
};

const usePlayerOptions = (profile: Profile) => {
    const { t } = useTranslation();
    const core = useCore();
    const platform = usePlatform();
    const toast = useToast();

    const languageOptions = useMemo(() => Object.keys(LANGUAGES_NAMES).map((code) => ({
        value: code,
        label: LANGUAGES_NAMES[code]
    })), []);

    const { sortedOptions: sortedLanguageOptions } = useLanguageSorting(languageOptions);

    // The subtitles the player turns on by default. The streams page's
    // language picker is the AUDIO language (it ranks the streams), so the
    // subtitles language is set here again.
    const subtitlesLanguageSelect = useMemo(() => ({
        options: sortedLanguageOptions,
        value: profile.settings.subtitlesLanguage ?? '',
        onSelect: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        subtitlesLanguage: value
                    }
                }
            });
        }
    }), [profile.settings, sortedLanguageOptions]);

    const subtitlesSizeSelect = useMemo(() => ({
        options: CONSTANTS.SUBTITLES_SIZES.map((size) => ({
            value: `${size}`,
            label: `${size}%`
        })),
        value: `${profile.settings.subtitlesSize}`,
        title: () => {
            return `${profile.settings.subtitlesSize}%`;
        },
        onSelect: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        subtitlesSize: parseInt(value, 10)
                    }
                }
            });
        }
    }), [profile.settings]);

    const subtitlesTextColorInput = useMemo(() => ({
        value: profile.settings.subtitlesTextColor,
        onChange: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        subtitlesTextColor: value
                    }
                }
            });
        }
    }), [profile.settings]);

    const subtitlesBackgroundColorInput = useMemo(() => ({
        value: profile.settings.subtitlesBackgroundColor,
        onChange: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        subtitlesBackgroundColor: value
                    }
                }
            });
        }
    }), [profile.settings]);

    const assSubtitlesStylingToggle = useMemo(() => ({
        checked: profile.settings.assSubtitlesStyling,
        onClick: () => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        assSubtitlesStyling: !profile.settings.assSubtitlesStyling
                    }
                }
            });
        }
    }), [profile.settings]);

    const subtitlesOutlineColorInput = useMemo(() => ({
        value: profile.settings.subtitlesOutlineColor,
        onChange: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        subtitlesOutlineColor: value
                    }
                }
            });
        }
    }), [profile.settings]);

    // The audio language: what the streams rank for and the track the player
    // picks. Original (the title's own language, dubs ranked lower) first.
    const audioLanguageSelect = useMemo(() => ({
        options: [{ value: ORIGINAL, label: t('AUDIO_LANGUAGE_ORIGINAL') }, ...sortedLanguageOptions],
        value: profile.settings.audioLanguage,
        onSelect: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        audioLanguage: value
                    }
                }
            });
        }
    }), [profile.settings, sortedLanguageOptions, t]);

    const surroundSoundToggle = useMemo(() => ({
        checked: profile.settings.surroundSound,
        onClick: () => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        surroundSound: !profile.settings.surroundSound
                    }
                }
            });
        }
    }), [profile.settings]);

    const seekTimeDurationSelect = useMemo(() => ({
        options: CONSTANTS.SEEK_TIME_DURATIONS.map((size) => ({
            value: `${size}`,
            label: `${size / 1000} ${t('SECONDS')}`
        })),
        value: `${profile.settings.seekTimeDuration}`,
        title: () => {
            return `${profile.settings.seekTimeDuration / 1000} ${t('SECONDS')}`;
        },
        onSelect: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        seekTimeDuration: parseInt(value, 10)
                    }
                }
            });
        }
    }), [profile.settings]);

    const seekShortTimeDurationSelect = useMemo(() => ({
        options: CONSTANTS.SEEK_TIME_DURATIONS.map((size) => ({
            value: `${size}`,
            label: `${size / 1000} ${t('SECONDS')}`
        })),
        value: `${profile.settings.seekShortTimeDuration}`,
        title: () => {
            return `${profile.settings.seekShortTimeDuration / 1000} ${t('SECONDS')}`;
        },
        onSelect: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        seekShortTimeDuration: parseInt(value, 10)
                    }
                }
            });
        }
    }), [profile.settings]);

    const playInExternalPlayerSelect = useMemo(() => ({
        options: CONSTANTS.EXTERNAL_PLAYERS
            .filter(({ platforms }) => platforms.includes(platform.name))
            .map(({ label, value }) => ({
                value,
                label: t(label),
            })),
        value: profile.settings.playerType,
        title: () => {
            const selectedOption = CONSTANTS.EXTERNAL_PLAYERS.find(({ value }) => value === profile.settings.playerType);
            return selectedOption ? t(selectedOption.label, { defaultValue: selectedOption.label }) : profile.settings.playerType;
        },
        onSelect: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        playerType: value
                    }
                }
            });
        }
    }), [profile.settings]);

    const nextVideoPopupDurationSelect = useMemo(() => ({
        options: CONSTANTS.NEXT_VIDEO_POPUP_DURATIONS.map((duration) => ({
            value: `${duration}`,
            label: duration === 0 ? t('SETTINGS_DISABLED') : `${duration / 1000} ${t('SECONDS')}`
        })),
        value: `${profile.settings.nextVideoNotificationDuration}`,
        title: () => {
            return profile.settings.nextVideoNotificationDuration === 0 ?
                t('SETTINGS_DISABLED')
                :
                `${profile.settings.nextVideoNotificationDuration / 1000} ${t('SECONDS')}`;
        },
        onSelect: (value: string) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        nextVideoNotificationDuration: parseInt(value, 10)
                    }
                }
            });
        }
    }), [profile.settings]);

    const bingeWatchingToggle = useMemo(() => ({
        checked: profile.settings.bingeWatching,
        onClick: () => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        bingeWatching: !profile.settings.bingeWatching
                    }
                }
            });
        }
    }), [profile.settings]);

    // Web-only preference (localStorage): the core profile.settings schema is
    // fixed in Rust, so the next-episode preload prompt toggle cannot live
    // there. Mirrored into state so the toggle re-renders on click.
    const [nextEpisodePreloadEnabled, setNextEpisodePreloadEnabled] = useState(getPreloadPromptEnabled);
    const nextEpisodePreloadToggle = useMemo(() => ({
        checked: nextEpisodePreloadEnabled,
        onClick: () => {
            const enabled = !nextEpisodePreloadEnabled;
            setPreloadPromptEnabled(enabled);
            setNextEpisodePreloadEnabled(enabled);
        }
    }), [nextEpisodePreloadEnabled]);

    // What an episode pick plays on its own: web-only too (common/autoPickPrefs).
    const [autoPickPreference, setAutoPickPreferenceState] = useState<AutoPickPreference>(getAutoPickPreference);
    const autoPickSelect = useMemo(() => ({
        options: [
            { value: 'quality', label: t('SETTINGS_AUTO_PICK_QUALITY') },
            { value: 'speed', label: t('SETTINGS_AUTO_PICK_SPEED') },
        ],
        value: autoPickPreference,
        onSelect: (value: AutoPickPreference) => {
            // Shown only once saved: a failed save says so and the select
            // keeps the value that is really in effect.
            if (setAutoPickPreference(value)) {
                setAutoPickPreferenceState(value);
            } else {
                toast.show({ type: 'error', title: t('SETTINGS_AUTO_PICK_SAVE_FAILED'), timeout: 5000 });
            }
        }
    }), [autoPickPreference, t, toast]);

    // How AI subtitles are laid out: web-only too (common/subtitleLayoutPrefs).
    // The player re-lays-out the AI track as soon as one is saved.
    const [subtitleLayout, setSubtitleLayoutState] = useState<SubtitleLayout>(getSubtitleLayout);
    const saveSubtitleLayout = useCallback(<N extends keyof SubtitleLayout>(name: N, value: SubtitleLayout[N]) => {
        // Shown only once saved: a failed save says so and the select keeps
        // the value that is really in effect.
        if (setSubtitleLayout(name, value)) {
            setSubtitleLayoutState(getSubtitleLayout());
        } else {
            toast.show({ type: 'error', title: t('SETTINGS_AI_SUBTITLES_SAVE_FAILED'), timeout: 5000 });
        }
    }, [t, toast]);
    const aiSubtitlesReadingSpeedSelect = useMemo(() => ({
        options: [
            { value: 'slow', label: t('SETTINGS_AI_SUBTITLES_READING_SLOW') },
            { value: 'standard', label: t('SETTINGS_AI_SUBTITLES_READING_STANDARD') },
            { value: 'fast', label: t('SETTINGS_AI_SUBTITLES_READING_FAST') },
        ],
        value: subtitleLayout.readingSpeed,
        onSelect: (value: ReadingSpeed) => saveSubtitleLayout('readingSpeed', value),
    }), [saveSubtitleLayout, subtitleLayout.readingSpeed, t]);
    const aiSubtitlesLineLengthSelect = useMemo(() => ({
        options: AI_SUBTITLES_LINE_LENGTHS.map((length) => ({
            value: `${length}`,
            label: t('SETTINGS_AI_SUBTITLES_LINE_LENGTH_CHARACTERS', { chars: length }),
        })),
        value: `${shownLineLength(subtitleLayout.lineLength)}`,
        onSelect: (value: string) => saveSubtitleLayout('lineLength', parseInt(value, 10)),
    }), [saveSubtitleLayout, subtitleLayout.lineLength, t]);
    const aiSubtitlesLinesSelect = useMemo(() => ({
        options: [
            { value: '1', label: t('SETTINGS_AI_SUBTITLES_LINES_ONE') },
            { value: '2', label: t('SETTINGS_AI_SUBTITLES_LINES_TWO') },
        ],
        value: `${subtitleLayout.lines}`,
        onSelect: (value: string) => saveSubtitleLayout('lines', parseInt(value, 10)),
    }), [saveSubtitleLayout, subtitleLayout.lines, t]);
    const aiSubtitlesFillersToggle = useMemo(() => ({
        checked: subtitleLayout.showFillers,
        onClick: () => saveSubtitleLayout('showFillers', !subtitleLayout.showFillers),
    }), [saveSubtitleLayout, subtitleLayout.showFillers]);
    const aiSubtitlesOtherLanguagesSelect = useMemo(() => ({
        options: [
            { value: 'show', label: t('SETTINGS_AI_SUBTITLES_OTHER_LANGUAGES_SHOW') },
            { value: 'hide', label: t('SETTINGS_AI_SUBTITLES_OTHER_LANGUAGES_HIDE') },
        ],
        value: subtitleLayout.otherLanguages,
        onSelect: (value: OtherLanguages) => saveSubtitleLayout('otherLanguages', value),
    }), [saveSubtitleLayout, subtitleLayout.otherLanguages, t]);

    const playInBackgroundToggle = useMemo(() => ({
        checked: profile.settings.playInBackground,
        onClick: () => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        playInBackground: !profile.settings.playInBackground
                    }
                }
            });
        }
    }), [profile.settings]);

    const hardwareDecodingToggle = useMemo(() => ({
        checked: profile.settings.hardwareDecoding,
        onClick: () => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        hardwareDecoding: !profile.settings.hardwareDecoding
                    }
                }
            });
        }
    }), [profile.settings]);

    const gpuVideoProcessingToggle = useMemo(() => ({
        checked: profile.settings.gpuVideoProcessing,
        onClick: () => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        gpuVideoProcessing: !profile.settings.gpuVideoProcessing
                    }
                }
            });
        }
    }), [profile.settings]);

    const videoModeSelect = useMemo(() => ({
        options: [
            {
                value: null,
                label: t('SETTINGS_VIDEO_MODE_DEFAULT'),
            },
            {
                value: 'legacy',
                label: t('SETTINGS_VIDEO_MODE_LEGACY'),
            }
        ],
        value: profile.settings.videoMode,
        title: () => {
            return profile.settings.videoMode === 'legacy' ?
                t('SETTINGS_VIDEO_MODE_LEGACY')
                :
                t('SETTINGS_VIDEO_MODE_DEFAULT');
        },
        onSelect: (value: string | null) => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        videoMode: value,
                    }
                }
            });
        }
    }), [profile.settings]);

    const pauseOnMinimizeToggle = useMemo(() => ({
        checked: profile.settings.pauseOnMinimize,
        onClick: () => {
            core.transport.dispatch({
                action: 'Ctx',
                args: {
                    action: 'UpdateSettings',
                    args: {
                        ...profile.settings,
                        pauseOnMinimize: !profile.settings.pauseOnMinimize,
                    }
                }
            });
        }
    }), [profile.settings]);

    return {
        subtitlesLanguageSelect,
        subtitlesSizeSelect,
        subtitlesTextColorInput,
        subtitlesBackgroundColorInput,
        subtitlesOutlineColorInput,
        assSubtitlesStylingToggle,
        audioLanguageSelect,
        surroundSoundToggle,
        seekTimeDurationSelect,
        seekShortTimeDurationSelect,
        playInExternalPlayerSelect,
        nextVideoPopupDurationSelect,
        bingeWatchingToggle,
        nextEpisodePreloadToggle,
        autoPickSelect,
        aiSubtitlesReadingSpeedSelect,
        aiSubtitlesLineLengthSelect,
        aiSubtitlesLinesSelect,
        aiSubtitlesFillersToggle,
        aiSubtitlesOtherLanguagesSelect,
        playInBackgroundToggle,
        hardwareDecodingToggle,
        gpuVideoProcessingToggle,
        videoModeSelect,
        pauseOnMinimizeToggle,
    };
};

export default usePlayerOptions;
