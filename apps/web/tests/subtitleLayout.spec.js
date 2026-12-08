// Copyright (C) 2017-2026 Smart code 203358507

// The AI subtitle layout (routes/Player/subtitleLayout.js): recognized
// sentences in, cues out, laid out to the published standards
// (docs/subtitles/standards-research.md). Michael on 0.1.55: "the subtitles
// stay for too long and still appear before speech ... some subs are too
// long, i think we need a word limit", and on two screenshots, a 98-character
// cue on one line across the whole screen ("thats way too long for a row, it
// should be wrapped") and a 232-character single sentence ("Way too much
// text").

const {
    layoutTrack,
    widthOf,
    DEFAULT_LAYOUT,
    READING_SPEEDS,
    MAX_CUE_MS,
    MIN_CUE_MS,
    SHORTEST_PART_MS,
} = require('../src/routes/Player/subtitleLayout');
const { rulesFor } = require('../src/routes/Player/subtitleLayoutRules');

const GAP_MS = 83;

// `language`: the ISO code the shell heard it in (null: none named).
const sentence = (startMs, endMs, text, onsets = [], filler = false, language = null) => ({ startMs, endMs, text, onsets, filler, language });
// A sentence the shell marked fillers alone (transcribe.rs `Sentence::filler`).
const fillerSentence = (startMs, endMs, text) => sentence(startMs, endMs, text, [], true);
// A sentence heard in `language` (transcribe.rs `Sentence::language`).
const heardIn = (language, startMs, endMs, text) => sentence(startMs, endMs, text, [], false, language);
const lay = (sentences, settings = {}, options = {}) =>
    layoutTrack(sentences, { ...DEFAULT_LAYOUT, ...settings }, { language: 'en', ...options });
const linesOf = (cues) => cues.flatMap((cue) => cue.text.split('\n'));
const words = (text) => text.split(/\s+/).filter(Boolean);
const english = rulesFor('en');
const bare = (word) => word.toLowerCase().replace(/^[^\p{L}\p{N}']+|[^\p{L}\p{N}']+$/gu, '');

// Every cue within the limits: at most `lines` lines of at most `chars`
// characters, at most 7 s on screen, in order, never overlapping.
const expectWithinLimits = (cues, { chars = 42, lines = 2 } = {}) => {
    for (const cue of cues) {
        const rows = cue.text.split('\n');
        expect(rows.length).toBeLessThanOrEqual(lines);
        for (const row of rows) expect(row.length).toBeLessThanOrEqual(chars);
        expect(cue.endMs - cue.startMs).toBeLessThanOrEqual(MAX_CUE_MS);
        expect(cue.endMs).toBeGreaterThan(cue.startMs);
    }
    for (let i = 0; i + 1 < cues.length; i += 1) {
        expect(cues[i + 1].startMs).toBeGreaterThan(cues[i].startMs);
        expect(cues[i].endMs).toBeLessThanOrEqual(cues[i + 1].startMs - GAP_MS);
    }
};

// No line and no cue ends on a word that belongs to the next one (an
// article, a pronoun, an auxiliary, a common adjective, a title), unless the
// sentence ends there ("should have.").
const expectNoBrokenPairs = (cues) => {
    for (const row of linesOf(cues)) {
        const lastWord = words(row).pop();
        const last = bare(lastWord);
        const broken = !/[.?!]$/.test(lastWord) && (english.bindsNext.has(last) || english.titles.has(last));
        expect(broken ? `"${row}" ends on "${last}"` : 'ok').toBe('ok');
        expect(row.trim()).not.toMatch(/\.\.\.|…/);
    }
};

// The words come out as they went in: nothing dropped, nothing added (no
// ellipses), nothing reordered.
const expectSameWords = (cues, text) => {
    expect(words(cues.map((cue) => cue.text.replace(/\n/g, ' ')).join(' '))).toEqual(words(text));
};

const MICHAEL_ROW = 'Captain Waygoleon was a perfect example of the kind of person that every magic knight should have.';
const MICHAEL_LONG = 'I know I don\'t need to remind you, but once the magic knights decide to enter the fray, they will never stop fighting in order to protect the clover kingdom and its people, even if it means they must put their own lives on the line.';

describe('subtitle layout: Michael\'s two sentences', () => {
    it('the 98-character row becomes cues of at most two 42-character lines', () => {
        expect(MICHAEL_ROW.length).toBe(98);
        const cues = lay([sentence(1000, 7500, MICHAEL_ROW)]);
        expectWithinLimits(cues);
        expectNoBrokenPairs(cues);
        expectSameWords(cues, MICHAEL_ROW);
        expect(cues.length).toBe(2);
        // The name is never split.
        expect(linesOf(cues).some((row) => row.includes('Captain Waygoleon'))).toBe(true);
        // The first cue starts with the speech.
        expect(cues[0].startMs).toBe(1000);
    });

    it('the 232-character sentence is split at its clauses, every cue within the limits', () => {
        expect(MICHAEL_LONG.length).toBe(232);
        const cues = lay([sentence(20000, 35000, MICHAEL_LONG)]);
        expectWithinLimits(cues);
        expectNoBrokenPairs(cues);
        expectSameWords(cues, MICHAEL_LONG);
        expect(cues.length).toBeGreaterThanOrEqual(3);
        // Every cue ends where a reader would pause: on a comma, or before a
        // conjunction or a preposition (the standards' order of preference).
        for (const [index, cue] of cues.slice(0, -1).entries()) {
            const next = bare(words(cues[index + 1].text)[0]);
            const good = /[,.]$/.test(cue.text) || english.conjunctions.has(next) || english.prepositions.has(next);
            expect(good ? 'ok' : `"${cue.text}" | "${cues[index + 1].text}"`).toBe('ok');
        }
        // The cues cover the speech and the last leaves 0.5 to 1.5 s after it.
        expectCovers(cues, 35000);
    });
});

