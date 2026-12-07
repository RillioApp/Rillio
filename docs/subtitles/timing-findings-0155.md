---
id: subtitles-timing-findings-0155
tags: [subtitles, ai, timing, measurement]
related_files: [apps/desktop/src-tauri/src/transcribe.rs, apps/web/src/routes/Player/generatedVtt.js, packages/video/src/withHTMLSubtitles/withHTMLSubtitles.js]
status: complete
last_sync: 2026-12-07
---

# AI subtitle timing on real films (v0.1.55, measured 2026-12-07)

Michael on 0.1.55 with an English-dubbed anime: cues stay too long, still
appear before speech, and some are far too long (a 95-character single line,
a 190-character single sentence). Measured by an Opus agent running the
worker's own pipeline (chunk edges, VAD, regions, recognition with the track
tag, line splitting, `readable`, `to_vtt`) on two films with professional
subtitles. Scripts and raw outputs: `E:\ml-tools\rillio-timing` (`raw\`,
`measure.patch`). Standards used as targets: [standards-research.md](standards-research.md).

## Setup

- Sintel (English speech): `E:\datasets\sintel\Sintel.2010.1080p.mkv`, truth
  `E:\datasets\g2\sintel\sintel.eng.srt` (identical to the mkv's track, 26
  cues, runs about 220 ms late by eye on 3 cues). Speech reference: 5.1 centre
  channel at least 8 dB above the others.
- Tomb Raider King s01e09 (Japanese): `E:\datasets\g0`, truth `en.ass`
  dialogue styles (282 cues). Speech reference: the separated vocals stem.
  Official cues lead the voice by a median 220 ms (p90 350) and trail it by 200 ms.
- The shell's own decode matches ffmpeg to 0.31 ms (6 windows): decode is not a cause.
- The web side adds no shift: `generatedVtt.js` on the shell's segments gives
  the shell's `to_vtt` byte for byte (0 of 184 and 0 of 1069 lines differ). No
  default delay; a delay saved earlier for the same stream is re-applied
  (`useSubtitles.ts` 840-843) and would shift the AI track too.

## Start error

| Film | Ours minus official | Ours minus voice | Early by 300 ms+ |
|---|---|---|---|
| Sintel | median -315 ms (p10 -1333, p90 +978) | median 0 | 6 of 61 |
| Tomb Raider | median +200 ms (p10 -1182, p90 +1372) | median 0, p90 +459 | 56 of 352 (31 by 500 ms+, 15 by 1 s+, 7 by 2 s+) |

Causes of early starts (Tomb Raider):

| Cause | Cues | Median lead | Max |
|---|---|---|---|
| Region began on music or effects | 31 | 710 ms | 2590 ms |
| Region began on near-silence or noise | 10 | 480 ms | 1180 ms |
| Later line snapped to the wrong onset | 7 | 460 ms | 1000 ms |
| Later line placed by character share | 7 | 350 ms | 2080 ms |
| Breath | 1 | 390 ms | 390 ms |

The VAD called 365 of 1107 s speech with no voice in the vocals stem (33%)
and missed only 13 s of voice. 55 of 255 regions start exactly at a chunk
edge (15 of them early cues).

## Duration and end

- Tomb Raider: end minus official end median -90 ms (p10 -2370, p90 +2554).
  Durations: ours median 2572 ms, p90 5300, max 12970; official median 2655,
  max 5970. Over 5 s: 44 vs 8; over 7 s: 13 vs 0; over 10 s: 7 vs 0.
- 20 cues stay 1 s+ after the voice stops; in all 20 the end is the region's own end.
- 138 cues are over 3 s and over twice the reading need; 74 of them are a
  whole region holding one line (e.g. a 5-character line up for 11.4 s).
- `readable`'s minimum hold lengthened 39 cues by a median 340 ms (max 820).
- Sintel: our cues end a median 1125 ms before official ends (that file holds
  long); the 7 cues over 5 s are all credits-song lines.

## Length

- `lines_by_share` (transcribe.rs 1409-1452) splits only after `。！？!?♪`
  (line 74) or at ". "; pieces under 4 characters merge into a neighbour. No
  split at commas, no length or duration limit, no line break ever inserted.
  A long single sentence is one cue on one line, bounded only by the region
  (at most about 15 s). This is what produced Michael's 95- and
  190-character cues; neither film's dialogue has a sentence that long.
- Renderer: cues are inline-block with no max width (withHTMLSubtitles.js
  207-211), wrapping only at the window edge (about 89 Latin characters per
  line at size 100 on 1080p).
- Sintel: median 16 characters, max 67; 7 over 42. Official breaks 4 cues into two lines; ours never.
- Tomb Raider: median 12 characters, max 38; 106 of 356 over 16 (one Japanese line), 8 over 32.

## Causes (code references, transcribe.rs on 3f3eb95)

1. Cue start = first voiced moment of the region; on film audio that is
   often music or effects. Regions join across pauses under 300 ms
   (`regions` 1319-1347, `region_lines` 1361-1364, `REGION_GAP_MS` 68). The
   200 ms padding affects what the model hears, not timing.
2. Chunk edges inside continuous sound fall on the quietest 10 ms
   (`quietest` 1250-1276, `edge_ms` 1283-1293); the next region starts at that edge (964-967).
3. Later lines are guessed: character share or a snap to the nearest pause
   onset within 2.5 s, which can be ambience (`lines_of` 1376-1399, `ONSET_SNAP_MS` 1314).
4. No maximum duration anywhere: a one-line region keeps the region's span
   (1439-1451), inner lines run to the next line's start (1395), `readable`
   (1459-1472) only lengthens, neither `to_vtt` nor `generatedVtt.js` caps.
5. Minimum hold: minor, at most 820 ms.
6. Splitting at sentence ends only, no length limit, no line break.
7. Hallucinated cues: fillers and other-language text where there is no
   dialogue; songs transcribed (28 cues in Sintel's opening and credits, 30
   in Tomb Raider's opening and ending; the official tracks have none).

## Not measured

No English-dubbed anime on this machine; renderer latency in a running shell
(a dev shell has no libmpv); Michael's stream's saved delay; a few text
disagreements needing listening (Sintel 3:29, 4:09); where music leaks into
the vocals stem, early starts are undercounted; Japanese accuracy not scored.
