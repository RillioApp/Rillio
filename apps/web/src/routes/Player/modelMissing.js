// Copyright (C) 2017-2026 Smart code 203358507

// The shell refuses to start AI subtitles while their speech model is not
// installed (src-tauri asr.rs MODEL_MISSING) with "model-missing:<bytes to
// download>": the web asks the viewer, and their yes starts again with the
// download allowed. Nothing downloads without that yes.

/**
 * The bytes the model download needs, from the start's refusal; null for
 * any other message (a real error, shown as one).
 * @param {unknown} message
 * @returns {number | null}
 */
const modelMissingBytes = (message) => {
    const match = /^model-missing:(\d+)$/.exec(String(message).trim());
    return match ? Number(match[1]) : null;
};

/**
 * The viewer-facing text of the shell's no-GPU refusal (asr.rs NO_GPU,
 * "no-gpu:<text>"); null for any other message. An automatic start keeps it
 * quiet, a pick of AI shows it.
 * @param {unknown} message
 * @returns {string | null}
 */
const noGpuMessage = (message) => {
    const match = /^no-gpu:([\s\S]+)$/.exec(String(message).trim());
    return match ? match[1].trim() : null;
};

module.exports = { modelMissingBytes, noGpuMessage };