describe('subtitle layout: where lines and cues break', () => {
    it('one line when it fits', () => {
        const cues = lay([sentence(0, 2000, 'We should leave after lunch.')]);
        expect(cues.map((cue) => cue.text)).toEqual(['We should leave after lunch.']);
    });

    it('never splits an article or an adjective from its noun', () => {
        const text = 'We walked all the way down to the old harbour in the pouring rain that night.';
        for (const lineLength of [32, 36, 42]) {
            const cues = lay([sentence(0, 5000, text)], { lineLength });
            expectWithinLimits(cues, { chars: lineLength });
            expectNoBrokenPairs(cues);
            expectSameWords(cues, text);
        }
    });

    it('never splits a first and last name, nor a title from the name', () => {
        const text = 'Yesterday afternoon I finally met Harry Potter and Mr. Weasley at the station.';
        for (const lineLength of [32, 36, 40, 42, 46, 50]) {
            const rows = linesOf(lay([sentence(0, 5000, text)], { lineLength }));
            expect(rows.some((row) => row.includes('Harry Potter'))).toBe(true);
            expect(rows.some((row) => row.includes('Mr. Weasley'))).toBe(true);
        }
    });

    it('keeps a pronoun, an auxiliary or a negation with its verb', () => {
        const text = 'Whatever happens out there tonight, we will not give up on the people who need us.';
        for (const lineLength of [32, 36, 42]) {
            const cues = lay([sentence(0, 5000, text)], { lineLength });
            // Not vacuous: every word is there, on more than one line.
            expectSameWords(cues, text);
            const rows = linesOf(cues);
            expect(rows.length).toBeGreaterThan(1);
            for (const row of rows) {
                expect(row).not.toMatch(/\b(we|will|not)$/);
            }
        }
    });

    it('prefers a bottom-heavy pair of lines and never leaves one or two words on top', () => {
        const text = 'When the bell rings at noon we will meet again by the old gate.';
        const cues = lay([sentence(0, 4000, text)]);
        expect(cues.length).toBe(1);
        const [top, bottom] = cues[0].text.split('\n');
        expect(words(top).length).toBeGreaterThan(2);
        expect(top.length).toBeLessThanOrEqual(bottom.length);
    });

    it('puts a word longer than a line on one line of a two-line cue, not in a cue of its own', () => {
        const long = 'Supercalifragilisticexpialidociousexpialidociousxx'; // 50 characters
        const text = `He said ${long} loudly and then left the room quickly.`;
        const cues = lay([sentence(0, 5000, text)]);
        expectSameWords(cues, text);
        const withLong = cues.find((cue) => cue.text.includes(long));
        expect(withLong.text.split('\n').length).toBe(2);
        for (const cue of cues) expect(cue.text).not.toBe('He said');
    });

    it('breaks inside a hyphenated word only as the last resort, after any leaning word', () => {
        // Review round 3: a break inside a word cost less than one after a
        // word that leans on the next (a pronoun, a question word).
        const text = 'you it that which who what state-of-the-art where when how why';
        const rows = linesOf(lay([sentence(0, 5000, text)]));
        expect(rows.length).toBe(2);
        for (const row of rows) expect(row.endsWith('-') ? `"${row}" breaks inside a word` : 'ok').toBe('ok');
    });

    it('adds no ellipses and drops no words', () => {
        const text = 'This goes on for a while, and then a little longer, and then it goes on even longer than anyone expected it to.';
        const cues = lay([sentence(0, 9000, text)]);
        expectSameWords(cues, text);
        expect(cues.map((cue) => cue.text).join(' ')).not.toMatch(/\.\.\.|…/);
    });
});

describe('subtitle layout: CJK', () => {
    it('counts full-width as 1 and half-width as 0.5', () => {
        expect(widthOf('こんにちは', true)).toBe(5);
        expect(widthOf('abc', true)).toBe(1.5);
        expect(widthOf('漢字ab', true)).toBe(3);
        expect(widthOf('abc', false)).toBe(3);
    });

    it('breaks Japanese at 16 per line by default, by character, no line starting with punctuation', () => {
        const text = 'あの時はどうしても言えなかったけど、本当はずっと君のことを待っていたんだ。';
        expect(widthOf(text, true)).toBeGreaterThan(32);
        const cues = lay([sentence(0, 8000, text)], {}, { language: 'ja' });
        expect(cues.length).toBeGreaterThanOrEqual(2);
        for (const row of linesOf(cues)) {
            expect(widthOf(row, true)).toBeLessThanOrEqual(16);
            expect(row).not.toMatch(/^[、。！？」』）ー]/);
            expect(row).not.toMatch(/ /);
        }
        expect(cues.map((cue) => cue.text.replace(/\n/g, '')).join('')).toBe(text);
        // The comma is where it splits.
        expect(cues[0].text.replace(/\n/g, '')).toMatch(/、$/);
    });

    it('scales the CJK line from 16 at 42 with the viewer\'s line length', () => {
        const text = 'あの時はどうしても言えなかったけど本当はずっと待っていた';
        const narrow = linesOf(lay([sentence(0, 8000, text)], { lineLength: 32 }, { language: 'ja' }));
        const wide = linesOf(lay([sentence(0, 8000, text)], { lineLength: 50 }, { language: 'ja' }));
        // Not vacuous: both hold the whole text, the narrow one on more lines.
        expect(narrow.join('')).toBe(text);
        expect(wide.join('')).toBe(text);
        expect(narrow.length).toBeGreaterThan(wide.length);
        for (const row of narrow) expect(widthOf(row, true)).toBeLessThanOrEqual(Math.round(16 * 32 / 42));
        for (const row of wide) expect(widthOf(row, true)).toBeLessThanOrEqual(Math.round(16 * 50 / 42));
        expect(Math.max(...wide.map((row) => widthOf(row, true)))).toBeGreaterThan(Math.round(16 * 32 / 42));
    });
});

// Speech said at `cps` characters a second from 0: the span it takes.
const spoken = (text, cps) => sentence(0, Math.round([...text].length / cps * 1000), text);

// The parts of one sentence cover its speech: each ends the minimum gap
// before the next starts (no blank inside the sentence), and the last stays
// at least 500 ms past the speech.
const expectCovers = (cues, speechEndMs) => {
    for (let i = 0; i + 1 < cues.length; i += 1) expect(cues[i].endMs).toBe(cues[i + 1].startMs - GAP_MS);
    expect(cues[cues.length - 1].endMs).toBeGreaterThanOrEqual(speechEndMs + 500);
    expect(cues[cues.length - 1].endMs).toBeLessThanOrEqual(speechEndMs + 1500);
};

// Each of `kept` stays whole on one line.
const expectKept = (cues, kept) => {
    const rows = linesOf(cues);
    expect(rows.length).toBeGreaterThan(0);
    for (const word of kept) expect(rows.some((row) => row.includes(word)) ? word : `${word} split: ${JSON.stringify(rows)}`).toBe(word);
};

