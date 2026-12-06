import React, { forwardRef, useCallback } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'lucide-react';
import { useToast } from 'rillio/common';
import { Button } from 'rillio/components/ui/button';
import { Section, Option, SettingsSelect, SettingsSwitch } from '../components';
import URLsManager from './URLsManager';
import useStreamingOptions from './useStreamingOptions';
import useFasterDownloads, { Incoming } from './useFasterDownloads';
import useTorrentSetting from './useTorrentSetting';
import { useIsShell } from 'rillio/common/Platform/shell/isShell';

const PROBE_COLOUR_MESSAGES = {
    on: 'SETTINGS_PROBE_COLOUR_ON',
    off: 'SETTINGS_PROBE_COLOUR_OFF',
    failed: 'SETTINGS_PROBE_COLOUR_FAILED',
};

// One plain sentence for what incoming connections are doing right now.
const incomingStatusText = (t: (key: string, options?: Record<string, unknown>) => string, incoming: Incoming): string => {
    switch (incoming.state) {
        case 'open': {
            const open = t('SETTINGS_INCOMING_OPEN', { port: incoming.port, peers: incoming.peersConnected });
            switch (incoming.upnp) {
                case 'mapped': return `${open} ${t('SETTINGS_INCOMING_UPNP_MAPPED')}`;
                case 'searching': return `${open} ${t('SETTINGS_INCOMING_UPNP_SEARCHING')}`;
                case 'no-router': return `${open} ${t('SETTINGS_INCOMING_UPNP_NO_ROUTER')}`;
                case 'refused': return `${open} ${t('SETTINGS_INCOMING_UPNP_REFUSED')}`;
                default: return open;
            }
        }
        case 'waiting': return t('SETTINGS_INCOMING_WAITING');
        case 'off': return t('SETTINGS_INCOMING_OFF');
        case 'proxy': return t('SETTINGS_INCOMING_PROXY');
        case 'failed': return t('SETTINGS_INCOMING_FAILED', { error: incoming.error ?? '' });
        default: return '';
    }
};

type Props = {
    profile: Profile,
    streamingServer: StreamingServer,
};

const Streaming = forwardRef<HTMLDivElement, Props>(({ profile, streamingServer }: Props, ref) => {
    const { t } = useTranslation();
    const toast = useToast();

    const {
        streamingServerRemoteUrlInput,
        remoteEndpointSelect,
        cacheSizeSelect,
        torrentProfileSelect,
        transcodingProfileSelect,
    } = useStreamingOptions(streamingServer);

    const fasterDownloads = useFasterDownloads(profile.settings.streamingServerUrl);
    // The prober is the desktop shell's (a headless player); elsewhere only
    // release names and remembered results tell a stream's colour.
    const isShell = useIsShell();
    const probeColour = useTorrentSetting(profile.settings.streamingServerUrl, 'probeColour', PROBE_COLOUR_MESSAGES);

    const onCopyRemoteUrl = useCallback(() => {
        if (streamingServer.remoteUrl) {
            navigator.clipboard.writeText(streamingServer.remoteUrl);

            toast.show({
                type: 'success',
                title: t('SETTINGS_REMOTE_URL_COPIED'),
                timeout: 2500,
            });
        }
    }, [streamingServer.remoteUrl]);

    return (
        <Section ref={ref} label={'SETTINGS_NAV_STREAMING'}>
            <URLsManager />
            {
                streamingServerRemoteUrlInput.value !== null &&
                    <Option label={'SETTINGS_REMOTE_URL'}>
                        <div className="flex w-full items-center gap-4 overflow-hidden">
                            <div className="flex-auto truncate px-4 text-fg" title={streamingServerRemoteUrlInput.value}>
                                {streamingServerRemoteUrlInput.value}
                            </div>
                            <Button
                                variant="ghost"
                                title={t('SETTINGS_COPY_REMOTE_URL')}
                                onClick={onCopyRemoteUrl}
                                className="size-10 flex-none bg-surface-hover p-0 text-fg opacity-100 hover:brightness-110 active:scale-95"
                            >
                                <Link className="size-4 text-fg" />
                            </Button>
                        </div>
                    </Option>
            }
            {
                profile.auth !== null && profile.auth.user !== null && remoteEndpointSelect !== null &&
                    <Option label={'SETTINGS_HTTPS_ENDPOINT'}>
                        <SettingsSelect
                            {...remoteEndpointSelect}
                        />
                    </Option>
            }
            {
                cacheSizeSelect !== null &&
                    <Option label={'SETTINGS_SERVER_CACHE_SIZE'}>
                        <SettingsSelect
                            {...cacheSizeSelect}
                        />
                    </Option>
            }
            {
                torrentProfileSelect !== null &&
                    <Option label={'SETTINGS_SERVER_TORRENT_PROFILE'}>
                        <SettingsSelect
                            {...torrentProfileSelect}
                        />
                    </Option>
            }
            {
                fasterDownloads.available &&
                    <>
                        <Option className="mb-2" label={'SETTINGS_INCOMING'}>
                            <SettingsSwitch
                                className="ml-auto"
                                checked={fasterDownloads.enabled}
                                onClick={fasterDownloads.toggle}
                            />
                        </Option>
                        <div className="mb-8 text-sm leading-5 text-fg-muted">
                            <div>{t('SETTINGS_INCOMING_EXPLAIN')}</div>
                            {
                                fasterDownloads.incoming !== null &&
                                    <div className="text-fg">{incomingStatusText(t, fasterDownloads.incoming)}</div>
                            }
                        </div>
                    </>
            }
            {
                isShell && probeColour.available &&
                    <Option label={'SETTINGS_PROBE_COLOUR'} description={'SETTINGS_PROBE_COLOUR_DESC'}>
                        <SettingsSwitch
                            className="ml-auto"
                            checked={probeColour.enabled}
                            onClick={probeColour.toggle}
                        />
                    </Option>
            }
            {
                transcodingProfileSelect !== null &&
                    <Option label={'SETTINGS_TRANSCODE_PROFILE'}>
                        <SettingsSelect
                            {...transcodingProfileSelect}
                        />
                    </Option>
            }
        </Section>
    );
});

Streaming.displayName = 'Streaming';

export default Streaming;
