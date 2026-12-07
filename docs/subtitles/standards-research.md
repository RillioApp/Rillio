# Subtitle timing, length and line-breaking standards (research for AI subtitles)

Written 2026-12-07. Research only, no code changed. Purpose: redesign how Rillio segments,
times and displays AI-generated subtitles (Qwen3-ASR output, timed from voice-activity
regions). Every number below was read from the source linked next to it on 2026-12-07,
not recalled. Where a source could not be read, that is said in place and in
[What could not be verified](#6-what-could-not-be-verified).

Frame conversions use 24 fps (Netflix writes its timing rules for 24 fps, where "half a
second" is 12 frames): 1 frame = 41.7 ms, 2 frames = 83 ms, 12 frames = 500 ms,
20 frames = 833 ms. At 25 fps, 2 frames = 80 ms and 4 frames = 160 ms.

## Summary table

| Source | Chars per line | Lines | Reading speed (adult / children) | Min duration | Max duration | Min gap, chaining | In-time vs speech | Out-time vs speech |
|---|---|---|---|---|---|---|---|---|
| Netflix (general + timing + English) | 42 (English) | 2 | 20 cps / 17 cps | 5/6 s (20 frames at 24 fps) | 7 s | 2 frames; gaps of 3-11 frames closed to 2; otherwise gap >= 0.5 s | on first frame of audio, within 1-2 frames | at least 0.5 s after audio ends |
| Netflix Japanese | 13 full-width (horizontal), 11 (vertical); SDH 16 | 2 | 4 cps (SDH 7 cps), same for children | as general | as general | as general | as general | as general |
| Netflix Simplified Chinese | 16 | 2 | 9 cps / 7 cps (SDH 11 / 9) | as general | as general | as general | as general | as general |
| Prime Video | 42 (Japanese 13 horizontal, 11 vertical; Thai 37) | 2 | 17 cps / 13 cps (up to 22 as last resort; Japanese 4) | about 5/6 s | 7 s | 2 frames | within 3 frames of audio | (shot-change rules only) |
| BBC Subtitle Guidelines | 37 (broadcast Teletext); online: 68% of 16:9 width | 2 (3 for 9:16) | 160-180 wpm (0.33-0.375 s per word); children: follow speech, slower when not age-appropriate | about 0.3 s per word | (none stated) | a gap only if >= 1 s, preferably 1.5 s | coincide with speech onset; never anticipate by > 1.5 s; never > 2 s late | roughly with end of speech; never hang > 1.5 s |
| Ofcom (via BBC R&D) | - | - | not exceed 160-180 wpm; over 200 wpm hard for many | - | - | - | - | - |
| ESIST Code (Carroll and Ivarsson 1998) | (none) | 2 | "regular viewer reading rhythm" | 1 s | 7 s (songs excepted) | 4 frames | follow speech rhythm | follow speech rhythm |
| DCMP Captioning Key (US) | (none stated on current pages) | 2 (3-4 if graphics) | 130 / 140 / 160 wpm by education level | 40 frames (1 s 10 frames) | 6 s | - | - | - |
| Subtitle Edit default profile | 43 | 2 | optimal 15 cps, max 25 cps | 1000 ms | 8000 ms | 24 ms | - | - |
| Subtitle Edit "Netflix (English)" profile | 42 | 2 | optimal 15, max 20 cps | 833 ms | 7007 ms | 83 ms | - | - |
| Whisper CLI | no default (`--max_line_width` opt-in) | no default (`--max_line_count`) | - | - | - | new cue on a pause > 3.0 s | - | - |
| Research (Szarkowska and Gerber-Moron 2018) | - | - | 12, 16, 20 cps tested: no comprehension loss at 20 cps | - | - | - | - | - |

### Recommended Rillio defaults (detail and reasoning in section 5)

| Setting | Recommended default | Source | Rillio today (`transcribe.rs`) |
|---|---|---|---|
| Max chars per line, Latin / Cyrillic | 42 | Netflix English, Prime Video | no limit |
| Max chars per line, Chinese | 16 | Netflix Simplified Chinese | no limit |
| Max chars per line, Japanese | 16 for "as spoken", 13 when translated into Japanese | Netflix Japanese (SDH 16, standard 13) | no limit |
| Character counting for CJK | full-width = 1, half-width = 0.5 | Netflix Japanese | - |
| Max lines | 2 | every source read | - |
| Reading speed target | 15 cps (Latin) | Subtitle Edit optimal; BBC 160-180 wpm is about 13-15 cps | 18 cps (55 ms per char) |
| Reading speed max | 20 cps (Latin), 9 cps (Chinese), 7 cps (Japanese, spoken = SDH-like) | Netflix English, Simplified Chinese, Japanese SDH | 18 cps |
| Min duration | 1000 ms, hard floor 833 ms | ESIST, Subtitle Edit / Netflix | 1200 ms |
| Max duration | 7000 ms | Netflix, Prime, ESIST | none |
| Min gap | 2 frames of the playing video (83 ms at 24 fps) | Netflix, Prime | 80 ms |
| Chaining | gaps under 500 ms closed to the min gap | Netflix | none |
| Lead-in | in-time on the speech onset (0 to 2 frames early), never the padded VAD start | Netflix, Prime, BBC | region start incl. 200 ms pad (if the padded start is used) |
| Lead-out | out-time = speech end + 500 ms, may stretch to + 1500 ms for reading time, clipped to next cue minus gap | Netflix (>= 0.5 s), BBC (<= 1.5 s hang) | by character share |
| Subtitle box width | 68% of the video width for 16:9 (90% for 4:3, 1:1, 9:16), centred | BBC online; equals EBU R 95 4:3 caption-safe width | full width minus mpv default margins |

## 1. Per-source findings

### 1.1 Netflix Timed Text Style Guide

General Requirements, <https://partnerhelp.netflixstudios.com/hc/en-us/articles/215758617-Timed-Text-Style-Guide-General-Requirements>
- Duration: minimum "5/6 (five-sixths) of a second per subtitle event (e.g. 20 frames for 24fps)"; maximum "7 seconds per subtitle event".
- Lines: "2 lines maximum".
- Position: centre justified, top or bottom of screen (Japanese also allows vertical).
- This page states no characters per line, reading speed, gap or safe-area values; those are in the language and timing pages.

Subtitle Timing Guidelines, <https://partnerhelp.netflixstudios.com/hc/en-us/articles/360051554394-Timed-Text-Style-Guide-Subtitle-Timing-Guidelines>
- Written for 24 fps, "where 'half a second' is 12 frames"; other rates scale.
- In-time: "on the first frame of audio or as close to it as possible (within 1-2 frames of the first frame of audio is acceptable)".
- Out-time: "should ideally be at least half a second past the timecode at which the audio ends".
- Min gap: "Subtitles must have a minimum of 2 frames between them."
- Chaining: "In 24fps content, any gaps between subtitles of 3-11 frames inclusive must be closed to 2 frames." Gaps "either be 2 frames or half a second or more".
- Shot changes: if an out-time is within half a second of the last frame before a shot change, extend it to the shot change, keeping the 2-frame gap; if dialogue ends before a shot change with no subtitle after, still end 2 frames before the cut. Dialogue starting on or within half a second after a cut starts at the cut. A subtitle crossing a cut must start at least half a second before it (or move to the first frame of the new shot) and end 2 frames before it or at least half a second after it.
- Minimum duration repeated here as "20 frames (or 4/5 sec)" (note: 20 frames at 24 fps is 0.833 s, which the general page calls 5/6 s; the "4/5" is Netflix's own rounding).
- "Borrowing time": merge adjacent subtitles to improve reading rhythm.

English (USA), <https://partnerhelp.netflixstudios.com/hc/en-us/articles/217350977-English-USA-Timed-Text-Style-Guide>
- "42 characters per line".
- Reading speed: adult "Up to 20 characters per second"; children "Up to 17 characters per second".
- Two lines max; keep to one line unless it exceeds the limit. "Prefer a bottom-heavy pyramid shape", but avoid only one or two words on the top line.
- Break after punctuation, before conjunctions, before prepositions. Do not separate: article and noun, adjective and noun, first and last name, subject pronoun and verb, preposition and prepositional verb, auxiliary verb / reflexive pronoun / negation and main verb.
- Ellipses: use the single character U+2026. A sentence continuing into the next subtitle with less than 2 seconds between them gets no ellipsis; use one only for a pause of 2 s or more or trailing off.
- Two speakers in one subtitle: a hyphen without space, one speaker per line.

Japanese, <https://partnerhelp.netflixstudios.com/hc/en-us/articles/215767517-Japanese-Timed-Text-Style-Guide>
- Horizontal "Maximum 13 full-width characters per line" (SDH: 16); vertical 11.
- "Maximum two lines".
- Reading speed: standard "Up to 4 characters per second"; SDH "Up to 7 characters per second"; children the same.
- Counting: full-width character, space and punctuation = 1; half-width = 0.5.
- No 。 or 、: a half-width space replaces 、, a full-width space replaces 。.

Simplified Chinese, <https://partnerhelp.netflixstudios.com/hc/en-us/articles/215986007-Simplified-Chinese-Timed-Text-Style-Guide>
- "16 characters per line", two lines max.
- Adult "Up to 9 characters per second", children 7 (SDH 11 and 9).
- No commas or periods: "Use one single space instead." Same bottom-heavy pyramid preference as English.

### 1.2 Prime Video Subtitling Guidelines

<https://videocentral.amazon.com/support/delivery-specifications/prime-video-subtitling-guidelines>
- "no more than 42 characters per line"; Japanese 13 (horizontal) / 11 (vertical); Thai 37.
- Max 2 lines per event.
- Adults "maximum of 17 characters per second", children 13; Japanese 4 cps; Indian languages 22 / 18; "up to 22 characters per second" as a last resort.
- Min duration about five-sixths of a second (20 frames at 24 fps, 21 at 25, 25 at 30); max 7 s. Japanese fast dialogue never under 10 frames.
- "2 frames should be maintained" between continuous events.
- "Subtitles should be timed to the audio within 3 frames."
- Shot changes: an in-time within 3 frames of a cut moves to the cut; an out-time within 3 frames is pulled back to 2 frames before the cut.
- Bottom centre; move to top if on-screen text occupies the lower third. Do not split article/noun, adjective/noun, subject/verb.

### 1.3 BBC Subtitle Guidelines

Canonical URL <https://www.bbc.co.uk/accessibility/forproducts/guides/subtitles/> refused automated fetches; read through the mirror <https://bbcbreakingnews.pages.dev/accessibility/forproducts/guides/subtitles>, which identifies itself as version 1.2.5 (March 2026). The BBC document folds in the Ofcom guidance.
- 3.1 Line length: broadcast "37 fixed-width (monospaced) characters" (Teletext, positions 3-39). Online: "68% of the width of a landscape 16:9 video; 90% of the width of a 4:3 video; 90% of the width of a square 1:1 video; 90% of the width of a vertical 9:16 video".
- 3.2 "Each subtitle should comprise a single complete sentence", with exceptions for fast speech.
- 3.3 Max two lines for 16:9, 4:3, 1:1; three for 9:16.
- 3.4 Break at natural points: the ideal break is at punctuation (full stop, comma, dash). Otherwise do not split article and noun, preposition and following phrase, conjunction and following phrase or clause, pronoun and verb, parts of a complex verb. Line endings that break up "a closely integrated phrase should be avoided where possible."
- 3.8 Short sentences may be combined into one subtitle if reading time is limited.
- 3.9 Long sentences: prefer verbatim; "allow a single long sentence to extend over more than one subtitle", segmented "at natural linguistic breaks such that each subtitle forms an integrated linguistic unit". Continuation may be marked with dots: "three at the end of a to-be-continued subtitle, and two at the beginning of a continuation" (described as acceptable, not required).
- 3.10 Editing and timing take priority over line breaks when all three cannot be satisfied.
- 4.1 Target minimum timing: "around 0.3 seconds per word". Speed: "160-180 words-per-minute (WPM) or 0.33 to 0.375 second per word". 4.3 lists when to give extra time (unfamiliar words, several speakers, graphics, long numbers, shot changes, slow delivery).
- 4.5 Gaps: "If there is a pause between two pieces of speech, you may leave a gap between the subtitles - but this must be a minimum of one second, preferably a second and a half. Anything shorter than this produces a very jerky effect."
- 5 Synchronisation: "Subtitle appearance should coincide with speech onset. Subtitle disappearance should coincide roughly with the end of the corresponding speech segment." Do not "anticipate speech by more than 1.5 seconds or hang up on screen for more than 1.5 seconds after speech has stopped." "Subtitles should never appear more than 2 seconds after the words were spoken." A subtitle should be on screen whenever lips move.
- 6 Shot changes: avoid straddling a cut; if a subtitle must hang over one, do not remove it too soon after; avoid extending into a reaction shot after speech ends. No frame counts are given.
- Children: subtitles "should follow the speed of speech", slowed when that is not appropriate for the age group; no wpm figure.
- Live news/factual: verbatim "up to a subtitling speed of around 160-180wpm. Above that speed, some editing would be expected."
- Online safe area: text "not be placed outside the central 90% vertically and the central 75% horizontally" (16:9); 9:16 central 75% vertically and 90% horizontally; 4:3 and 1:1 central 90% both ways.
- Font size: recommended about 1/16 (6.25%) of the root container height; line height between 7% and 8% (authoring section; the presentation section says 7% to 9%) of the active video height for 16:9, 4:3, 1:1.

### 1.4 Ofcom

Ofcom's guideline PDFs (for example <https://www.ofcom.org.uk/__data/assets/pdf_file/0026/282806/Ofcoms-Guidelines-on-Providing-TV-and-On-Demand-Access-Services.pdf>) returned HTTP 403 to every fetch, so Ofcom is cited second-hand through BBC R&D (below) and through the BBC Guidelines, which incorporate it. BBC R&D quotes: "Ofcom say that subtitles should not exceed 160 to 180WPM (words per minute) and advise that subtitles over 200WPM would be difficult for many viewers to follow."

### 1.5 EBU and ESIST

The EBU publishes subtitle file formats (EBU STL Tech 3264, EBU-TT-D Tech 3380) rather than a style guide; Tech 3264 (<https://tech.ebu.ch/docs/tech/tech3264.pdf>) was fetched but its text could not be extracted, so no EBU character limit is quoted here. Two EBU-side documents were read:

EBU R 95, Safe areas for 16:9 television production, version 1.1, June 2017, <https://tech.ebu.ch/docs/r/r095.pdf>
- "The action safe area is 3.5% and the graphics safe area is 5%, at the top, bottom and lateral parts of the image." So graphics (subtitles included) stay inside the central 90% x 90%.
- The figures also mark a "4:3 caption safe area" inset 16.25% from each side of the 16:9 picture: 1296 of 1920 pixels at 1080p, which is 67.5% of the width. This is very likely where the BBC's online "68% of the width" comes from (inference, the BBC text does not say so).

ESIST Code of Good Subtitling Practice (Carroll and Ivarsson, endorsed 17 October 1998), <https://esist.org/wp-content/uploads/2016/06/Code-of-Good-Subtitling-Practice.PDF.pdf>
- "No subtitle should appear for less than one second or, with the exception of songs, stay on the screen for longer than seven seconds."
- "A minimum of four frames should be left between subtitles to allow the viewer's eye to register the appearance of a new subtitle."
- "The number of lines in any subtitle must be limited to two."
- "Wherever two lines of unequal length are used, the upper line should preferably be shorter" (pyramid).
- Text distributed "in sense blocks and/or grammatical units"; "Ideally, each subtitle should be syntactically self-contained."
- In and out times "must follow the speech rhythm of the dialogue, taking cuts and sound bridges into consideration."

### 1.6 DCMP Captioning Key (US)

<https://dcmp.org/learn/captioningkey>
- Captioning Text, <https://dcmp.org/learn/captioningkey/597>: "Captions should have a minimum duration of 40 frames (1 second and 10 frames)" and "a maximum duration of 6 seconds" (background music excepted); "no more than two lines per caption", three or four only to avoid graphics; break "at a logical point where speech normally pauses", never splitting a modifier from its word, a prepositional phrase, a name from its title, after a conjunction, or an auxiliary from its verb. Multi-line captions left aligned when possible.
- Presentation Rate, <https://dcmp.org/learn/captioningkey/601>: educational media lower level "not to exceed 130 words per minute (wpm)", middle 140, upper 160. Verbatim exceptions (quotes, poetry, lyrics).
- The current pages state no characters-per-line figure (the 32 characters often attributed to DCMP is the CEA-608 caption grid, not found on these pages). The research appendix (<https://dcmp.org/learn/captioningkey/605>) is a PDF that was not read.

### 1.7 Reading-speed and line-break research

- Szarkowska and Gerber-Moron (2018), "Viewers can keep up with fast subtitles: Evidence from eye movements", PLOS ONE 13(6): e0199331, <https://journals.plos.org/plosone/article?id=10.1371/journal.pone.0199331>. 74 viewers (English, Spanish, Polish) at 12, 16 and 20 cps. No significant comprehension difference across speeds; proportional reading time rose from about 50% (12 cps) to about 60% (20 cps) with an unknown soundtrack; slow subtitles caused more re-reading (about 2 in 3 subtitles at 12 cps vs 1 in 5 at 20 cps) and less enjoyment with an English soundtrack. The paper cites the traditional "six-seconds rule" (a full two-line subtitle for six seconds, about 12 cps or 140-150 wpm) and calls slow display times "unnecessarily long for modern viewers".
- Gerber-Moron and Szarkowska (2018), "Line breaks in subtitling: An eye tracking study on viewer preferences", Journal of Eye Movement Research 11(3), <https://bop.unibe.ch/JEMR/article/view/4214>. 30 pairs of syntactically vs non-syntactically segmented subtitles shown to 21 English, 26 Spanish, 21 Polish hearing viewers and 19 deaf or hard-of-hearing UK viewers: viewers prefer syntactically segmented line breaks.
- BBC R&D, "How fast should subtitles be?" (James Sandford, 2015), mirror <https://bbcbreakingnews.pages.dev/rd/blog/2015-09-how-fast-should-subtitles-be>. 24 videos at 20 wpm steps from 90 to 230 wpm: about 175 wpm rated "about right", 115 wpm "too slow", around 230 wpm "too fast". Cites an earlier study: preferred rate 145 wpm, 9% found 170 wpm too fast, 28% at 200 wpm; and earlier findings that rate "had little effect on comprehension".

Conversion used below: Subtitle Edit's Netflix profiles pair 20 cps with 240 wpm and 17 cps with 204 wpm (12 wpm per cps), and the PLOS paper equates 12 cps with 140-150 wpm. So BBC/Ofcom 160-180 wpm is roughly 13-15 cps, and Netflix's 20 cps is roughly 240 wpm.

### 1.8 Tools and automatic captions

Subtitle Edit (source at commit 62ce118b, `src/ui/Logic/Config/SeGeneral.cs` and `src/libse/Settings/GeneralSettings.cs`, <https://github.com/SubtitleEdit/subtitleedit>)
- Default profile: `SubtitleLineMaximumLength = 43`, `MaxNumberOfLines = 2`, `SubtitleMinimumDisplayMilliseconds = 1000`, `SubtitleMaximumDisplayMilliseconds = 8000`, `SubtitleOptimalCharactersPerSeconds = 15`, `SubtitleMaximumCharactersPerSeconds = 25`, `SubtitleMaximumWordsPerMinute = 400`, minimum gap 24 ms (or 2 frames), `UnbreakLinesShorterThan = 33`, `SubtitleLineMaximumPixelWidth = 576`, CPS counted over all characters (`CalcAll`).
- Built-in "Netflix (English)": 42 chars, 2 lines, 15 optimal / 20 max cps, 833-7007 ms, 83 ms gap ("2 frames for 23.976 fps videos"). "Netflix (Other languages)" and "Amazon Prime (English/Spanish/French)": 17 max / 12 optimal cps. "Netflix (Simplified Chinese)": 16 chars, 9 cps.
- Splitting a long cue (`src/libse/Forms/SplitLongLinesHelper.cs`) divides its time in proportion to characters ("calculate milliseconds per char"), with half the minimum gap taken from each side.
- Its speech-to-text post-processor (`src/ui/Features/Video/SpeechToText/SpeechToTextPostProcessor.cs`) runs, in order: add periods where the gap to the next cue exceeds 600 ms, fix casing, split long lines (skipped for Japanese and Chinese), merge short lines separated by under 100 ms and rebalance, and last fix short durations and overlaps.

OpenAI Whisper (commit 86098128, `whisper/transcribe.py`, `whisper/utils.py`, <https://github.com/openai/whisper>)
- `--max_line_width`, `--max_line_count`, `--max_words_per_line` all default to off and all require `--word_timestamps True` (described as experimental). Without them each decoder segment is one cue.
- With them, the writer fills lines greedily word by word up to the width, starts a new cue when the line count is reached or on a pause over 3.0 s. No linguistic break rules.

WhisperX (commit 8d8e43bf, <https://github.com/m-bain/whisperX>)
- States Whisper's timestamps "are at the utterance-level, not per word, and can be inaccurate by several seconds", and gets "accurate word-level timestamps using wav2vec2 alignment" (forced phoneme alignment, language-specific alignment models).

Qwen3-ForcedAligner-0.6B (<https://huggingface.co/Qwen/Qwen3-ForcedAligner-0.6B-hf>; Qwen3-ASR Technical Report <https://arxiv.org/html/2601.21337>)
- Word-level (also sentence and paragraph level) timestamps for 11 languages (Chinese, English, Cantonese, French, German, Italian, Japanese, Korean, Portuguese, Russian, Spanish), up to 5 minutes of speech per call, Apache 2.0.
- Accumulated average shift (mean absolute timestamp error): 42.9 ms on an MFA-labelled test set vs 109.8-161.1 ms for baselines (WhisperX 133.2, NeMo Forced Aligner 129.8); 52.9 ms on 300 s long-form audio; 32.4 ms on a human-labelled set.

YouTube
- Help pages (<https://support.google.com/youtube/answer/6373554>, <https://support.google.com/youtube/answer/2734796>) say automatic captions come from speech recognition, that an uploaded transcript is "automatically synchronized to your video" (auto-sync, a forced alignment), and that timings can be edited. They document no segmentation, line-length or timing rules.

mpv (renderer used by the shell; commit afd38648, `DOCS/man/options.rst`, `options/options.c`, <https://github.com/mpv-player/mpv>)
- `--sub-font-size` is in "scaled pixels at a window height of 720", default 38.
- `--sub-margin-x`: "the distance of the sub to the left, as well as at which distance from the right border long sub text will be broken", default 19, range 0 to INT_MAX. `--sub-margin-y` default 34.

## 2. Where sources disagree

- **Characters per line (Latin):** 42 (Netflix, Prime), 43 (Subtitle Edit default), 37 (BBC broadcast Teletext). BBC online drops the character count and uses a width fraction (68% of 16:9). ESIST and current DCMP pages give no number.
- **Reading speed (adult):** 20 cps (Netflix English), 17 cps (Prime; Netflix other languages via Subtitle Edit), 160-180 wpm, about 13-15 cps (BBC, Ofcom), 160 wpm upper educational (DCMP), 15 optimal / 25 max (Subtitle Edit). Research: 20 cps causes no comprehension loss (Szarkowska), about 175 wpm rated right (BBC R&D).
- **Reading speed (children):** 17 cps (Netflix), 13 cps (Prime), 130-140 wpm by level (DCMP), "follow the speed of speech" (BBC).
- **Minimum duration:** 833 ms (Netflix, Prime), 1 s (ESIST, Subtitle Edit), 1.33 s (DCMP), about 0.3 s per word (BBC, scales with text).
- **Maximum duration:** 6 s (DCMP), 7 s (Netflix, Prime, ESIST), 8 s (Subtitle Edit).
- **Minimum gap:** 2 frames (Netflix, Prime), 4 frames (ESIST), 24 ms (Subtitle Edit). On intentional gaps: Netflix allows 2 frames or >= 0.5 s; BBC says any real gap must be >= 1 s, preferably 1.5 s.
- **In-time:** within 1-2 frames of audio (Netflix), within 3 frames (Prime), coincide with onset but tolerated up to 1.5 s early (BBC).
- **Out-time:** at least 0.5 s after audio (Netflix); roughly with end of speech, at most 1.5 s hang (BBC).
- **Two-line shape:** bottom-heavy pyramid, but not 1-2 words on top (Netflix); upper line shorter (ESIST); linguistic break points over shape (BBC 3.5, 3.10).
- **Continuation marks:** none when the gap is under 2 s (Netflix); three dots out, two dots in, optional (BBC).

## 3. What this means for ASR output

Two facts about Rillio's input change how the standards apply:
1. **Text is verbatim and cannot be condensed.** Professional reading-speed limits are met by editing text; an ASR pipeline can only meet them by timing (stretching a cue into the silence after it, "borrowing time" from a neighbour, merging). When speech itself is faster than the limit, the honest result is a cue above the limit, not cut words. BBC accepts verbatim live subtitles up to 160-180 wpm and expects editing above that, which we cannot do.
2. **"As spoken" subtitles are intralingual**, closer to SDH/captions than to translated subtitles. Netflix's higher SDH reading speeds (Japanese 7 cps vs 4; Chinese 11 vs 9) and Japanese SDH line length (16 vs 13) fit that mode better; the translation mode should use the standard (non-SDH) figures for the target language.

## 4. Rillio today (for comparison)

From `apps/desktop/src-tauri/src/transcribe.rs` and `vad.rs`: speech regions merge across pauses under 300 ms (`REGION_GAP_MS`), drop bursts under 250 ms, and keep 200 ms of padding each side (`PAD_MS`). A region's text is cut into lines at sentence ends (`SENTENCE_ENDS`, plus ". "), each line timed by its share of the region's characters, then held for at least 1200 ms or 55 ms per character (about 18 cps), with 80 ms between cues. There is no character limit per line, no line breaking within a cue, no maximum duration, no chaining rule, and (if the cue start is the padded region start) every cue appears about 200 ms before the voice.

## 5. Recommendation for Rillio

### 5.1 Default values

| Parameter | Default | Source and reasoning |
|---|---|---|
| Max chars per line, Latin, Cyrillic, Greek | 42 | Netflix English, Prime Video. Subtitle Edit's Netflix profile uses the same. |
| Max chars per line, Chinese | 16 | Netflix Simplified Chinese. |
| Max chars per line, Japanese | 16 ("as spoken"), 13 (translated into Japanese) | Netflix Japanese SDH 16, standard 13. |
| Max chars per line, Korean | 16, provisional | Netflix Korean page not read; mirrors Chinese. Verify before shipping. |
| CJK counting | full-width 1, half-width 0.5 | Netflix Japanese. |
| Max lines per cue | 2 | All sources. |
| Reading speed, target | 15 cps Latin | Subtitle Edit optimal; inside BBC/Ofcom 160-180 wpm. |
| Reading speed, max | 20 cps Latin; 11 cps Chinese and 7 cps Japanese "as spoken"; 9 and 4 when translated | Netflix English, Netflix SDH vs standard pages. Research: 20 cps without comprehension loss. |
| How cps is counted | all characters incl. spaces and punctuation, excluding the line break | Subtitle Edit `CalcAll` default. Netflix's own counting rule was not read. |
| Min duration | 1000 ms; never below 833 ms even when the next cue forces it | ESIST 1 s; Netflix / Prime 5/6 s floor. |
| Max duration | 7000 ms | Netflix, Prime, ESIST. |
| Min gap | 2 frames at the video's real frame rate (83 ms at 23.976/24, 80 ms at 25) | Netflix, Prime. mpv knows the fps. |
| Chaining | a gap under 500 ms between cues is closed to the min gap (previous cue extended) | Netflix 3-11 frame rule. BBC's 1 s preference would chain more; Netflix's figure keeps short real pauses visible. |
| Lead-in | in-time = detected speech onset, at most 2 frames earlier; never more than 1.5 s early | Netflix, Prime, BBC. Use the unpadded onset (the 200 ms VAD pad is for the recognizer, not for display). |
| Lead-out | out-time = speech end + 500 ms; may extend up to speech end + 1500 ms to reach min duration or target cps; always clipped to (next in-time minus min gap) | Netflix >= 0.5 s; BBC <= 1.5 s hang. |
| Continuation marks | none | Netflix: no ellipsis when the next part follows within 2 s, which is the normal ASR case. Keep the recognizer's own "..." only if it emits one. |
| Shot changes | not handled in v1 | We do not detect cuts. Later: mpv/ffmpeg scene detection, then Netflix's 0.5 s snap rules. |

### 5.2 Segmentation and line-breaking algorithm

Input per speech region: text, region start and end (unpadded onset and offset), optionally word times.

**Step 1. Tokens with times.**
- With word timing (recommended, see below): each word has start and end.
- Without it: estimate each word's time by distributing the region duration in proportion to characters. This is the same rule Subtitle Edit uses when it splits a cue (`SplitLongLinesHelper`: milliseconds per character), so it is accepted tool practice, but it is an estimate: speech rate varies inside a region and short pauses (under the 300 ms region gap) are invisible. It is not what professional timing does; professionals time to the audio.

**Step 2. Cue segmentation (which words go in which cue).** Choose cue boundaries over the word sequence by dynamic programming, minimising a cost summed over cues. A cue is valid only if it fits in 2 lines of the max length and lasts at most 7 s. Cost terms:
- Boundary quality (lower is better): sentence end (. ? ! and CJK 。？！) best; then a pause between words over about 300 ms; then a clause boundary (comma, semicolon, colon, dash); then before a conjunction or preposition; worst inside a protected pair (see Step 3 list). A pause over 3 s always ends a cue (Whisper's rule).
- Reading speed: penalty that grows when cue cps (characters over the time from in-time to the latest allowed out-time) exceeds the target, steeply above the max.
- Duration: penalty under 1 s; forbidden above 7 s.
- Shape of the sequence: prefer one sentence per cue (BBC 3.2); allow two short sentences in one cue when each alone would be too short to read (BBC 3.8); a long sentence runs across several cues split at the best linguistic point (BBC 3.9, ESIST "sense blocks").
- Prefer fewer cues when cost is otherwise equal (avoids flashing fragments).

**Step 3. Line breaking inside a cue.** If the cue text fits on one line, keep one line (Netflix: keep to one line unless over the limit). Otherwise pick the single break that minimises:
- Linguistic cost: best after punctuation; good before a conjunction or a preposition; forbidden or heavily penalised between: article and noun, adjective and noun, first and last name, subject pronoun and verb, auxiliary / negation / reflexive pronoun and main verb, preposition and its object, preposition and the verb it belongs to (Netflix English, BBC 3.4, DCMP). Implement with small per-language closed-class word lists (articles, prepositions, conjunctions, auxiliaries, pronouns); these are short and finite for each language we support.
- Shape cost: prefer a bottom-heavy pyramid (top line shorter, Netflix and ESIST), but penalise a top line of only one or two words (Netflix). Weight linguistic cost above shape (BBC 3.10, and the eye-tracking preference for syntactic breaks).
- CJK: no spaces between words, so candidate breaks are at punctuation or at the space that replaces it (Netflix Japanese and Chinese use spaces instead of 、。，), else between characters. Line-start and line-end prohibited characters (kinsoku) apply; the rule set was not read for this document (W3C JLREQ is the usual reference), so verify before implementing.
- **Known limit in Rillio: a run of hiragana can break inside a word.** Rillio has no Japanese or Chinese word segmenter (no dictionary, no tokenizer such as MeCab); it guesses word edges from short tables (after a particle, before a function word, at a change of script, `subtitleLayoutRules.js`). Inside a long all-hiragana stretch there is no change of script to go by, and a hiragana word that happens to contain a particle character (こと ends in と) reads as a word edge, so a line can still break mid-word there. A line never starts with a particle (it belongs to the word before). Fixing the rest needs a real segmenter, not more table entries.

**Step 4. Timing.**
1. In-time = first word start (or region onset), minus 0-2 frames.
2. Out-time = last word end + 500 ms.
3. Extend the out-time (up to last word end + 1500 ms) until the cue reaches min duration and target cps, if the next cue allows.
4. Clip to next in-time minus min gap; if the result leaves a gap under 500 ms, close it to the min gap (chain).
5. If a cue is still above max cps or under 833 ms, try merging it with a neighbour (if the merged cue still fits 2 lines and 7 s); otherwise accept it (verbatim text, no editing) and count it in a diagnostics counter so we can see how often it happens.

**What word-level timing adds.** Exact in-times for the second and later cues of a long region (proportional splitting can be off by hundreds of ms when the speaker pauses or speeds up), pause-aware cue boundaries inside a region, accurate lead-out, and the option of per-word highlight. Forced alignment of the recognised text against the audio is the standard way to get it (WhisperX uses wav2vec2 alignment because Whisper's own timestamps "can be inaccurate by several seconds"; YouTube's auto-sync aligns uploaded transcripts). For Rillio the natural fit is Qwen3-ForcedAligner-0.6B, from the same family as our recognizer: 11 languages, word granularity, about 33-53 ms mean error vs 110-160 ms (and up to seconds long-form) for WhisperX and NeMo baselines, Apache 2.0. Whether it runs on our `llama-server` sidecar was not checked (a GGUF conversion exists on Hugging Face, made for another runtime); if it does not, the proportional split stays as the fallback. Note it is a second GPU model in the pipeline, so it falls under the machine's GPU rules when tested.

### 5.3 What viewers should be able to change

| Setting | Range | Default | Why configurable |
|---|---|---|---|
| Reading speed | presets Slow 13 cps (Prime children), Standard 17 cps (Prime / Netflix non-English), Fast 20 cps (Netflix English); optionally a slider 12-25 cps | Fast (20) | The guides span 13-20 cps for adults and children; research shows fast readers lose nothing at 20 cps while slow readers and children need less. For verbatim ASR this mainly changes how long cues linger and how eagerly short ones merge. CJK limits scale by the same ratio. |
| Max line length | 32-50 chars Latin (CJK 10-20) | 42 (16 CJK) | Small windows and large fonts need shorter lines; some viewers prefer wider. Better expressed as "subtitle width" (see 5.4) with chars derived from it. |
| Max lines | 1 or 2 | 2 | One-line mode is a common viewer preference for less image cover; more than 2 is not supported by any source for 16:9. |
| Font size and vertical position | existing `sub-scale`, `sub-pos` | as today | Already exposed. |

**Rillio ships Standard (17 cps) as the default reading speed, not the Fast (20) recommended above.** Netflix's 20 is its English figure; its other languages and Prime Video use 17, and the AI track is in whatever language the film speaks. Timing inside a sentence is an estimate until word-level timing exists (5.2), so a cue that starts later than its words needs the extra reading time most. Fast stays one choice away in Settings for viewers who read quickly.

Fixed (not in settings): min and max duration, min gap and chaining, lead-in and lead-out offsets, line-break rules and shape preference, CPS counting method. These are consistent across sources (or are internal quality rules), and exposing them would only let viewers make timing worse.

### 5.4 Rendering rule

- **Subtitle box max width: 68% of the displayed video width for 16:9 and wider, 90% for 4:3, 1:1 and 9:16, centred horizontally.** Source: BBC online line length (3.1); 68% also matches the EBU R 95 4:3 caption-safe area (1296 of 1920 px). Keep the box inside the BBC online safe area (central 75% horizontally, 90% vertically for 16:9) and the EBU R 95 graphics-safe 90%.
- Measure the video rectangle, not the window: with letterboxing or a non-16:9 window the 68% is of the picture.
- In mpv this is `sub-margin-x`, in scaled pixels of a 720-high window, applying to both sides and also setting where long text wraps: `sub-margin-x = (window_width_scaled - 0.68 * video_width_scaled) / 2`, where `window_width_scaled = window_width_px * 720 / window_height_px` and `video_width_scaled` is the displayed picture width in the same units. Recompute on resize and on video aspect change. The range is 0 to INT_MAX, so no clamp is needed.
- The renderer's wrap is only a safety net: our lines are pre-broken at 42 characters. If the renderer wraps a pre-broken line, a cue becomes 3 lines; to avoid that, either check the line width in pixels against the box before emitting (Subtitle Edit keeps a pixel-width limit for this, default 576) or derive the character limit from the box width and the current font size. As a sanity check, at mpv's default size (38 of 720) a 42-character proportional-font line is roughly 800 scaled px against a 68% box of 870 scaled px on a 16:9 window (estimate, not measured).
- **Rillio fits the AI track's lines to the box in pixels (AI track only).** The HTML renderer reports the box's text room (the box less the cue's padding and a pixel for rounding) and the cue's CSS font (`extraSubtitlesFit`, `textRoom` in `packages/video/src/withHTMLSubtitles/subtitleBox.js`); the layout measures each word in that font with the canvas and never puts two or more words on a line wider than the room, on top of the viewer's line length in characters. A resize, a new picture size, a new font size or a font that finished loading lays the track out again. A first version counted characters against an average character width over a representative text, the second way the bullet above suggests; with Nunito Sans' advance widths over sizes 75 to 250 and six window and picture shapes it let 2% of Sintel's laid-out lines wrap with a median sample, and even with a sample wider than 95% of real lines it let short lines wrap at large sizes (Michael's "Captain Waygoleon", 17 characters, in a 17-character box), because a short line's width varies too much around any average. A hyphenated word or a path is broken by the layout after a hyphen or a slash (where the browser would break it), so the browser never breaks a line itself; a single word with neither, wider than the box, is still let through (a word is never cut). The page checks itself: the canvas refuses a font it did not take, and the renderer reports (console.error) any AI cue it draws on more or fewer lines than it was laid out on. A first change of the box is laid out at once, a drag again when it stops. Addon and embedded tracks keep the full width they had.
- Font size: BBC recommends a line height of 7-8% of the video height; mpv's default 38/720 is a 5.3% font size. Not part of this redesign, but worth a look when measuring the box.

## 6. What could not be verified

- **Ofcom** guideline PDFs: HTTP 403 on every URL tried; Ofcom figures are quoted through BBC R&D and the BBC Guidelines.
- **BBC** canonical site refused automated fetches; read via a mirror that reports version 1.2.5 (March 2026).
- **EBU Tech 3264** text could not be extracted; no EBU STL character limit is quoted.
- **DCMP** research appendix PDF and any characters-per-line rule (none on the current pages).
- **Netflix Korean** page not read (Korean line length above is provisional); Netflix's exact CPS counting rule not read.
- **YouTube** documents no segmentation rules for automatic captions.
- **CJK line-start and line-end rules (kinsoku)** not read; check W3C JLREQ (and equivalents for Chinese) before implementing.
- **Qwen3-ForcedAligner on llama.cpp** not checked.

## Sources

- Netflix, Timed Text Style Guide: General Requirements. <https://partnerhelp.netflixstudios.com/hc/en-us/articles/215758617-Timed-Text-Style-Guide-General-Requirements>
- Netflix, Subtitle Timing Guidelines. <https://partnerhelp.netflixstudios.com/hc/en-us/articles/360051554394-Timed-Text-Style-Guide-Subtitle-Timing-Guidelines>
- Netflix, English (USA) Timed Text Style Guide. <https://partnerhelp.netflixstudios.com/hc/en-us/articles/217350977-English-USA-Timed-Text-Style-Guide>
- Netflix, Japanese Timed Text Style Guide. <https://partnerhelp.netflixstudios.com/hc/en-us/articles/215767517-Japanese-Timed-Text-Style-Guide>
- Netflix, Simplified Chinese Timed Text Style Guide. <https://partnerhelp.netflixstudios.com/hc/en-us/articles/215986007-Simplified-Chinese-Timed-Text-Style-Guide>
- Prime Video Subtitling Guidelines. <https://videocentral.amazon.com/support/delivery-specifications/prime-video-subtitling-guidelines>
- BBC Subtitle Guidelines (canonical <https://www.bbc.co.uk/accessibility/forproducts/guides/subtitles/>, read via <https://bbcbreakingnews.pages.dev/accessibility/forproducts/guides/subtitles>)
- BBC R&D, How fast should subtitles be? (2015), via <https://bbcbreakingnews.pages.dev/rd/blog/2015-09-how-fast-should-subtitles-be>
- Ofcom, Guidelines on Providing TV and On Demand Access Services (not readable, 403). <https://www.ofcom.org.uk/__data/assets/pdf_file/0026/282806/Ofcoms-Guidelines-on-Providing-TV-and-On-Demand-Access-Services.pdf>
- EBU R 95, Safe areas for 16:9 television production, v1.1 (2017). <https://tech.ebu.ch/docs/r/r095.pdf>
- ESIST, Code of Good Subtitling Practice (1998). <https://esist.org/wp-content/uploads/2016/06/Code-of-Good-Subtitling-Practice.PDF.pdf>
- DCMP Captioning Key. <https://dcmp.org/learn/captioningkey>, <https://dcmp.org/learn/captioningkey/597>, <https://dcmp.org/learn/captioningkey/601>
- Szarkowska and Gerber-Moron (2018), PLOS ONE 13(6): e0199331. <https://journals.plos.org/plosone/article?id=10.1371/journal.pone.0199331>
- Gerber-Moron and Szarkowska (2018), Journal of Eye Movement Research 11(3). <https://bop.unibe.ch/JEMR/article/view/4214>
- Subtitle Edit source, commit 62ce118b. <https://github.com/SubtitleEdit/subtitleedit>
- OpenAI Whisper source, commit 86098128. <https://github.com/openai/whisper>
- WhisperX README, commit 8d8e43bf. <https://github.com/m-bain/whisperX>
- Qwen3-ForcedAligner-0.6B model card. <https://huggingface.co/Qwen/Qwen3-ForcedAligner-0.6B-hf>; Qwen3-ASR Technical Report. <https://arxiv.org/html/2601.21337>
- YouTube Help, automatic captions <https://support.google.com/youtube/answer/6373554> and adding captions / auto-sync <https://support.google.com/youtube/answer/2734796>
- mpv manual and options source, commit afd38648. <https://github.com/mpv-player/mpv>