describe('subtitle layout: CJK words and scripts', () => {
    it('breaks Japanese after a particle, not inside a word', () => {
        const text = 'あの時はどうしても言えなかったけど、本当はずっと君のことを待っていたんだ。';
        expectKept(lay([sentence(0, 8000, text)], {}, { language: 'ja' }), ['こと', 'けど', '待って']);
        const plain = 'あの時はどうしても言えなかったけど本当はずっと君のことを待っていたんだよねそれだけは忘れないでほしいんだよ';
        expectKept(lay([sentence(0, 9000, plain)], {}, { language: 'ja' }), ['けど', 'こと', '待って']);
    });

    it('never starts a Japanese line with the particle of the word before', () => {
        // Review round 2: 君のこと / を待って. こと ends in と, itself a
        // particle elsewhere, so the break before を read as a word's end.
        const rows = linesOf(lay([sentence(0, 3000, '本当はずっと君のことを待っていたんだよ。')], {}, { language: 'ja' }));
        expect(rows.length).toBe(2);
        for (const row of rows) expect(row.startsWith('を') ? `"${row}" starts with を` : 'ok').toBe('ok');
        expectKept([{ text: rows.join('\n') }], ['ことを']);
    });

    it('breaks Japanese at a change of script, and keeps a Latin name whole', () => {
        const text = 'これはiPhone 15 Pro Maxの新しいカメラです。すごいでしょう？';
        expectKept(lay([sentence(0, 5000, text)], {}, { language: 'ja' }), ['iPhone 15 Pro Max', 'カメラ']);
    });

    it('does not break a Chinese word in two', () => {
        const text = '我们明天早上八点在火车站见面然后一起去北京';
        expectKept(lay([sentence(0, 4667, text)], {}, { language: 'zh' }), ['火车站', '北京', '见面']);
    });

    it('reads a Korean space as a word space, so the comma is where it breaks', () => {
        const text = '나는 어제 친구와 함께 시장에 가서, 맛있는 음식을 많이 먹었고 그 다음에 영화를 봤어요';
        const rows = linesOf(lay([sentence(0, 8000, text)], {}, { language: 'ko' }));
        expect(rows.some((row) => row.endsWith('가서,'))).toBe(true);
    });

    it('lays a Latin sentence in a Japanese track out as Japanese, so it can share a cue', () => {
        // Review round 2: "OK。" 50 ms before a Japanese sentence was laid
        // out as Latin, could share no cue with it, and flashed for 267 ms.
        const cues = lay([sentence(0, 300, 'OK。'), sentence(350, 3000, 'これはiPhone 15 Pro Maxの新しいカメラです。')], {}, { language: 'ja' });
        for (const cue of cues) expect(cue.endMs - cue.startMs).toBeGreaterThanOrEqual(SHORTEST_PART_MS);
        // Joined the Japanese way: no space after 。.
        expect(cues[0].text.startsWith('OK。これは')).toBe(true);
        const latin = lay([sentence(0, 200, 'OK.'), sentence(250, 3000, 'あの時はどうしても言えなかった。')], {}, { language: 'ja' });
        expect(latin.map((cue) => cue.text.replace(/\s/g, ''))).toEqual(['OK.あの時はどうしても言えなかった。']);
        // Counted the Japanese way: half-width characters count a half.
        for (const row of linesOf(cues)) expect(widthOf(row, true)).toBeLessThanOrEqual(16);
    });

    it('reads all-kanji Japanese at the Japanese speed when the track is Japanese', () => {
        // 11 characters said in 0.5 s: up for their reading time, at 7/20 of
        // the Latin speed for Japanese (11/20 for Chinese, without the language).
        const text = '今日東京大雨警報発令中';
        const [japanese] = lay([sentence(0, 500, text)], {}, { language: 'ja' });
        expect(japanese.endMs).toBe(Math.round(11 / (READING_SPEEDS.standard * 7 / 20) * 1000));
        const [unknown] = lay([sentence(0, 500, text)], {}, { language: null });
        expect(unknown.endMs).toBe(Math.round(11 / (READING_SPEEDS.standard * 11 / 20) * 1000));
    });
});

