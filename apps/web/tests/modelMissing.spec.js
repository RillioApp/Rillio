// Copyright (C) 2017-2026 Smart code 203358507

const { modelMissingBytes, noGpuMessage } = require('../src/routes/Player/modelMissing');

describe('noGpuMessage', () => {
    it('reads the viewer-facing text from the no-GPU refusal', () => {
        expect(noGpuMessage('no-gpu:AI subtitles need a graphics card.')).toBe('AI subtitles need a graphics card.');
    });

    it('is null for every other message', () => {
        expect(noGpuMessage('model-missing:12')).toBeNull();
        expect(noGpuMessage('AI subtitles cannot run on X (vulkan): lost')).toBeNull();
        expect(noGpuMessage(undefined)).toBeNull();
    });
});

describe('modelMissingBytes', () => {
    it('reads the size from the shell refusal', () => {
        expect(modelMissingBytes('model-missing:853484700')).toBe(853484700);
        expect(modelMissingBytes('  model-missing:12 ')).toBe(12);
    });

    it('is null for every other message, so real errors still show', () => {
        expect(modelMissingBytes('AI subtitles need a graphics card (Vulkan or DirectX 12), and none was found on this computer.')).toBeNull();
        expect(modelMissingBytes('model-missing:')).toBeNull();
        expect(modelMissingBytes('error: model-missing:5')).toBeNull();
        expect(modelMissingBytes(undefined)).toBeNull();
    });
});
