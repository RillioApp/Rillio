//! What counts as WORDS in a line the recognizer heard (transcribe.rs): the
//! model is sure of the language of a grunt, a sigh or a laugh, and writes it
//! in whatever language it picked ("嗯。" on an English film), so a region is
//! evidence of a language only when it has words in it (Michael 2026-12-08,
//! rule 2: "we know when the model is too sure and we should handle it on
//! our own"); and a sentence with none is a filler line, which the viewer
//! may choose not to see.
//!
//! [`words`] counts a text's lexical units: what is left after punctuation
//! and the languages' fillers are taken out, in the language's own units (a
//! word between spaces or punctuation; one per character in a script
//! written without spaces, kana and Han). The fillers are DATA, below: per
//! language, the non-lexical sounds a recognizer writes as text, hesitations
//! ("uh", "えっと"), backchannels ("うん", "嗯", "응"), reactions ("oh",
//! "哇", "헉") and laughter ("ha", "あはは"). Answers are words, never
//! fillers, also when they sound like one ([`ANSWERS`]: "ええ", "uh-huh"), as
//! are lexical ones ("yes", "yeah", "okay", "はい"). A language without a
//! list counts every word it writes.
//!
//! Matching is forgiving of how a sound is spelled out: NFKC (halfwidth
//! "ｳﾝ", fullwidth "Ｈｍｍ"), case, katakana or hiragana, small kana as full
//! ("はぁ"), a long-vowel mark or tilde ("あー", "えー〜"), a small tsu
//! anywhere ("えっ", "あっあっ"), a held letter ("hmmm", "ああ", "嗯嗯").
//! A token is a filler when it is ONE listed filler, once or said over again
//! ("haha", "うんうん"); only a token all in Han may be several different
//! ones ("啊哈", "嗯哼"), each a character of its own. Mixed, short fillers
//! spelled real words ("Mum" read as "m" "u" "m", review of rule 2 P1-1).

use unicode_normalization::UnicodeNormalization;

/// Each language's fillers, by the recognizer's language name, as written
/// (they are normalized like the text when read, see [`normalize`]).
///
/// ANY CHANGE to these lists, [`ANSWERS`] or [`CANTONESE_WORDS`], or to how
/// they are matched, changes the `filler` mark saved with every sentence:
/// bump `SEGMENTATION` in transcribe.rs with it, or transcripts saved
/// before keep the old marks.
const FILLERS: &[(&str, &str)] = &[
    ("English", "uh um er erm hm mm ah oh eh huh ha hah heh hehe aw ow ugh phew whoa wow sh psst pfft tsk hmph argh ahem"),
    (
        "Japanese",
        "あ え お う ん うん はあ ふう へえ ほう わあ うわ うわあ は ひ ふ へ ほ ひい きゃ ぎゃ えっと えと あの まあ あはは えへへ うふふ ちっ くっ ぐっ ふん",
    ),
    ("Chinese", "嗯 啊 哦 噢 喔 呃 额 額 唉 哎 欸 诶 誒 嘿 哈 呵 哼 哇 呀 咦 唔 呣 哟 喲 嘻 呜 嗚"),
    // Not 唔 ([`CANTONESE_WORDS`]).
    ("Cantonese", "嗯 啊 吖 哦 喔 噢 哎 唉 欸 誒 诶 嘿 哈 呵 哼 哇 嘩 哗 咦 呀 呜 嗚"),
    ("Korean", "아 어 에 오 우 음 응 으 흠 흐음 헉 와 우와 하 하아 허 흥 휴 후 에이 아이고 어머"),
    ("Spanish", "eh ah oh ay uf hm mm ja je uy"),
    ("French", "euh ah oh hein bah hum hm pff ouf"),
    ("German", "äh ähm öh hm ah oh ach tja hä"),
    ("Portuguese", "ah oh eh hum hm ahn ai ué"),
    ("Italian", "eh ah oh ehm mah boh uh hm"),
    ("Russian", "э а о м хм ой ах ох эх ха"),
];