describe('subtitle layout: durations', () => {
    it('a 5-character line in an 11 s music-filled region is one cue, up 7 s, not 11 s', () => {
        // The region's span is far longer than "Yeah." takes to say (5
        // characters at the slowest speech, 2 a second: 2.5 s): it is one
        // cue, not fragments spread over the music. Where in the span it was
        // said is not known, so it stays as long as a cue may (Michael on
        // 0.1.55: a 5-character line up for 11.4 s).
        const cues = lay([sentence(10000, 21400, 'Yeah.')]);
        expect(cues).toEqual([{ startMs: 10000, endMs: 10000 + MAX_CUE_MS, text: 'Yeah.' }]);
    });

    it('a line whose words come at the end of its span is still up when they are said', () => {
        // Michael on 0.1.56: "now sometimes they disappear before a sentence
        // was finished". Tomb Raider King 3:40.78, そんな。: the voice
        // detector heard 5 s of sound, and the line is said at its end (the
        // official "Impossible..." starts at 3:44.92; the dialogue stem is
        // voiced up to 3:45.80). The trim took the word to sit at the span's
        // start and the cue left at 3:43.78, before it was said.
        const [cue] = lay([sentence(220780, 225800, 'そんな。', [], false, 'ja')], {}, { language: 'ja' });
        expect(cue.endMs).toBe(225800 + 500);
    });

    it('a short line leaves at its span\'s end, the same with or without places speech resumes in it', () => {
        // Review rounds 2 and 3: the trim once ended cues on or near the last
        // onset while the voice went on. The out-time no longer depends on
        // the onsets at all: it is the span's end and the lead-out, within 7 s.
        const cases = [
            // Speech resumes 5 s into an 11.4 s span: up the 7 s a cue may be.
            [sentence(10000, 21400, 'Yeah.', [15000]), 'en', 10000 + MAX_CUE_MS],
            // Tomb Raider, 透明な世界に。: speech resumes 5.8 s into a 6.1 s span.
            [sentence(1311830, 1317950, '透明な世界に。', [1316250, 1316710, 1317630]), 'ja', 1317950 + 500],
            // Tomb Raider, 哇！: speech resumes 2.94 s into a 5 s span.
            [sentence(0, 5000, '哇！', [2940]), 'ja', 5000 + 500],
        ];
        for (const [heard, language, endMs] of cases) {
            const [withOnsets] = lay([heard], {}, { language });
            const [without] = lay([{ ...heard, onsets: [] }], {}, { language });
            expect([withOnsets.endMs, without.endMs]).toEqual([endMs, endMs]);
        }
    });

    it('starts the part said where speech last resumes there, at the end of a span the trim splits', () => {
        // SHORTEST_WORD_MS: the trim keeps the time the parts are split for
        // that long past the last onset, so a part can start at it. Without
        // it, 急げ。 (said where speech resumes, 12.75 s in) would start at
        // its share of the characters, 2.1 s before it is said.
        const text = 'ここから出ないと間に合わない。急げ。';
        const cues = lay([sentence(0, 14000, text, [12750])], {}, { language: 'ja' });
        expect(cues[cues.length - 1]).toEqual({ startMs: 12750, endMs: 14500, text: '急げ。' });
        expectWithinLimits(cues, { chars: 16 });
    });

    it('splits a Japanese span for the slowest Japanese delivery measured, not a scaled Latin one', () => {
        // Review round 3: Tomb Raider's 331 voiced sentences put the slowest
        // Japanese delivery (2nd percentile) at 1.6 characters a second.
        // 11 wide characters take at most 6.9 s at that rate: one cue in a
        // 12 s span. At the Latin 2 scaled by the reading scale (1.4 a
        // second) they would take 7.9 s, over a cue's 7, and break in two.
        const text = 'どうしてそんなことを。';
        expect(widthOf(text, true)).toBe(11);
        const cues = lay([sentence(0, 12000, text)], {}, { language: 'ja' });
        expect(cues).toEqual([{ startMs: 0, endMs: MAX_CUE_MS, text }]);
    });

    it('does not trim a short word drawn out at the slowest delivery heard in the films', () => {
        // Sintel, "A dragon.": 9 characters voiced for 3.7 s (2.4 a second,
        // among the slowest of the replayed films' voiced sentences) is said,
        // not music: the line stays for all of its 4.24 s span.
        const [dragon] = lay([sentence(143270, 147510, 'A dragon.')]);
        expect(dragon.endMs).toBe(147510 + 500);
    });

    it('stays until 500 ms after the speech, longer to be read, at most 1.5 s past the speech', () => {
        const text = 'The last train back leaves at a quarter past nine.'; // 50 characters
        // Two lines: 49 characters read, the space that became the line
        // break is not one.
        // Said over 6 s: 500 ms past the speech, it has long been read.
        const [slowSpeech] = lay([sentence(0, 6000, text)]);
        expect(widthOf(slowSpeech.text, false)).toBe(49);
        expect(slowSpeech.endMs).toBe(6500);
        // Said in 2 s: up for its reading time (49 at 17 a second).
        const [standard] = lay([sentence(0, 2000, text)]);
        expect(standard.endMs).toBe(Math.round(49 / READING_SPEEDS.standard * 1000));
        // Read slowly (49 at 13 a second, 3769 ms): held to 1.5 s past the speech.
        const [slow] = lay([sentence(0, 2000, text)], { readingSpeed: 'slow' });
        expect(slow.endMs).toBe(3500);
    });

    it('a 21-character Mandarin sentence said over 4.7 s stays for all of it', () => {
        const cues = lay([spoken('我们明天早上八点在火车站见面然后一起去北京', 4.5)], {}, { language: 'zh' });
        expectCovers(cues, 4667);
    });

    it('a 98-character sentence said slowly leaves no blank inside it and does not end early', () => {
        const cues = lay([spoken(MICHAEL_ROW, 10)]);
        expect(cues.length).toBeGreaterThan(1);
        expectCovers(cues, 9800);
    });

    it('a Japanese sentence leaves no blank between its two cues', () => {
        const text = 'あの時はどうしても言えなかったけど、本当はずっと君のことを待っていたんだ。';
        const cues = lay([spoken(text, 6)], {}, { language: 'ja' });
        expect(cues.length).toBe(2);
        expectCovers(cues, Math.round([...text].length / 6 * 1000));
    });

    it('never moves a part to a speech onset that would leave a part over 7 s and a blank after it', () => {
        // Said over 13 s: two parts, the second's share near 6.5 s; an
        // onset at 8.5 s would make the first part 8.5 s long.
        const text = 'We crossed the river before the sun came up, and nobody saw us leave the village behind.';
        const cues = lay([sentence(0, 13000, text, [8500])]);
        expect(cues.length).toBe(2);
        expectCovers(cues, 13000);
    });

    it('a line said fast stays longer for a slow reader', () => {
        const text = 'I told you not to come back here again, and you came anyway, Sam.';
        const end = (readingSpeed) => lay([spoken(text, 20)], { readingSpeed }).pop().endMs;
        expect(end('slow')).toBeGreaterThan(end('standard'));
        expect(end('standard')).toBeGreaterThan(end('fast'));
    });

    it('stops a line the minimum gap before the next one', () => {
        const cues = lay([sentence(0, 2500, 'We should leave after lunch today.'), sentence(2700, 4000, 'Fine.')]);
        expect(cues[0].endMs).toBe(2700 - GAP_MS);
    });

    it('closes a gap under 500 ms to the minimum gap, keeps a longer one', () => {
        // The first line's own end: its speech end plus 500 (1500). The next
        // starting 100 ms after that is chained.
        const chained = lay([sentence(0, 1000, 'Wait for me.'), sentence(1600, 3000, 'Fine.')]);
        expect(chained[0].endMs).toBe(1600 - GAP_MS);
        const apart = lay([sentence(0, 1000, 'Wait for me.'), sentence(2600, 3500, 'Fine.')]);
        expect(apart[0].endMs).toBe(1500);
    });

    it('uses two frames of the video as the gap when the frame rate is known', () => {
        const cues = lay([sentence(0, 2500, 'We should leave after lunch today.'), sentence(2700, 4000, 'Fine.')], {}, { frameRate: 25 });
        expect(cues[0].endMs).toBe(2700 - 80);
    });

    it('holds a short line 1 s when the next allows, and shows it with the next when that comes too soon', () => {
        // "Eh." could be up only 517 ms before "Oh.": the two share a cue
        // (BBC 3.8: two short sentences in one cue), up until 500 ms after
        // "Oh." is said.
        const cues = lay([sentence(0, 300, 'Eh.'), sentence(600, 900, 'Oh.'), sentence(5000, 5300, 'Ah.')]);
        expect(cues).toEqual([
            { startMs: 0, endMs: 1400, text: 'Eh. Oh.' },
            { startMs: 5000, endMs: 5000 + MIN_CUE_MS, text: 'Ah.' },
        ]);
    });

    it('never shows a cue under 833 ms when a neighbour can take its words', () => {
        const dense = lay([sentence(0, 100, 'A.'), sentence(120, 200, 'B.'), sentence(150, 300, 'C.')]);
        expect(dense.map((cue) => cue.text)).toEqual(['A. B. C.']);
        expect(dense[0].endMs - dense[0].startMs).toBeGreaterThanOrEqual(SHORTEST_PART_MS);
        const same = lay([sentence(1000, 2000, 'Alpha.'), sentence(1000, 3000, 'Beta.')]);
        expect(same.length).toBe(1);
        expect(same[0].endMs - same[0].startMs).toBeGreaterThanOrEqual(SHORTEST_PART_MS);
    });

    it('never shows a short line early with the one before it: only a cue it follows closely takes it', () => {
        // Review round 2: "え？" said at 6 s, 3 s after the sentence before
        // ends, was merged into it and shown from 0 s. The next sentence
        // fills its two lines, so neither neighbour may take it: it stays a
        // brief cue of its own, at its own time.
        const cues = lay([
            sentence(0, 3000, 'あの時はどうしても言えなかった。'),
            sentence(6000, 6200, 'え？'),
            sentence(6250, 12000, '本当はずっと君のことを待っていたんだよ、それだけは忘れないで。'),
        ], {}, { language: 'ja' });
        const shown = cues.find((cue) => cue.text.includes('え？'));
        expect(shown.startMs).toBe(6000);
        expect(cues[0].text).not.toContain('え？');
        // Said right after the one before (under 500 ms), it still joins it.
        const close = lay([
            sentence(0, 3000, 'あの時はどうしても言えなかった。'),
            sentence(3200, 3400, 'え？'),
            sentence(3450, 9000, '本当はずっと君のことを待っていたんだよ、それだけは忘れないで。'),
        ], {}, { language: 'ja' });
        expect(close[0].text.replace(/\n/g, '')).toContain('言えなかった。え？');
    });

    it('keeps a short cue when no neighbour can take its words within the limits: the words win', () => {
        const first = 'We crossed the river before the sun came up, and nobody saw us.'; // 64
        const second = 'They left the village behind them and never once looked back at it.'; // 69
        const cues = lay([sentence(0, 400, first), sentence(500, 4500, second)]);
        expectOrdered(cues);
        expectSameWords(cues, `${first} ${second}`);
        expect(cues[0].text.replace(/\n/g, ' ')).toBe(first);
        expect(cues[0].endMs - cues[0].startMs).toBeLessThan(SHORTEST_PART_MS);
    });

    it('never keeps a cue up past 7 s, and splits a slowly spoken sentence so its parts fit', () => {
        const text = 'Well... I suppose we could try the northern pass, if the snow has cleared by then.';
        const cues = lay([sentence(0, 16000, text)]);
        expectWithinLimits(cues);
        expect(cues.length).toBeGreaterThanOrEqual(3);
        for (const cue of cues) expect(cue.endMs - cue.startMs).toBeLessThanOrEqual(MAX_CUE_MS);
    });

    it('times the parts of a sentence by their share of its characters, snapped to a nearer speech onset', () => {
        // Two parts of about 45 characters each: the second's share is near
        // 5000. An onset at 5600 is nearer that than the first part's start,
        // so the second part starts there.
        const text = 'We crossed the river before the sun came up, and nobody saw us leave the village behind.';
        const plain = lay([sentence(0, 10000, text)]);
        expect(plain.length).toBe(2);
        const share = plain[1].startMs;
        expect(Math.abs(share - 5000)).toBeLessThan(600);
        const snapped = lay([sentence(0, 10000, text, [share + 600])]);
        expect(snapped[1].startMs).toBe(share + 600);
        // An onset nearer the first part's start than the second's share is
        // not the second part's.
        const early = lay([sentence(0, 10000, text, [1000])]);
        expect(early[1].startMs).toBe(share);
    });
});

