//! Error rates for the bench: WER over words (English: case and punctuation folded) and CER over
//! characters (Japanese: punctuation and spaces dropped), by Levenshtein distance.

pub fn edit_distance<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, x) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(x != y);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '、' | '。'
                | '，'
                | '．'
                | '！'
                | '？'
                | '「'
                | '」'
                | '『'
                | '』'
                | '・'
                | '…'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '—'
                | '–'
                | '（'
                | '）'
                | '：'
                | '；'
        )
}

/// Words, lower-cased, punctuation removed (apostrophes inside words kept); hyphens and dashes
/// separate words ("twenty-fifth" = "twenty fifth", "it-against" = "it against").
pub fn words(s: &str) -> Vec<String> {
    s.split(|c: char| c.is_whitespace() || matches!(c, '-' | '—' | '–'))
        .map(|w| {
            w.chars()
                .filter(|c| !is_punct(*c) || *c == '\'')
                .flat_map(char::to_lowercase)
                .collect::<String>()
                .trim_matches('\'')
                .to_string()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Characters, punctuation and whitespace removed, ASCII lower-cased.
pub fn chars(s: &str) -> Vec<char> {
    s.chars()
        .filter(|c| !is_punct(*c) && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// (errors, reference length) under the language's unit: characters for Japanese/Chinese, else words.
pub fn errors(reference: &str, hypothesis: &str, language: &str) -> (usize, usize) {
    if matches!(language, "Japanese" | "Chinese" | "Cantonese") {
        let (r, h) = (chars(reference), chars(hypothesis));
        (edit_distance(&r, &h), r.len())
    } else {
        let (r, h) = (words(reference), words(hypothesis));
        (edit_distance(&r, &h), r.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wer_folds_case_and_punctuation() {
        assert_eq!(errors("Hello, world!", "hello world", "English"), (0, 2));
        assert_eq!(errors("a b c", "a x c d", "English"), (2, 3));
        assert_eq!(
            errors(
                "the twenty fifth of June",
                "the twenty-fifth of June",
                "English"
            ),
            (0, 5)
        );
        assert_eq!(
            errors(
                "fight for it-against ANY odds!",
                "fight for it, against any odds.",
                "English"
            ),
            (0, 6)
        );
    }

    #[test]
    fn cer_drops_japanese_punctuation() {
        assert_eq!(
            errors("こんにちは、世界。", "こんにちは世界", "Japanese"),
            (0, 7)
        );
        assert_eq!(errors("天気", "電気", "Japanese"), (1, 2));
    }
}
