//! What counts as WORDS in a line the recognizer heard (transcribe.rs): the
//! model is sure of the language of a grunt, a sigh or a laugh, and writes it
//! in whatever language it picked ("嗯。" on an English film), so a region
//! stands in another language than the track's only when it has words in it
//! (Michael 2026-12-08, rule 2: "we know when the model is too sure and we
//! should handle it on our own").
//!
//! [`words`] counts a text's lexical units: what is left after punctuation
//! and the language's fillers are taken out, in the language's own units (a
//! word between spaces or punctuation; one per character in a script
//! written without spaces, kana and Han). The fillers are DATA, below: per
//! language, the non-lexical sounds a recognizer writes as text, hesitations
//! ("uh", "えっと"), backchannels ("mhm", "うん", "嗯", "응"), reactions
//! ("oh", "哇", "헉") and laughter ("ha", "はは"). Lexical answers are words
//! and stay out ("yes", "yeah", "okay", "はい"). A language without a list
//! counts every word it writes.
//!
//! Matching is forgiving of how a sound is spelled out: case, katakana or
//! hiragana, a long-vowel mark or tilde ("あー", "えー〜"), a trailing small
//! tsu ("えっ"), a held letter ("hmmm", "ああ", "嗯嗯") and a filler said
//! twice or more in one token ("うんうん", "haha", "啊哈") all read as the
//! listed filler.

/// Each language's fillers, by the recognizer's language name, as written
/// (they are normalized like the text when read, see [`normalize`]).
const FILLERS: &[(&str, &str)] = &[
    ("English", "uh um er erm hm mm mhm ah oh eh huh ha hah heh hehe aw ow ugh phew whoa wow sh psst tsk hmph argh ahem"),
    ("Japanese", "あ え お う ん うん ううん はあ ふう へえ ほう わあ うわ は ひ ふ へ ほ ひい きゃ ぎゃ えっと えと あの まあ"),
    ("Chinese", "嗯 啊 哦 噢 喔 呃 额 額 唉 哎 欸 诶 誒 嘿 哈 呵 哼 哇 呀 咦 唔 呣 哟 喲 嘻"),
    // Not 唔: in Cantonese it is "not".
    ("Cantonese", "嗯 啊 吖 哦 喔 噢 哎 唉 欸 誒 诶 嘿 哈 呵 哼 哇 嘩 哗 咦 呀"),
    ("Korean", "아 어 에 오 우 음 응 으 흠 헉 와 우와 하 허 흥 휴 에이 아이고 어머"),
    ("Spanish", "eh ah oh ay uf hm mm ja je uy"),
    ("French", "euh ah oh hein bah hum hm pff ouf"),
    ("German", "äh ähm öh hm ah oh ach tja hä"),
    ("Portuguese", "ah oh eh hum hm ahn ai ué"),
    ("Italian", "eh ah oh ehm mah boh uh hm"),
    ("Russian", "э а о м хм ой ах ох эх ага угу ха"),
];

/// How many lexical units `text` holds, heard in `language` (the model's
/// name for it; None or one without a list: no fillers are taken out).
pub fn words(text: &str, language: Option<&str>) -> usize {
    let fillers: Vec<String> = language
        .and_then(|language| FILLERS.iter().find(|(name, _)| name.eq_ignore_ascii_case(language)))
        .map_or_else(Vec::new, |(_, list)| list.split_whitespace().map(normalize).collect());
    tokens(text)
        .into_iter()
        .filter(|token| !is_filler(&normalize(token), &fillers))
        .map(|token| match token.chars().filter(|&c| unspaced(c)).count() {
            0 => 1,
            characters => characters,
        })
        .sum()
}

/// The text's tokens: runs of letters and digits, an apostrophe between two
/// letters kept inside ("don't" is one word). Everything else (spaces,
/// punctuation, symbols, "♪") separates.
fn tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let inner_apostrophe = matches!(c, '\'' | '\u{2019}')
            && i > 0
            && chars[i - 1].is_alphabetic()
            && chars.get(i + 1).is_some_and(|n| n.is_alphabetic());
        if c.is_alphanumeric() || inner_apostrophe {
            current.push(c);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// A token or a listed filler as compared: lowercase, katakana as hiragana,
/// without long-vowel marks or tildes or a trailing small tsu, a held
/// character once ("hmmm" is "hm", "ああ" is "あ").
fn normalize(token: &str) -> String {
    let mut chars: Vec<char> = token
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            // Katakana ァ..ヶ to hiragana ぁ..ゖ.
            '\u{30A1}'..='\u{30F6}' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
            _ => c,
        })
        .filter(|c| !matches!(c, 'ー' | 'ｰ' | '〜' | '～' | '~'))
        .collect();
    while chars.last() == Some(&'っ') {
        chars.pop();
    }
    chars.dedup();
    chars.into_iter().collect()
}

/// Whether a normalized token is one or more of the fillers back to back
/// ("うんうん", "haha", "啊哈").
fn is_filler(token: &str, fillers: &[String]) -> bool {
    if token.is_empty() || fillers.is_empty() {
        return false;
    }
    // reach[i]: the first i bytes are fillers back to back.
    let mut reach = vec![false; token.len() + 1];
    reach[0] = true;
    for i in 0..token.len() {
        if !reach[i] || !token.is_char_boundary(i) {
            continue;
        }
        for filler in fillers {
            if token[i..].starts_with(filler.as_str()) {
                reach[i + filler.len()] = true;
            }
        }
    }
    reach[token.len()]
}

/// A character of a script written without spaces between words, counted
/// one unit each: kana and Han (CJK ideographs, their extension A and
/// compatibility block, halfwidth katakana).
fn unspaced(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF66}'..='\u{FF9F}')
}