// A track's cues in order whatever the input: each starts after the one
// before, lasts, and ends no later than the next one starts; every word
// shown once, in the order spoken.
const expectOrdered = (cues) => {
    for (const [index, cue] of cues.entries()) {
        expect(cue.endMs).toBeGreaterThan(cue.startMs);
        const next = cues[index + 1];
        if (next) {
            expect(next.startMs).toBeGreaterThan(cue.startMs);
            expect(cue.endMs).toBeLessThanOrEqual(next.startMs);
        }
    }
};

describe('subtitle layout: any input comes out in order', () => {
    it('a short line said during a long one is not shown before it, nor over it', () => {
        const cues = lay([
            sentence(0, 10000, 'We crossed the river before the sun came up, and nobody saw us leave the village behind.'),
            sentence(4000, 6000, 'Hey, wait!'),
        ]);
        expectOrdered(cues);
        expect(cues[cues.length - 1].text).toBe('Hey, wait!');
    });

    it('a sentence heard in no time does not run over the next', () => {
        const cues = lay([sentence(1000, 1000, MICHAEL_ROW), sentence(1001, 2500, 'Next one.')]);
        expectOrdered(cues);
        expect(cues.length).toBeGreaterThan(0);
    });

    it('a long sentence heard in no time still gives each of its cues the 833 ms floor where the next allows', () => {
        // Review round 2: its parts were 1 ms apart, so all but the last
        // were up for 1 ms.
        const alone = lay([sentence(1000, 1000, MICHAEL_ROW)]);
        expect(alone.length).toBeGreaterThan(1);
        for (const cue of alone) expect(cue.endMs - cue.startMs).toBeGreaterThanOrEqual(SHORTEST_PART_MS);
        expectSameWords(alone, MICHAEL_ROW);
        // The next sentence 1.2 s later: the parts share what time there is,
        // and none runs into it.
        const tight = lay([sentence(1000, 1000, MICHAEL_ROW), sentence(2200, 3500, 'Next one.')]);
        expectOrdered(tight);
        expectSameWords(tight, `${MICHAEL_ROW} Next one.`);
        for (const cue of tight) expect(cue.endMs - cue.startMs).toBeGreaterThan(300);
    });

    it('drops a malformed sentence loudly and lays out the rest', () => {
        // Review round 4: one malformed sentence threw, and every sentence
        // after it was never shown again.
        const error = jest.spyOn(console, 'error').mockImplementation(() => {});
        try {
            const dropped = [];
            const bad = { startMs: Number.NaN, endMs: 2000, text: 'Broken.', onsets: [], filler: false, language: null };
            // Unmarked: whether it is fillers alone, or its language, is not
            // known, so it is not guessed.
            const unmarked = { startMs: 2000, endMs: 2500, text: 'Unmarked.', onsets: [], language: null };
            const noLanguage = { startMs: 2600, endMs: 2900, text: 'No language.', onsets: [], filler: false };
            const notACode = { ...sentence(2950, 2990, 'Not a code.'), language: 5 };
            const cues = lay([sentence(0, 1500, 'Before it.'), bad, unmarked, noLanguage, notACode, sentence(3000, 4500, 'After it.'), null], {}, { onDropped: (s) => dropped.push(s) });
            expect(cues.map((cue) => cue.text)).toEqual(['Before it.', 'After it.']);
            expect(dropped).toEqual([bad, unmarked, noLanguage, notACode, null]);
            expect(error).toHaveBeenCalledWith(expect.stringMatching(/dropped a malformed sentence.*Broken\./));
        } finally {
            error.mockRestore();
        }
    });

    it('two sentences heard from the same moment come out one after the other', () => {
        const cues = lay([sentence(1000, 2000, 'Alpha.'), sentence(1000, 3000, 'Beta.')]);
        expectOrdered(cues);
        expect(cues.map((cue) => cue.text).join(' ')).toBe('Alpha. Beta.');
    });

    it('holds over randomized sentences: in order, never overlapping, every word once', () => {
        // mulberry32: a seeded generator, so a failure reproduces.
        let seed = 20261207;
        const random = () => {
            seed = (seed + 0x6D2B79F5) | 0;
            let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
            t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
            return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
        };
        const pick = (list) => list[Math.floor(random() * list.length)];
        const vocabulary = words('the a we they will not go back to old harbour river and but in on Harry Potter Supercalifragilisticexpialidociousness yes, wait! now. really? here');
        for (let round = 0; round < 300; round += 1) {
            const sentences = Array.from({ length: 1 + Math.floor(random() * 6) }, () => {
                const startMs = Math.floor(random() * 20000);
                const endMs = startMs + Math.floor(random() * 12000) - 1000;
                const text = Array.from({ length: 1 + Math.floor(random() * 30) }, () => pick(vocabulary)).join(' ');
                const onsets = Array.from({ length: Math.floor(random() * 3) }, () => startMs + Math.floor(random() * 12000));
                return sentence(startMs, endMs, text, onsets);
            });
            const settings = { lines: pick([1, 2]), lineLength: pick([32, 42, 50]), readingSpeed: pick(['slow', 'standard', 'fast']) };
            const cues = lay(sentences, settings);
            expectOrdered(cues);
            for (const cue of cues) {
                expect(cue.endMs - cue.startMs).toBeLessThanOrEqual(MAX_CUE_MS);
                expect(cue.text.split('\n').length).toBeLessThanOrEqual(settings.lines);
            }
            const spoken = [...sentences].sort((a, b) => a.startMs - b.startMs).flatMap((s) => words(s.text));
            expect(words(cues.map((cue) => cue.text.replace(/\n/g, ' ')).join(' '))).toEqual(spoken);
        }
    });
});

