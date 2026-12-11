//! Whether two titles say the same thing, so the assistant changes the task or memory that is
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

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF)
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

#[cfg(test)]
mod tests {
    use super::alike;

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
}
