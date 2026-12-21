import React, { forwardRef } from 'react';
import { Captions, Volume2, Keyboard, Play, Glasses } from 'lucide-react';
import { usePlatform } from 'rillio/common';
import { Category, Option, Section, SettingsSelect, SettingsSwitch } from '../components';
import ColorInput from './ColorInput';
import usePlayerOptions from './usePlayerOptions';

type Props = {
    profile: Profile,
};

const Player = forwardRef<HTMLDivElement, Props>(({ profile }: Props, ref) => {
    const { shell } = usePlatform();
    const platform = usePlatform();

    const {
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
    } = usePlayerOptions(profile);

    return (
        <Section ref={ref} label={'SETTINGS_NAV_PLAYER'}>
            {/* The streams page's language picker is the audio language (it ranks
                the streams); the default subtitles language is set here. */}
            <Category icon={Captions} label={'SETTINGS_SECTION_SUBTITLES'}>
                <Option label={'SETTINGS_SUBTITLES_LANGUAGE'} description={'SETTINGS_SUBTITLES_LANGUAGE_DESCRIPTION'}>
                    <SettingsSelect
                        {...subtitlesLanguageSelect}
                    />
                </Option>
                <Option label={'SETTINGS_SUBTITLES_SIZE'}>
                    <SettingsSelect
                        {...subtitlesSizeSelect}
                    />
                </Option>
                <Option label={'SETTINGS_SUBTITLES_COLOR'}>
                    <ColorInput
                        {...subtitlesTextColorInput}
                    />
                </Option>
                <Option label={'SETTINGS_SUBTITLES_COLOR_BACKGROUND'}>
                    <ColorInput
                        {...subtitlesBackgroundColorInput}
                    />
                </Option>
                <Option label={'SETTINGS_SUBTITLES_COLOR_OUTLINE'}>
                    <ColorInput
                        {...subtitlesOutlineColorInput}
                    />
                </Option>
                {/* AI subtitles are recognized in the shell only. */}
                {
                    shell.active &&
                        <>
                            <Option label={'SETTINGS_AI_SUBTITLES_READING'} description={'SETTINGS_AI_SUBTITLES_READING_DESCRIPTION'}>
                                <SettingsSelect
                                    {...aiSubtitlesReadingSpeedSelect}
                                />
                            </Option>
                            <Option label={'SETTINGS_AI_SUBTITLES_LINE_LENGTH'} description={'SETTINGS_AI_SUBTITLES_LINE_LENGTH_DESCRIPTION'}>
                                <SettingsSelect
                                    {...aiSubtitlesLineLengthSelect}
                                />
                            </Option>
                            <Option label={'SETTINGS_AI_SUBTITLES_LINES'}>
                                <SettingsSelect
                                    {...aiSubtitlesLinesSelect}
                                />
                            </Option>
                            <Option label={'SETTINGS_AI_SUBTITLES_FILLERS'} description={'SETTINGS_AI_SUBTITLES_FILLERS_DESCRIPTION'}>
                                <SettingsSwitch
                                    {...aiSubtitlesFillersToggle}
                                />
                            </Option>
                            <Option label={'SETTINGS_AI_SUBTITLES_OTHER_LANGUAGES'} description={'SETTINGS_AI_SUBTITLES_OTHER_LANGUAGES_DESCRIPTION'}>
                                <SettingsSelect
                                    {...aiSubtitlesOtherLanguagesSelect}
                                />
                            </Option>
                        </>
                }
            </Category>
            <Category icon={Volume2} label={'SETTINGS_SECTION_AUDIO'}>
                <Option label={'SETTINGS_DEFAULT_AUDIO_TRACK'} description={'SETTINGS_AUDIO_LANGUAGE_DESCRIPTION'}>
                    <SettingsSelect
                        {...audioLanguageSelect}
                    />
                </Option>
                <Option label={'SETTINGS_SURROUND_SOUND'}>
                    <SettingsSwitch
                        {...surroundSoundToggle}
                    />
                </Option>
            </Category>
            <Category icon={Keyboard} label={'SETTINGS_SECTION_CONTROLS'}>
                <Option label={'SETTINGS_SEEK_KEY'}>
                    <SettingsSelect
                        {...seekTimeDurationSelect}
                    />
                </Option>
                <Option label={'SETTINGS_SEEK_KEY_SHIFT'}>
                    <SettingsSelect
                        {...seekShortTimeDurationSelect}
                    />
                </Option>
                <Option label={'SETTINGS_PLAY_IN_BACKGROUND'}>
                    <SettingsSwitch
                        disabled={true}
                        {...playInBackgroundToggle}
                    />
                </Option>
            </Category>
            <Category icon={Play} label={'SETTINGS_SECTION_AUTO_PLAY'}>
                <Option label={'SETTINGS_AUTO_PICK'} description={'SETTINGS_AUTO_PICK_DESCRIPTION'}>
                    <SettingsSelect
                        {...autoPickSelect}
                    />
                </Option>
                <Option label={'AUTO_PLAY'}>
                    <SettingsSwitch
                        {...bingeWatchingToggle}
                    />
                </Option>
                <Option label={'SETTINGS_NEXT_VIDEO_POPUP_DURATION'}>
                    <SettingsSelect
                        {...nextVideoPopupDurationSelect}
                    />
                </Option>
                <Option label={'Offer to preload the next episode'}>
                    <SettingsSwitch
                        {...nextEpisodePreloadToggle}
                    />
                </Option>
            </Category>
            <Category icon={Glasses} label={'SETTINGS_SECTION_ADVANCED'}>
                <Option label={'SETTINGS_PLAY_IN_EXTERNAL_PLAYER'}>
                    <SettingsSelect
                        {...playInExternalPlayerSelect}
                    />
                </Option>
                {
                    shell.active &&
                        <Option label={'SETTINGS_HWDEC'}>
                            <SettingsSwitch
                                {...hardwareDecodingToggle}
                            />
                        </Option>
                }
                {
                    shell.active && shell.capabilities.gpuVideoProcessing &&
                        <Option label={'SETTINGS_GPU_VIDEO_PROCESSING'}>
                            <SettingsSwitch
                                {...gpuVideoProcessingToggle}
                            />
                        </Option>
                }
                {
                    shell.active && platform.name === 'windows' &&
                        <Option label={'SETTINGS_VIDEO_MODE'}>
                            <SettingsSelect
                                {...videoModeSelect}
                            />
                        </Option>
                }
                {
                    shell.active &&
                        <Option label={'SETTINGS_PAUSE_MINIMIZED'}>
                            <SettingsSwitch
                                {...pauseOnMinimizeToggle}
                            />
                        </Option>
                }
                {
                    shell.active &&
                        <Option label={'SETTINGS_ASS_SUBTITLES_STYLING'}>
                            <SettingsSwitch
                                {...assSubtitlesStylingToggle}
                            />
                        </Option>
                }
            </Category>
        </Section>
    );
});

Player.displayName = 'Player';

export default Player;