describe('subtitle layout: the viewer\'s settings', () => {
    const text = 'Captain Waygoleon was a perfect example of the kind of person that every magic knight should have.';

    it('one line per cue when the viewer asks for one', () => {
        const cues = lay([sentence(0, 7000, text)], { lines: 1 });
        expectWithinLimits(cues, { lines: 1 });
        expectSameWords(cues, text);
        expect(cues.length).toBeGreaterThanOrEqual(3);
    });

    it('a longer line length makes fewer, wider lines', () => {
        const narrow = lay([sentence(0, 7000, text)], { lineLength: 32 });
        const wide = lay([sentence(0, 7000, text)], { lineLength: 50 });
        expectWithinLimits(narrow, { chars: 32 });
        expectWithinLimits(wide, { chars: 50 });
        expect(linesOf(wide).length).toBeLessThan(linesOf(narrow).length);
    });

    it('a slower reading speed holds lines longer', () => {
        // Said in 2 s: the reading time, not the speech, decides.
        const cues = (readingSpeed) => lay([sentence(0, 2000, 'The last train back leaves at a quarter past nine.')], { readingSpeed });
        expect(cues('slow')[0].endMs).toBeGreaterThan(cues('standard')[0].endMs);
        expect(cues('standard')[0].endMs).toBeGreaterThan(cues('fast')[0].endMs);
    });

    it('refuses settings it does not know, loudly', () => {
        expect(() => lay([], { readingSpeed: 'warp' })).toThrow(/reading speed/);
        expect(() => lay([], { lineLength: 80 })).toThrow(/line length/);
        expect(() => lay([], { lines: 3 })).toThrow(/lines/);
        expect(() => lay([], { showFillers: 'yes' })).toThrow(/fillers/);
        expect(() => lay([], { showFillers: undefined })).toThrow(/fillers/);
        expect(() => lay([], { otherLanguages: 'translate' })).toThrow(/other languages/);
    });
});

// Michael 2026-12-08, on lines the model is sure are in another language
// than the track's (a song in Japanese over an English film): "lets make it
// a setting, lets show them its interesting". Two values: shown in their
// language (the default) or hidden. The shell says each sentence's
// language; the layout compares it with the track's and leaves the others
// out when hidden, before anything is timed or merged.
describe('subtitle layout: lines in another language', () => {
    const track = [
        heardIn('en', 0, 2000, 'Where are you going?'),
        heardIn('ja', 5000, 7000, '進んでいると誰かに慰めてほしい'),
        heardIn('en', 9000, 10500, 'Over there.'),
    ];
    const texts = (cues) => cues.map((cue) => cue.text.replace(/\n/g, ''));

    it('shows them in their language by default, and hides them when the viewer says so', () => {
        expect(DEFAULT_LAYOUT.otherLanguages).toBe('show');
        expect(texts(lay(track))).toEqual(['Where are you going?', '進んでいると誰かに慰めてほしい', 'Over there.']);
        expect(texts(lay(track, { otherLanguages: 'hide' }))).toEqual(['Where are you going?', 'Over there.']);
    });

    it('hides nothing it cannot compare: a track or a sentence of no known language', () => {
        expect(texts(lay(track, { otherLanguages: 'hide' }, { language: null }))).toHaveLength(3);
        const unnamed = [heardIn('en', 0, 2000, 'Where are you going?'), heardIn(null, 5000, 6000, 'Somewhere.')];
        expect(texts(lay(unnamed, { otherLanguages: 'hide' }))).toEqual(['Where are you going?', 'Somewhere.']);
    });

    it('lays the track out, when they are hidden, exactly as if they were never heard', () => {
        // Said inside the line before it and right after it: shown, it cuts
        // that line short and could share its cue; hidden, neither.
        const inside = [heardIn('en', 0, 3000, 'We should leave after lunch today.'), heardIn('ko', 1500, 1800, '아, 그래.'), heardIn('en', 3200, 4000, 'Fine.')];
        const without = inside.filter((s) => s.language === 'en');
        expect(lay(inside, { otherLanguages: 'hide' })).toEqual(lay(without));
        expect(lay(inside)).not.toEqual(lay(without));
        // (Latin both: lines of two scripts never share a cue anyway.)
        const close = [heardIn('en', 0, 300, 'Go.'), heardIn('es', 600, 900, 'Vamos.')];
        expect(texts(lay(close))).toEqual(['Go. Vamos.']);
        expect(lay(close, { otherLanguages: 'hide' })).toEqual([{ startMs: 0, endMs: MIN_CUE_MS, text: 'Go.' }]);
    });

    it('toggled live on one cache, each layout is the one it would be fresh', () => {
        const { createLayoutCache } = require('../src/routes/Player/subtitleLayout');
        const cache = createLayoutCache();
        for (const otherLanguages of ['show', 'hide', 'show', 'hide']) {
            expect(lay(track, { otherLanguages }, { cache })).toEqual(lay(track, { otherLanguages }));
        }
    });

    it('starts the cache over when the setting changes', () => {
        const { createLayoutCache } = require('../src/routes/Player/subtitleLayout');
        const cache = createLayoutCache();
        lay(track, {}, { cache });
        const kept = new Map(cache.parts);
        lay(track, { otherLanguages: 'hide' }, { cache });
        expect(cache.context.settings.otherLanguages).toBe('hide');
        for (const [key, parts] of cache.parts) expect(kept.get(key)).not.toBe(parts);
    });
});