/// Answers that sound like fillers but say yes, no or so-so: always words
/// (review of rule 2 P2-1), a hyphen between the parts of one ("uh-huh" is
/// the tokens "uh" "huh"). The parts make the answer only joined by a hyphen
/// in the text, or written as one word ("uhhuh"); apart they are
/// hesitations ("Uh, uh.", "Uh. Huh?", review round 4 P3). Matched as written ([`as_answer`]): a held
/// letter is the same answer in Latin and Cyrillic ("Mm-hmmm", "Угуу"),
/// never in kana ("ええ" is yes where "えええ" is "え" held, a gasp). 응 and
/// うん stay fillers: Michael named both as such (rule 2: "嗯, うん, 응").
const ANSWERS: &[(&str, &str)] = &[
    ("English", "uh-huh uh-uh mm-hmm mm-hm mhm mhmm mmhmm"),
    ("Japanese", "ええ ううん まあまあ"),
    ("Russian", "ага угу"),
];

/// Han fillers in Chinese that are words in Cantonese: 唔 is "not". Never a
/// filler when Cantonese is among the languages a text is read in (review
/// round 2 P3: read with Cantonese and Chinese, the Chinese list made it one).
const CANTONESE_WORDS: &[&str] = &["唔"];

/// How many lexical units `text` holds, heard in `languages` (the model's
/// names: each one's fillers and answers apply; none, or none with a list:
/// no fillers are taken out but in Han). A token all in Han is always read
/// with the Chinese fillers too (a "嗯" the model wrote in a Japanese line,
/// or in a line it named no language for), but for [`CANTONESE_WORDS`] when
/// Cantonese is among the languages. A token of nothing but marks of length
/// and breath ("ーー", "ッ") is a filler.
pub fn words(text: &str, languages: &[&str]) -> usize {
    let list = |table: &[(&str, &str)], language: &str| -> Vec<String> {
        table.iter().filter(|(name, _)| name.eq_ignore_ascii_case(language)).flat_map(|(_, list)| list.split_whitespace().map(str::to_owned)).collect()
    };
    let cantonese = languages.iter().any(|language| language.eq_ignore_ascii_case("Cantonese"));
    let words_here: Vec<String> = if cantonese { CANTONESE_WORDS.iter().map(|w| normalize(w)).collect() } else { Vec::new() };
    let fillers: Vec<String> = languages.iter().flat_map(|language| list(FILLERS, language)).map(|f| normalize(&f)).filter(|f| !words_here.contains(f)).collect();
    let han_fillers: Vec<String> = fillers.iter().cloned().chain(list(FILLERS, "Chinese").iter().map(|f| normalize(f))).filter(|f| !words_here.contains(f)).collect();
    // Each answer as its parts, and as one word ("uhhuh").
    let answers: Vec<(Vec<String>, String)> = languages
        .iter()
        .flat_map(|language| list(ANSWERS, language))
        .map(|a| (a.split('-').map(as_answer).collect(), as_answer(&a.replace('-', ""))))
        .collect();
    let tokens = tokens(&text.nfkc().collect::<String>());
    let mut count = 0;
    let mut i = 0;
    while i < tokens.len() {
        let answer = answers.iter().find(|(parts, whole)| {
            let hyphenated = tokens.len() - i >= parts.len()
                && parts.iter().zip(&tokens[i..]).enumerate().all(|(k, (part, token))| *part == as_answer(&token.text) && (k == 0 || token.hyphened));
            hyphenated || *whole == as_answer(&tokens[i].text)
        });
        if let Some((parts, whole)) = answer {
            count += 1;
            i += if *whole == as_answer(&tokens[i].text) { 1 } else { parts.len() };
            continue;
        }
        let token = tokens[i].text.as_str();
        i += 1;
        let all_han = token.chars().all(han);
        if is_filler(&normalize(token), if all_han { &han_fillers } else { &fillers }, all_han) {
            continue;
        }
        count += match token.chars().filter(|&c| unspaced(c)).count() {
            0 => 1,
            characters => characters,
        };
    }
    count
}

/// One token of a text, and whether a lone hyphen (or an en dash, "uh–huh")
/// joins it to the one before ("uh-huh": "huh" is), which is what makes the parts of an answer
/// one ("Uh, uh." and "Uh. Huh?" are hesitations, review round 4 P3).
struct Token {
    text: String,
    hyphened: bool,
}

