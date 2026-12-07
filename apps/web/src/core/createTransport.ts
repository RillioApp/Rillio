import Bridge from '@rillio/core-web/bridge';
import { getItem, setItem, removeItem } from 'rillio/common/profileStorage';
import { getServerUrl, isServerUrlReady, subscribeServerUrl } from 'rillio/common/serverAddress';
import { isShell } from 'rillio/common/Platform/shell/isShell';

// The wasm core's storage RPC resolves ['rillioStorage', ...] on window (see
// crates/core-web/src/worker.js): every core bucket read/write lands in the
// ACTIVE profile's namespace. Must exist before the worker's first storage
// call; defining it before the Bridge is constructed guarantees that.
(window as any).rillioStorage = { getItem, setItem, removeItem };

const worker = new Worker(`${process.env.COMMIT_HASH}/scripts/worker.js`);
const bridge = new Bridge(window, worker);

// Post-init dispatches must not race core startup: the wasm runtime only
// exists once `init` has resolved, so anything this module wants to dispatch
// on its own waits on this promise (set by the wrapped `init` below).
let resolveCoreInitialized: () => void;
const coreInitialized = new Promise<void>((resolve) => { resolveCoreInitialized = resolve; });

// In the shell the worker never sends a symbolic request before the real
// address arrives (crates/core-web/src/serverOrigin.js): it waits, and a wait
// past its bound fails loudly. A probe that failed that way leaves
// streamingServer.baseUrl null and nothing ever re-probes - every playback
// would then die as UNSUPPORTED_STREAM. So once the real address has reached
// the worker, re-load the model exactly once IF the probe failed.
//
// Only then: a probe still waiting at the gate completes on its own, and an
// unconditional reload raced it (dev-shell proof 2026-12-07: two /settings
// probes 2 ms apart, settings flipped Ready -> Loading -> Ready with the same
// baseUrl, and the Player's load effect, keyed on baseUrl, ran in the Loading
// gap and never again: the player sat with no video).
let streamingServerReloaded = false;
const reloadStreamingServerIfProbeFailed = (): void => {
    if (streamingServerReloaded) return;
    coreInitialized
        .then(() => bridge.call(['getState'], ['streaming_server']))
        .then((state: any) => {
            if (streamingServerReloaded || state?.settings?.type !== 'Err') return;
            streamingServerReloaded = true;
            return bridge.call(['dispatch'], [{ action: 'StreamingServer', args: { action: 'Reload' } }]);
        })
        .catch((error: unknown) => console.error('createTransport: re-probing the streaming server after the address handshake failed', error));
};

// The core keeps speaking HTTP to the streaming server, but the url it builds
// comes from the SYMBOLIC setting (common/serverAddress explains why that must
// not hold a dynamic port), so the worker needs the real address to rewrite
// outgoing requests at its fetch edge (crates/core-web/src/env.rs). Push it now
// if the shell handshake already resolved, and again the moment it does.
const pushServerUrl = (url: string): void => {
    bridge.call(['setStreamingServerUrl'], [url])
        .then(() => {
            // Whatever the address, 11470 included: the gate can fail a probe
            // by its timeout on any boot (an engine that binds late), and the
            // reload still happens only if the probe did fail. The check waits
            // for the rewrite to be in place (this then-chain), so a re-probe
            // goes to the real port.
            reloadStreamingServerIfProbeFailed();
        })
        .catch((error: unknown) => console.error('createTransport: handing the server address to the core worker failed', error));
};
if (isServerUrlReady()) pushServerUrl(getServerUrl());
subscribeServerUrl(pushServerUrl);

const createTransport = (): CoreTransport => {
    const init = (args: object): Promise<void> => {
        // In the shell the symbolic port may be another process's: the worker
        // holds every server request until the shell reports the real one.
        // isShell() keys on __TAURI_INTERNALS__, which Tauri injects before any
        // page script, so it is settled here.
        return bridge.call(['init'], [{ ...args, awaitStreamingServerUrl: isShell() }]).then(() => {
            resolveCoreInitialized();
        });
    };

    const getState = (model: string): Promise<object> => {
        return bridge.call(['getState'], [model]);
    };

    const dispatch = (action: DispatchAction, model?: string): Promise<void> => {
        return bridge.call(['dispatch'], [action, model]);
    };

    const encodeStream = (stream: Stream): Promise<string> => {
        return bridge.call(['encodeStream'], [stream]);
    };

    const decodeStream = (stream: string): Promise<Stream> => {
        return bridge.call(['decodeStream'], [stream]);
    };

    // The player's next-episode rule (core Stream::is_binge_match, see
    // crates/core-web binge_match): the index of the first candidate that
    // continues `anchor`, or null.
    const bingeMatch = (anchor: Stream, candidates: object[]): Promise<number | null> => {
        return bridge.call(['bingeMatch'], [anchor, candidates]);
    };

    // An addon's streams for one video, fetched and read by the core as the
    // streams page gets them, loaded into no model (crates/core-web
    // addon_streams).
    const addonStreams = (transportUrl: string, type: string, id: string): Promise<Stream[]> => {
        return bridge.call(['addonStreams'], [transportUrl, type, id]);
    };

    return {
        init,
        getState,
        dispatch,
        encodeStream,
        decodeStream,
        bingeMatch,
        addonStreams,
    };
};

export default createTransport;