// Michael 2026-12-08: "Show sounds like hmm and uh", on by default. The
// shell marks each sentence that is fillers alone (fillers.rs); the layout
// leaves the marked ones out when the setting is off, before anything is
// timed or merged, so the track is laid out as if they were never heard.
describe('subtitle layout: sounds like hmm and uh', () => {
    const track = [
        sentence(0, 2000, 'Where are you going?'),
        fillerSentence(5000, 5400, 'Hmm.'),
        sentence(9000, 10500, 'Over there.'),
    ];
    const texts = (cues) => cues.map((cue) => cue.text);

    it('shows them by default, and hides them when the viewer turns them off', () => {
        expect(DEFAULT_LAYOUT.showFillers).toBe(true);
        expect(texts(lay(track))).toEqual(['Where are you going?', 'Hmm.', 'Over there.']);
        expect(texts(lay(track, { showFillers: false }))).toEqual(['Where are you going?', 'Over there.']);
    });

    it('lays the track out, when they are hidden, exactly as if they were never heard', () => {
        // Said inside the line before it: shown, it cuts that line's speech
        // short; hidden, it must not.
        const inside = [
            sentence(0, 3000, 'We should leave after lunch today.'),
            fillerSentence(1500, 1800, 'Uh.'),
            sentence(3200, 4000, 'Fine.'),
        ];
        const without = inside.filter((s) => !s.filler);
        expect(lay(inside, { showFillers: false })).toEqual(lay(without));
        expect(lay(inside)).not.toEqual(lay(without));
    });

    it('merges a shown filler with a neighbour under the 833 ms floor, and never a hidden one', () => {
        // "Go." could be up 517 ms before "Hmm." comes: shown, the two share
        // a cue (like "Eh. Oh." in the durations above).
        const close = [sentence(0, 300, 'Go.'), fillerSentence(600, 900, 'Hmm.'), sentence(5000, 5300, 'Ah.')];
        expect(lay(close)).toEqual([
            { startMs: 0, endMs: 1400, text: 'Go. Hmm.' },
            { startMs: 5000, endMs: 5000 + MIN_CUE_MS, text: 'Ah.' },
        ]);
        // Hidden: "Go." stands alone, up its full second, and no cue holds "Hmm.".
        const hidden = lay(close, { showFillers: false });
        expect(hidden).toEqual([
            { startMs: 0, endMs: MIN_CUE_MS, text: 'Go.' },
            { startMs: 5000, endMs: 5000 + MIN_CUE_MS, text: 'Ah.' },
        ]);
        // A filler first, a real line right after it: the same both ways round.
        const before = [fillerSentence(0, 300, 'Uh.'), sentence(600, 900, 'Go.')];
        expect(texts(lay(before))).toEqual(['Uh. Go.']);
        expect(lay(before, { showFillers: false })).toEqual([{ startMs: 600, endMs: 600 + MIN_CUE_MS, text: 'Go.' }]);
        for (const cue of lay([...close, ...before.map((s) => ({ ...s, startMs: s.startMs + 20000, endMs: s.endMs + 20000 }))], { showFillers: false })) {
            expect(cue.text).not.toMatch(/Hmm|Uh/);
        }
    });

    it('a line with words in it is never hidden, whatever it starts with', () => {
        const cues = lay([sentence(0, 1500, 'Oh. Okay.'), sentence(3000, 4000, 'Mm-hmm.')], { showFillers: false });
        expect(texts(cues)).toEqual(['Oh. Okay.', 'Mm-hmm.']);
    });

    it('toggled live on one cache, each layout is the one it would be fresh', () => {
        // The player keeps one cache per track and lays it out again on the
        // change event (useSubtitles, onSubtitleLayoutChange).
        const { createLayoutCache } = require('../src/routes/Player/subtitleLayout');
        const cache = createLayoutCache();
        for (const showFillers of [true, false, true, false]) {
            expect(lay(track, { showFillers }, { cache })).toEqual(lay(track, { showFillers }));
        }
    });

    it('starts the cache over when the setting changes', () => {
        const { createLayoutCache } = require('../src/routes/Player/subtitleLayout');
        const cache = createLayoutCache();
        lay(track, {}, { cache });
        const kept = new Map(cache.parts);
        lay(track, { showFillers: false }, { cache });
        expect(cache.context.settings.showFillers).toBe(false);
        for (const [key, parts] of cache.parts) expect(kept.get(key)).not.toBe(parts);
    });
});

// A track grows a batch at a time and is laid out again after each: the
// sentences already laid out are reused, not laid out again (review: 67 ms
// for 1500 sentences on every batch).
describe('subtitle layout: the cache', () => {
    const { createLayoutCache } = require('../src/routes/Player/subtitleLayout');
    const track = [
        sentence(0, 4000, MICHAEL_ROW),
        sentence(9000, 24000, MICHAEL_LONG),
        sentence(30000, 32000, 'We should leave after lunch.'),
    ];

    it('lays a track out exactly as without it', () => {
        const cache = createLayoutCache();
        expect(lay(track, {}, { cache })).toEqual(lay(track));
        expect(lay(track, {}, { cache })).toEqual(lay(track));
    });

    it('reuses the sentences already laid out when one more arrives', () => {
        const cache = createLayoutCache();
        lay(track.slice(0, 2), {}, { cache });
        const first = new Map(cache.parts);
        expect(first.size).toBe(2);
        lay(track, {}, { cache });
        expect(cache.parts.size).toBe(3);
        // The first sentence ends before the second starts either way: its
        // parts are the very same; the second's span is clipped differently
        // only if the new one starts inside it, and here it does not.
        for (const [key, parts] of first) expect(cache.parts.get(key)).toBe(parts);
    });

    it('lays a sentence heard in no time out again when the next one arrives', () => {
        // Its parts take time up to the next sentence's start.
        const cache = createLayoutCache();
        const zero = sentence(1000, 1000, MICHAEL_ROW);
        lay([zero], {}, { cache });
        const both = [zero, sentence(2200, 3500, 'Next one.')];
        expect(lay(both, {}, { cache })).toEqual(lay(both));
    });

    it('compares the box by its values, not by the object that holds them', () => {
        // Review round 2: a fit whose room changed in place kept the old
        // layout; an equal fit in a new object laid everything out again.
        const measure = (text) => [...text].length * 10;
        const cache = createLayoutCache();
        const fit = { room: 300, measure };
        lay(track, {}, { fit, cache });
        const kept = new Map(cache.parts);
        lay(track, {}, { fit: { room: 300, measure }, cache });
        for (const [key, parts] of kept) expect(cache.parts.get(key)).toBe(parts);
        fit.room = 600;
        expect(lay(track, {}, { fit, cache })).toEqual(lay(track, {}, { fit: { room: 600, measure } }));
    });

    it('starts over when a setting, the language or the box changes', () => {
        const cache = createLayoutCache();
        lay(track, {}, { cache });
        const fit = { room: 300, measure: (text) => [...text].length * 10 };
        for (const [settings, options] of [[{ lineLength: 32 }, {}], [{ lineLength: 32 }, { language: null }], [{ lineLength: 32 }, { language: null, fit }]]) {
            expect(lay(track, settings, { ...options, cache })).toEqual(lay(track, settings, options));
        }
    });
});

// The box on screen (packages/video/src/withHTMLSubtitles/subtitleBox.js):
// a line of two or more words is never wider than the box in the font shown,
// so the browser never wraps a cue into more lines than the setting. Review
// on the first round: at size 150 on a 16:9 window the 42-character lines
// wrapped into 3 or 4.
const { subtitleBoxWidth, textRoom, CUE_PADDING_EM } = require('../../../packages/video/src/withHTMLSubtitles/subtitleBox');
const NUNITO = require('./fixtures/nunitoSansWidths.json').em;