/// The text's tokens: runs of letters and digits, an apostrophe between two
/// letters kept inside ("don't" is one word). Everything else (spaces,
/// punctuation, symbols, "♪") separates.
fn tokens(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    // What separates the token being read from the one before.
    let mut between = String::new();
    let mut hyphened = false;
    for (i, &c) in chars.iter().enumerate() {
        let inner_apostrophe = matches!(c, '\'' | '\u{2019}')
            && i > 0
            && chars[i - 1].is_alphabetic()
            && chars.get(i + 1).is_some_and(|n| n.is_alphabetic());
        if c.is_alphanumeric() || inner_apostrophe {
            if current.is_empty() {
                hyphened = !out.is_empty() && matches!(between.as_str(), "-" | "\u{2010}" | "\u{2011}" | "\u{2013}");
                between.clear();
            }
            current.push(c);
        } else {
            if !current.is_empty() {
                out.push(Token { text: std::mem::take(&mut current), hyphened });
            }
            between.push(c);
        }
    }
    if !current.is_empty() {
        out.push(Token { text: current, hyphened });
    }
    out
}

/// A token as written, for answers: NFKC, lowercase, katakana as hiragana
/// (small kana stay small: "ええ" is yes, "えぇ？" a gasp).
fn as_written(token: &str) -> String {
    token
        .nfkc()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            // Katakana ァ..ヶ to hiragana ぁ..ゖ.
            '\u{30A1}'..='\u{30F6}' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
            _ => c,
        })
        .collect()
}

/// A token or an answer's part as compared for [`ANSWERS`]: [`as_written`],
/// and in Latin or Cyrillic a held letter once ("hmmm" is "hm", "угуу" is
/// "угу"; "mmhmm" and "mhm" then read alike, both answers). Kana stay as
/// written.
fn as_answer(token: &str) -> String {
    let mut chars: Vec<char> = as_written(token).chars().collect();
    let alphabetic = chars.iter().all(|&c| c.is_ascii_alphabetic() || matches!(c, '\u{00C0}'..='\u{024F}' | '\u{0400}'..='\u{04FF}'));
    if alphabetic {
        chars.dedup();
    }
    chars.into_iter().collect()
}

/// A token as a sound: [`as_written`], small kana as full, without
/// long-vowel marks, tildes or small tsu.
fn light(token: &str) -> String {
    as_written(token)
        .chars()
        .map(|c| match c {
            'ぁ' => 'あ',
            'ぃ' => 'い',
            'ぅ' => 'う',
            'ぇ' => 'え',
            'ぉ' => 'お',
            _ => c,
        })
        .filter(|c| !matches!(c, 'ー' | 'ｰ' | '〜' | '～' | '~' | 'っ'))
        .collect()
}

/// A token or a listed filler as compared: [`light`], and a held character
/// once ("hmmm" is "hm", "ああ" is "あ").
fn normalize(token: &str) -> String {
    let mut chars: Vec<char> = light(token).chars().collect();
    chars.dedup();
    chars.into_iter().collect()
}

/// Whether a normalized token is a filler: one of `fillers`, once or over
/// again ("haha", "うんうん"); when `mixed` (a token all in Han), also
/// several different ones back to back ("啊哈"). Nothing left once
/// normalized ("ーー", "っ": marks of length and breath alone) is one too.
fn is_filler(token: &str, fillers: &[String], mixed: bool) -> bool {
    if token.is_empty() {
        return true;
    }
    if !mixed {
        return fillers.iter().any(|f| !f.is_empty() && token.len() % f.len() == 0 && token.as_bytes().chunks(f.len()).all(|c| c == f.as_bytes()));
    }
    // reach[i]: the first i bytes are fillers back to back.
    let mut reach = vec![false; token.len() + 1];
    reach[0] = true;
    for i in 0..token.len() {
        if !reach[i] || !token.is_char_boundary(i) {
            continue;
        }
        for filler in fillers {
            if !filler.is_empty() && token[i..].starts_with(filler.as_str()) {
                reach[i + filler.len()] = true;
            }
        }
    }
    reach[token.len()]
}

/// A Han character (CJK ideographs, their extension A and compatibility
/// block).
fn han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

/// A character of a script written without spaces between words, counted
/// one unit each: kana and Han (halfwidth katakana reads as full after
/// NFKC).
fn unspaced(c: char) -> bool {
    han(c) || matches!(c, '\u{3040}'..='\u{30FF}')
}
