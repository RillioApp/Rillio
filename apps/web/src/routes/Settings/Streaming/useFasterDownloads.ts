import useTorrentSetting from './useTorrentSetting';

// Rillio-specific "faster downloads" toggle: it drives the streaming server's
// inbound listen port + UPnP. The engine reads the preference at startup, so
// a change takes effect on the next app launch.

const MESSAGES = {
    on: 'SETTINGS_FASTER_DOWNLOADS_ON',
    off: 'SETTINGS_FASTER_DOWNLOADS_OFF',
    note: 'SETTINGS_FASTER_DOWNLOADS_RESTART',
    failed: 'SETTINGS_FASTER_DOWNLOADS_FAILED',
};

const useFasterDownloads = (streamingServerUrl?: string | null) =>
    useTorrentSetting(streamingServerUrl, 'listenEnabled', MESSAGES);

export default useFasterDownloads;