describe('subtitle layout: the box on screen', () => {
    // A face where every character is `px` wide.
    const monospace = (px) => (text) => [...text].length * px;

    it('no line is wider than the box, when that is less than the setting', () => {
        const fit = { room: 300, measure: monospace(10) };
        const cues = lay([sentence(1000, 7500, MICHAEL_ROW)], {}, { fit });
        expectWithinLimits(cues, { chars: 30 });
        expectSameWords(cues, MICHAEL_ROW);
        const japanese = lay([sentence(0, 8000, 'あの時はどうしても言えなかったけど、本当はずっと君のことを待っていたんだ。')], {}, { language: 'ja', fit: { room: 200, measure: monospace(20) } });
        expect(japanese.length).toBeGreaterThan(1);
        for (const row of linesOf(japanese)) expect([...row].length).toBeLessThanOrEqual(10);
    });

    it('breaks a hyphenated word or a path wider than the box itself, so the browser never has to', () => {
        // Review round 2: a single token wider than the box was let through
        // whole, and the browser (white-space: pre-wrap) broke it at a hyphen
        // into a line the layout did not count.
        const fit = { room: 300, measure: monospace(10) };
        const compound = 'editor-in-chief-of-the-northern-gazette'; // 39 characters
        const text = `We met the ${compound} at the station and then the mayor at home.`;
        const cues = lay([sentence(0, 5000, text)], {}, { fit });
        for (const row of linesOf(cues)) expect(fit.measure(row)).toBeLessThanOrEqual(fit.room);
        for (const cue of cues) expect(cue.text.split('\n').length).toBeLessThanOrEqual(2);
        // Nothing added at a break inside the word: a break after a hyphen
        // stands for nothing, any other for a space.
        expect(cues.map((cue) => cue.text.replace(/-\n/g, '-').replace(/\n/g, ' ')).join(' ')).toBe(text);
        const path = 'C:/Users/viewer/Videos/Holiday/2026/beach-day/clip.mkv'; // 53 characters
        const pathCues = lay([sentence(0, 5000, `Open ${path} now.`)], {}, { fit });
        for (const row of linesOf(pathCues)) expect(fit.measure(row)).toBeLessThanOrEqual(fit.room);
        // A word with no hyphen still goes whole (a word is never cut).
        const whole = lay([sentence(0, 5000, 'He said Supercalifragilisticexpialidociousness loudly.')], {}, { fit });
        expect(linesOf(whole)).toContain('Supercalifragilisticexpialidociousness');
    });

    it('a box wider than the setting changes nothing', () => {
        const texts = (fit) => lay([sentence(1000, 7500, MICHAEL_ROW)], {}, { fit }).map((cue) => cue.text);
        expect(texts({ room: 2000, measure: monospace(10) })).toEqual(texts(null));
    });

    it('refuses a box it cannot measure, loudly', () => {
        expect(() => lay([], {}, { fit: { room: -1, measure: monospace(10) } })).toThrow(/box to fit/);
        expect(() => lay([], {}, { fit: { room: Number.NaN, measure: monospace(10) } })).toThrow(/box to fit/);
        expect(() => lay([], {}, { fit: { room: 300 } })).toThrow(/box to fit/);
    });

    // Nunito Sans' advance widths (tests/fixtures/nunitoSansWidths.json),
    // the font size the renderer sets (size / 25 vmin, whole vmin) and the
    // box for the window and the picture.
    const DIALOGUE = [
        MICHAEL_ROW,
        MICHAEL_LONG,
        'Whatever happens out there tonight, we will not give up on the people who need us.',
        'We walked all the way down to the old harbour in the pouring rain that night.',
        'The last train back leaves at a quarter past nine, so we should hurry.',
        'I suppose we could try the northern pass, if the weather holds until morning.',
        'Mom, why would anyone want to go home now? We were winning, weren\'t we?',
        'WHAT ARE YOU DOING HERE AT THIS HOUR, SAM? WE MUST LEAVE NOW.',
        'It costs a million dollars and three and a half percent interest per year.',
        'Yesterday afternoon I finally met Harry Potter and Mr. Weasley at the station.',
        'Do you remember what Owen told me about the man who worked in the mill?',
    ];
    // CJK characters are not in Nunito Sans: the fallback face draws them
    // full-width, an em.
    const FULL_WIDTH_EM = 1;
    const emOf = (text) => [...text].reduce((sum, ch) => {
        if (NUNITO[ch] !== undefined) return sum + NUNITO[ch];
        if (widthOf(ch, true) === 1) return sum + FULL_WIDTH_EM;
        throw new Error(`no width for ${JSON.stringify(ch)}`);
    }, 0);
    const WINDOWS = [
        { width: 1920, height: 1080, aspect: 16 / 9 },
        { width: 1280, height: 720, aspect: 16 / 9 },
        { width: 1920, height: 1080, aspect: 2.39 },
        { width: 1440, height: 1080, aspect: 16 / 9 },
        { width: 960, height: 720, aspect: 4 / 3 },
        { width: 1000, height: 1000, aspect: 16 / 9 },
    ];
    const SIZES = [75, 100, 125, 150, 175, 200, 250];
    const SUBTITLE_SIZE_PER_VMIN = 25;

    it('a laid-out cue never needs more lines than the setting, at any box width and font size', () => {
        const sentences = DIALOGUE.map((text, k) => sentence(k * 20000, k * 20000 + 6000, text));
        let checked = 0;
        for (const view of WINDOWS) {
            for (const size of SIZES) {
                const fontPx = Math.floor(size / SUBTITLE_SIZE_PER_VMIN) * Math.min(view.width, view.height) / 100;
                const box = subtitleBoxWidth(view, view.aspect, 'contain');
                // Where the browser wraps: the box less the cue's padding.
                const room = box - 2 * CUE_PADDING_EM * fontPx;
                const fit = { room: textRoom(box, fontPx), measure: (text) => emOf(text) * fontPx };
                for (const lines of [1, 2]) {
                    for (const lineLength of [32, 42, 50]) {
                        const cues = lay(sentences, { lineLength, lines }, { fit });
                        expectSameWords(cues, DIALOGUE.join(' '));
                        for (const cue of cues) {
                            const rows = cue.text.split('\n');
                            expect(rows.length).toBeLessThanOrEqual(lines);
                            for (const row of rows) {
                                const over = emOf(row) * fontPx > room;
                                expect(over ? `size ${size} in ${view.width}x${view.height}:"${row}" is ${Math.round(emOf(row) * fontPx)} px in ${Math.round(room)}` : 'fits').toBe('fits');
                                checked += 1;
                            }
                        }
                    }
                }
            }
        }
        expect(checked).toBeGreaterThan(SIZES.length * WINDOWS.length * DIALOGUE.length);
    });

    it('so does a Japanese cue, with Latin words in it', () => {
        const text = 'これはiPhone 15 Pro Maxの新しいカメラです。あの時はどうしても言えなかったけど、本当はずっと君のことを待っていたんだ。';
        let checked = 0;
        for (const view of WINDOWS) {
            for (const size of SIZES) {
                const fontPx = Math.floor(size / SUBTITLE_SIZE_PER_VMIN) * Math.min(view.width, view.height) / 100;
                const box = subtitleBoxWidth(view, view.aspect, 'contain');
                const room = box - 2 * CUE_PADDING_EM * fontPx;
                const fit = { room: textRoom(box, fontPx), measure: (part) => emOf(part) * fontPx };
                const cues = lay([sentence(0, 9000, text)], {}, { language: 'ja', fit });
                // Every character, in order (a line break may stand for a space).
                expect(cues.map((cue) => cue.text).join('').replace(/\s/g, '')).toBe(text.replace(/\s/g, ''));
                for (const row of linesOf(cues)) {
                    expect(emOf(row) * fontPx <= room ? 'fits' : `size ${size} in ${view.width}x${view.height}: "${row}"`).toBe('fits');
                    checked += 1;
                }
            }
        }
        expect(checked).toBeGreaterThan(SIZES.length * WINDOWS.length);
    });
});
