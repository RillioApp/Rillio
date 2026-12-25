// The shell transport's sends (common/Platform/shell/shellBridge). In the
// desktop shell, `chrome.webview.postMessage` exists in every WebView2 page,
// but Tauri's IPC handler drops a message it cannot read as an invoke without
// a word (tauri 2.11 ipc/protocol.rs, a trace-level log only), and the player
// channel sends its mpv observes ONCE. A send made before the Tauri API had
// attached went there and was lost for good (forced in the dev shell: 2/2
// launches never loaded). So in the shell a send waits for the API, in order,
// and a bridge that never comes says so instead of dropping sends silently.

const { createShellSend } = require('../src/common/Platform/shell/shellBridge');

beforeEach(() => jest.useFakeTimers());
afterEach(() => jest.useRealTimers());
const flush = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
};

const setup = ({ inShell = true, waitMs = 10000 } = {}) => {
    const invoked = [];
    const posted = [];
    const errors = [];
    let api;
    const send = createShellSend({
        inShell: () => inShell,
        getApi: () => api,
        postMessage: (message) => posted.push(JSON.parse(message)),
        onError: (...args) => errors.push(args.map(String).join(' ')),
        waitMs,
        pollMs: 10,
    });
    const attach = () => {
        api = { core: { invoke: (cmd, payload) => { invoked.push([cmd, payload.method, payload.args]); return Promise.resolve(); } } };
    };
    return { send, invoked, posted, errors, attach };
};

test('in the shell, sends made before the API attaches wait for it and go out in order', async () => {
    const { send, invoked, posted, attach } = setup();
    send('mpv-observe-prop', 'path');
    send('mpv-observe-prop', 'mpv-version');
    send('rillio-stream-cb-query');
    await flush();
    expect(invoked).toEqual([]);
    attach();
    jest.advanceTimersByTime(10);
    await flush();
    expect(invoked).toEqual([
        ['shell_send', 'mpv-observe-prop', ['path']],
        ['shell_send', 'mpv-observe-prop', ['mpv-version']],
        ['shell_send', 'rillio-stream-cb-query', []],
    ]);
    expect(posted).toEqual([]);
});

test('in the shell, nothing ever goes to chrome.webview.postMessage', async () => {
    const { send, posted, attach } = setup();
    attach();
    send('app-ready');
    await flush();
    expect(posted).toEqual([]);
});

test('a bridge that never attaches is an error, not a silent drop', async () => {
    const { send, invoked, posted, errors } = setup({ waitMs: 1000 });
    send('mpv-observe-prop', 'mpv-version');
    jest.advanceTimersByTime(1000);
    await flush();
    expect(invoked).toEqual([]);
    expect(posted).toEqual([]);
    expect(errors.join('\n')).toMatch(/mpv-observe-prop/);
});

test('a bridge that attaches after a send gave up still carries the next send', async () => {
    // A missed window fails THAT send loudly; it is not a verdict on the app's
    // life. The next action waits on its own terms and goes out.
    const { send, invoked, errors, attach } = setup({ waitMs: 1000 });
    send('mpv-observe-prop', 'mpv-version');
    jest.advanceTimersByTime(1000);
    await flush();
    expect(errors).toHaveLength(1);
    attach();
    send('mpv-observe-prop', 'mpv-version');
    await flush();
    expect(invoked).toEqual([['shell_send', 'mpv-observe-prop', ['mpv-version']]]);
    expect(errors).toHaveLength(1);
});

test('each send waits its own full window, counted from when it was made', async () => {
    const { send, invoked, errors, attach } = setup({ waitMs: 1000 });
    send('first');
    jest.advanceTimersByTime(900);
    await flush();
    send('second');
    jest.advanceTimersByTime(100);
    await flush();
    // `first` gave up at 1000 ms; `second`, made at 900 ms, waits until 1900.
    expect(errors.join('\n')).toMatch(/first/);
    expect(errors.join('\n')).not.toMatch(/second/);
    jest.advanceTimersByTime(500);
    await flush();
    attach();
    jest.advanceTimersByTime(10);
    await flush();
    expect(invoked).toEqual([['shell_send', 'second', []]]);
    expect(errors).toHaveLength(1);
});

test('sends that wait on a late bridge still go out in the order they were made', async () => {
    const { send, invoked, errors, attach } = setup({ waitMs: 1000 });
    send('lost');
    jest.advanceTimersByTime(1000);
    await flush();
    send('a');
    send('b');
    send('c');
    jest.advanceTimersByTime(300);
    await flush();
    attach();
    jest.advanceTimersByTime(10);
    await flush();
    expect(invoked.map(([, method]) => method)).toEqual(['a', 'b', 'c']);
    expect(errors).toHaveLength(1);
});

test('a send answers whether the shell took it, and never rejects', async () => {
    const errors = [];
    const make = (invoke, options = {}) => createShellSend({
        inShell: () => true,
        getApi: () => invoke && { core: { invoke } },
        postMessage: () => { throw new Error('no host'); },
        onError: (...args) => errors.push(args),
        waitMs: 1000,
        ...options,
    });
    await expect(make(() => Promise.resolve(null))('taken')).resolves.toBe(true);
    expect(errors).toHaveLength(0);
    await expect(make(() => Promise.reject(new Error('refused')))('refused')).resolves.toBe(false);
    await expect(make(() => { throw new Error('broken'); })('threw')).resolves.toBe(false);
    const never = make(null)('never');
    jest.advanceTimersByTime(1000);
    await expect(never).resolves.toBe(false);
    await expect(make(null, { inShell: () => false })('unposted')).resolves.toBe(false);
    expect(errors).toHaveLength(4);
});

test('outside the shell (the legacy WebView host) sends still post', async () => {
    const { send, posted, invoked } = setup({ inShell: false });
    send('app-ready');
    await flush();
    expect(invoked).toEqual([]);
    expect(posted).toEqual([{ id: 0, type: 6, args: ['app-ready'] }]);
});
