// Copyright (C) 2017-2026 Smart code 203358507

const { modelMissingBytes } = require('../src/routes/Player/modelMissing');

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
