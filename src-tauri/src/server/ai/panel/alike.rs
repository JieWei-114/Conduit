//! Whether two titles say the same thing, so the assistant changes the task or note that is
//! there rather than adding it again: the lists stay as long as the work, not as long as the
//! sessions.

use std::collections::BTreeSet;

/// The words of a title: Latin letters and digits as words (any case), and each CJK character on
/// its own, since Chinese and Japanese titles have no spaces.
fn words(s: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut word = String::new();
    for ch in s.chars().flat_map(char::to_lowercase) {
        if is_cjk(ch) {
            if !word.is_empty() {
                out.insert(std::mem::take(&mut word));
            }
            out.insert(ch.to_string());
        } else if ch.is_alphanumeric() {
            word.push(ch);
        } else if !word.is_empty() {
            out.insert(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        out.insert(word);
    }
    out
}

/// How many different words `s` has, counted as [`alike`] counts them.
pub fn word_count(s: &str) -> usize {
    words(s).len()
}

/// Whether a character is a letter of Chinese, Japanese or Korean, written without spaces between
/// words: the ideographs (every extension, rare and old characters and names among them, and the
/// compatibility forms), kana (half-width too), Hangul (its jamo too) and Bopomofo. Their
/// punctuation is not: it parts words as a space does.
pub fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x11FF // Hangul jamo
        | 0x2E80..=0x2FDF // CJK and Kangxi radicals
        | 0x3040..=0x30FF // hiragana, katakana
        | 0x3100..=0x312F | 0x31A0..=0x31BF // Bopomofo
        | 0x3130..=0x318F // Hangul compatibility jamo
        | 0x31C0..=0x31FF // strokes, katakana extension
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF // ideographs, extension A
        | 0xA960..=0xA97F | 0xAC00..=0xD7FF // Hangul syllables and jamo extensions
        | 0xF900..=0xFAFF // compatibility ideographs
        | 0xFF66..=0xFFDC // half-width katakana and Hangul
        | 0x20000..=0x3FFFF // ideographs, extension B and on
    )
}

/// Whether `a` and `b` are the same title in other words: the same once case, spaces and
/// punctuation are put aside, or sharing at least four in five of their words.
pub fn alike(a: &str, b: &str) -> bool {
    let (wa, wb) = (words(a), words(b));
    if wa.is_empty() || wb.is_empty() {
        return false;
    }
    if wa == wb {
        return true;
    }
    let shared = wa.intersection(&wb).count();
    let all = wa.union(&wb).count();
    // a title of one or two words is the same only as a whole
    all >= 3 && shared * 5 >= all * 4
}

/// Whether `a` and `b` may say the same: looser than [`alike`], for what is only suggested to the
/// user (to merge, to close as one), never refused: at least two in three of their words shared,
/// so "Retry policy of service 1" and "… of service 2" are named together.
pub fn similar(a: &str, b: &str) -> bool {
    if alike(a, b) {
        return true;
    }
    let (wa, wb) = (words(a), words(b));
    let shared = wa.intersection(&wb).count();
    let all = wa.union(&wb).count();
    all >= 3 && shared * 3 >= all * 2
}

/// Items that may say the same, in groups where every one is like every other (`same`), in the
/// order given, groups of two or more only. Never chained: A like B and B like C put C with A only
/// when C is like A too ("Retry policy of service 1" and "Retry policy of gateway 2" stay apart
/// though each is like "Retry policy of service 2"). Each item joins the first group it is like
/// throughout; one that fits none, but is like an item already in a group, is paired with the
/// first such item, so no pair `same` finds is left out (that item is then in two groups).
pub fn groups<T>(items: &[T], same: impl Fn(&T, &T) -> bool) -> Vec<Vec<&T>> {
    let mut out: Vec<Vec<usize>> = vec![];
    for i in 0..items.len() {
        match out
            .iter_mut()
            .find(|g| g.iter().all(|&j| same(&items[j], &items[i])))
        {
            Some(g) => g.push(i),
            None => out.push(vec![i]),
        }
    }
    // alone in its group, though like an item of another: the two as a pair
    let grouped: Vec<usize> = out
        .iter()
        .filter(|g| g.len() > 1)
        .flatten()
        .copied()
        .collect();
    for g in out.iter_mut().filter(|g| g.len() == 1) {
        let i = g[0];
        if let Some(&j) = grouped.iter().find(|&&j| same(&items[j], &items[i])) {
            g.insert(usize::from(j > i), j);
        }
    }
    out.into_iter()
        .filter(|g| g.len() > 1)
        .map(|g| g.into_iter().map(|i| &items[i]).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{alike, groups, similar};

    #[test]
    fn titles_in_other_words_are_alike_and_different_ones_are_not() {
        assert!(alike(
            "Deploys go through Argo CD",
            "deploys go through argo-cd."
        ));
        assert!(alike(
            "Fix the rollout of promotion-v2",
            "Fix rollout of promotion-v2"
        ));
        assert!(alike("迁移 memory 到中文", "迁移memory到中文"));
        assert!(alike("检查 Inbox 里的 proposal", "检查 Inbox 的 proposal"));
        assert!(!alike("Fix the rollout", "Fix the login"));
        assert!(!alike("UAT", "QAT"));
        assert!(!alike("检查 Inbox", "清空 Inbox"));
        assert!(!alike("", "anything"));
    }

    #[test]
    fn near_identical_titles_are_similar_and_grouped_as_one() {
        assert!(similar(
            "Retry policy of service 1",
            "Retry policy of service 2"
        ));
        assert!(!alike(
            "Retry policy of service 1",
            "Retry policy of service 2"
        ));
        assert!(!similar("Fix the rollout", "Fix the login"));
        let titles: Vec<String> = (1..=20)
            .map(|i| format!("Retry policy of service {i}"))
            .chain(["Read the events first".to_string()])
            .collect();
        let g = groups(&titles, |a, b| similar(a, b));
        assert_eq!(
            g.len(),
            1,
            "twenty near-identical ones are one group, not 190 pairs"
        );
        assert_eq!(g[0].len(), 20);
    }

    // one click merged a whole chain: A like B and B like C made A, B and C one group
    #[test]
    fn groups_never_chain_items_that_are_not_alike() {
        let titles = [
            "Retry policy of service 1",
            "Retry policy of service 2",
            "Retry policy of gateway 2",
            "Read the events first",
            "Read the events first, always",
        ];
        assert!(similar(titles[1], titles[2]) && !similar(titles[0], titles[2]));
        let g = groups(&titles, |a, b| similar(a, b));
        assert_eq!(
            g,
            [
                vec![&titles[0], &titles[1]],
                vec![&titles[1], &titles[2]],
                vec![&titles[3], &titles[4]],
            ],
            "the gateway is paired with service 2 only"
        );
        for group in &g {
            for a in group {
                for b in group {
                    assert!(a == b || similar(a, b), "{a} / {b}");
                }
            }
        }
    }
}
