// Starting AI subtitles (routes/Player/aiStart): the order of starts, what a
// refused start gives back, and what a refused series default falls back to.
// Review 1 of 0.1.54: P2-2 and P3-1.

const { createStartQueue, selectionToRestore, choiceForDefault } = require('../src/routes/Player/aiStart');

const deferred = () => {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
    return { promise, resolve, reject };
};
const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe('createStartQueue: one start at a time, the last one wins', () => {
    it('sends a start only after the one before it was answered, in call order', async () => {
        const sent = [];
        const answers = [];
        const queue = createStartQueue((args) => {
            sent.push(args.audioTrack);
            const answer = deferred();
            answers.push(answer);
            return answer.promise;
        });
        const a = queue.start({ audioTrack: 1 });
        const b = queue.start({ audioTrack: 2 });
        await flush();
        expect(sent).toEqual([1]);
        answers[0].resolve();
        await flush();
        expect(sent).toEqual([1, 2]);
        answers[1].resolve();
        // A was overtaken while it was in flight: its outcome is not acted on.
        await expect(a).resolves.toEqual({ superseded: true });
        await expect(b).resolves.toEqual({ superseded: false });
    });

    it('drops starts that were overtaken before they were sent', async () => {
        const sent = [];
        const first = deferred();
        const queue = createStartQueue((args) => {
            sent.push(args.audioTrack);
            return args.audioTrack === 1 ? first.promise : Promise.resolve();
        });
        const a = queue.start({ audioTrack: 1 });
        const b = queue.start({ audioTrack: 2 });
        const c = queue.start({ audioTrack: 3 });
        first.resolve();
        await expect(b).resolves.toEqual({ superseded: true });
        await expect(c).resolves.toEqual({ superseded: false });
        await expect(a).resolves.toEqual({ superseded: true });
        expect(sent).toEqual([1, 3]);
    });

    it('passes the refusal of the newest start on, and an overtaken refusal is only superseded', async () => {
        const first = deferred();
        const queue = createStartQueue((args) => (args.audioTrack === 1 ? first.promise : Promise.reject(new Error('NO_GPU'))));
        const a = queue.start({ audioTrack: 1 });
        const b = queue.start({ audioTrack: 2 });
        first.reject(new Error('MODEL_MISSING:1'));
        await expect(a).resolves.toEqual({ superseded: true });
        await expect(b).rejects.toThrow('NO_GPU');
    });

    it('a send that throws at once is a refusal, and the queue keeps going', async () => {
        const queue = createStartQueue((args) => {
            if (args.audioTrack === 1) throw new Error('boom');
            return Promise.resolve();
        });
        await expect(queue.start({ audioTrack: 1 })).rejects.toThrow('boom');
        await expect(queue.start({ audioTrack: 2 })).resolves.toEqual({ superseded: false });
    });
});

describe('selectionToRestore: a refused start gives the viewer their subtitles back', () => {
    const from = { embedded: 'EMBEDDED_3', extra: null };

    it('restores what was selected before the AI pick', () => {
        // The AI track was selected (or its selection is still on the way).
        expect(selectionToRestore({ current: { embedded: null, extra: 'GENERATED' }, from, generatedId: 'GENERATED' })).toEqual(from);
        expect(selectionToRestore({ current: from, from, generatedId: 'GENERATED' })).toEqual(from);
    });

    it('leaves a selection the viewer made since then alone', () => {
        const since = { embedded: null, extra: 'addon-eng' };
        expect(selectionToRestore({ current: since, from, generatedId: 'GENERATED' })).toBeNull();
    });
});

describe('choiceForDefault: a series AI default that cannot start falls back', () => {
    const ai = { kind: 'ai', audioLanguage: 'eng' };

    it('keeps the series choice until a start was refused', () => {
        expect(choiceForDefault(ai, false)).toBe(ai);
    });

    it('reads as no choice once refused, so the language default decides', () => {
        expect(choiceForDefault(ai, true)).toBeNull();
    });

    it('never touches a choice that is not AI', () => {
        const off = { kind: 'off' };
        expect(choiceForDefault(off, true)).toBe(off);
        expect(choiceForDefault(null, true)).toBeNull();
    });
});
