//! A Markdown text's sections, by their `#` headings: read one, list them, replace one or add to
//! it, so an assistant changes a long note (or reads it) a part at a time instead of sending the
//! whole text back and forth. Headings inside fenced code blocks are text; underlined (setext)
//! headings are not sections.

/// One section: its heading line and what follows until the next heading of its level or above
/// (its sub-sections with it). Its own text is what comes before its first sub-section: what an
/// edit replaces or adds to, so a `### Why` under `## Decisions` stays as it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    /// 1 for `#`, 2 for `##`…
    pub level: usize,
    /// The heading's words, as written (without the #s)
    pub heading: String,
    /// Byte offsets: the heading line's start, its body's start (after the heading line), the
    /// section's end (the next heading of its level or above, or the end of the text), and its
    /// own text's end (the next heading of any level: its first sub-section, else `end`)
    pub start: usize,
    pub body: usize,
    pub end: usize,
    pub own_end: usize,
    /// 1-based line of the heading, to tell duplicates apart in what the assistant is told
    pub line: usize,
}

/// An ATX heading (`## Words`, up to three spaces before it, a closing run of #s dropped): its
/// level and words.
fn heading(line: &str) -> Option<(usize, String)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let l = &line[indent..];
    let level = l.len() - l.trim_start_matches('#').len();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &l[level..];
    // `#tag` is no heading: the #s are followed by a space, or end the line
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let words = rest.trim();
    // a closing sequence (`## Words ##`) is not part of the words
    let words = match words.trim_end_matches('#') {
        w if w.len() < words.len() && (w.is_empty() || w.ends_with([' ', '\t'])) => w.trim_end(),
        _ => words,
    };
    Some((level, words.to_string()))
}

/// Whether `line` opens or closes a fenced code block (``` or ~~~).
fn fence(line: &str) -> bool {
    let l = line.trim_start();
    l.starts_with("```") || l.starts_with("~~~")
}

/// The text's sections, in order.
pub fn sections(text: &str) -> Vec<Section> {
    let mut found: Vec<Section> = vec![];
    let mut in_code = false;
    let mut at = 0;
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        let line = raw.trim_end_matches(['\n', '\r']);
        if fence(line) {
            in_code = !in_code;
        } else if !in_code {
            if let Some((level, words)) = heading(line) {
                found.push(Section {
                    level,
                    heading: words,
                    start: at,
                    body: at + raw.len(),
                    end: text.len(),
                    own_end: text.len(),
                    line: i + 1,
                });
            }
        }
        at += raw.len();
    }
    // each ends where the next of its level or above starts; its own text, where the next
    // heading of any level does
    for i in 0..found.len() {
        let level = found[i].level;
        if let Some(next) = found[i + 1..].iter().find(|s| s.level <= level) {
            found[i].end = next.start;
        }
        found[i].own_end = found.get(i + 1).map_or(text.len(), |n| n.start);
    }
    found
}

/// Words compared as the assistant may write them: any case, spaces run together.
fn same_words(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    norm(a) == norm(b)
}

/// The headings as they are written (`## Words`), for an outline or for what to choose from.
pub fn outline(text: &str) -> Vec<String> {
    sections(text)
        .iter()
        .map(|s| format!("{} {}", "#".repeat(s.level), s.heading))
        .collect()
}

/// The section `wanted` names (`Decisions`, or `## Decisions` to hold it to that level), the
/// `nth` of that name when there are several (1 for the first). Missing or ambiguous: why, with
/// what there is to choose from.
pub fn find(text: &str, wanted: &str, nth: Option<usize>) -> Result<Section, String> {
    let w = wanted.trim();
    let level = w.len() - w.trim_start_matches('#').len();
    let words = w.trim_start_matches('#').trim();
    if words.is_empty() {
        return Err("name the section by its heading's words (Decisions, or ## Decisions)".into());
    }
    let all = sections(text);
    let hits: Vec<&Section> = all
        .iter()
        .filter(|s| (level == 0 || s.level == level) && same_words(&s.heading, words))
        .collect();
    let named = |list: &[String]| {
        if list.is_empty() {
            "it has no headings".to_string()
        } else {
            format!("its headings: {}", list.join(", "))
        }
    };
    match (hits.len(), nth) {
        (0, _) => Err(format!(
            "there is no section headed \"{words}\"; {}",
            named(&outline(text))
        )),
        (1, None) | (1, Some(1)) => Ok(hits[0].clone()),
        (n, None) => Err(format!(
            "{n} sections are headed \"{words}\" (lines {}): give nth (1 for the first)",
            hits.iter()
                .map(|s| s.line.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        (n, Some(k)) if k == 0 || k > n => Err(format!(
            "nth is 1 to {n}: {n} section{} headed \"{words}\"",
            if n == 1 { " is" } else { "s are" }
        )),
        (_, Some(k)) => Ok(hits[k - 1].clone()),
    }
}

/// What is under a section's heading, its sub-sections included, trimmed: what reading it gives.
pub fn body<'a>(text: &'a str, s: &Section) -> &'a str {
    text[s.body..s.end].trim_matches(['\n', '\r'])
}

/// A section's own text, before its first sub-section, trimmed: what an edit changes.
fn own<'a>(text: &'a str, s: &Section) -> &'a str {
    text[s.body..s.own_end].trim_matches(['\n', '\r'])
}

/// `body` set between `before` and `after`, a blank line before what follows; at the end, the
/// text's own last newline kept when it had one (`newline`).
fn spliced(before: &str, body: &str, after: &str, newline: bool) -> String {
    let body = body.trim_matches(['\n', '\r']);
    let mut out = String::with_capacity(before.len() + body.len() + after.len() + 2);
    out.push_str(before);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(body);
    if after.is_empty() {
        if newline && !out.ends_with('\n') {
            out.push('\n');
        }
    } else {
        out.push_str("\n\n");
        out.push_str(after);
    }
    out
}

/// How a text is changed a part at a time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Edit {
    /// The section, by its heading (see [`find`]); none: the whole text (append only)
    pub section: Option<String>,
    pub nth: Option<usize>,
    /// What goes under the heading in place of its own text (the heading and its sub-sections
    /// stay)
    pub replace: Option<String>,
    /// What is added at the end of the section's own text, before its first sub-section (or at
    /// the end of the whole text)
    pub append: Option<String>,
}

impl Edit {
    /// What it says wrong, if anything: a section needs a replacement or an addition, a
    /// replacement needs its section, and not both at once.
    pub fn problem(&self) -> Option<&'static str> {
        match (&self.section, &self.replace, &self.append) {
            (_, Some(_), Some(_)) => {
                Some("give `text` (to replace the section) or `append`, not both")
            }
            (None, Some(_), None) => Some("`text` replaces a section: name it with `section`"),
            (Some(_), None, None) => {
                Some("with `section`, give `text` (its new text) or `append` (added at its end)")
            }
            (None, None, None) => None,
            _ => None,
        }
    }

    /// `text` with this edit made.
    pub fn apply(&self, text: &str) -> Result<String, String> {
        if let Some(p) = self.problem() {
            return Err(p.into());
        }
        let add = |base: &str, extra: &str| {
            let extra = extra.trim_matches(['\n', '\r']);
            let base = base.trim_end_matches(['\n', '\r']);
            if base.is_empty() {
                extra.to_string()
            } else {
                format!("{base}\n\n{extra}")
            }
        };
        match (&self.section, &self.replace, &self.append) {
            (None, None, Some(extra)) => {
                let mut out = add(text, extra);
                if text.ends_with('\n') {
                    out.push('\n');
                }
                Ok(out)
            }
            (Some(name), new, extra) => {
                let s = find(text, name, self.nth)?;
                let current = own(text, &s);
                let new_body = match (new, extra) {
                    (Some(n), _) => n.clone(),
                    (None, Some(e)) => add(current, e),
                    _ => unreachable!("checked by problem()"),
                };
                Ok(spliced(
                    &text[..s.body],
                    &new_body,
                    &text[s.own_end..],
                    text.ends_with('\n'),
                ))
            }
            _ => Ok(text.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "Intro line.\n\n## Overview\nWhat it is.\n\n## Decisions\nRetries: 5.\n\n### Why\nLoad.\n\n## Open points\n- none\n";

    #[test]
    fn a_section_reaches_the_next_heading_of_its_level_and_keeps_its_sub_sections() {
        let s = find(NOTE, "Decisions", None).unwrap();
        assert_eq!(body(NOTE, &s), "Retries: 5.\n\n### Why\nLoad.");
        let why = find(NOTE, "### why", None).unwrap();
        assert_eq!(body(NOTE, &why), "Load.");
        assert_eq!(
            outline(NOTE),
            vec!["## Overview", "## Decisions", "### Why", "## Open points"]
        );
    }

    #[test]
    fn replacing_a_section_keeps_its_heading_and_everything_around_it() {
        let e = Edit {
            section: Some("## decisions".into()),
            replace: Some("Retries: 3.\n".into()),
            ..Default::default()
        };
        assert_eq!(
            e.apply(NOTE).unwrap(),
            "Intro line.\n\n## Overview\nWhat it is.\n\n## Decisions\nRetries: 3.\n\n### Why\nLoad.\n\n## Open points\n- none\n"
        );
        // the last section, the text's last newline kept
        let last = Edit {
            section: Some("Open points".into()),
            replace: Some("- one".into()),
            ..Default::default()
        };
        assert!(last
            .apply(NOTE)
            .unwrap()
            .ends_with("## Open points\n- one\n"));
        // emptied: the heading stays
        let empty = Edit {
            section: Some("Overview".into()),
            replace: Some(String::new()),
            ..Default::default()
        };
        assert!(empty
            .apply(NOTE)
            .unwrap()
            .contains("## Overview\n\n\n## Decisions"));
    }

    #[test]
    fn appending_goes_to_the_end_of_the_section_or_of_the_text() {
        let e = Edit {
            section: Some("Overview".into()),
            append: Some("More.".into()),
            ..Default::default()
        };
        assert!(e
            .apply(NOTE)
            .unwrap()
            .contains("## Overview\nWhat it is.\n\nMore.\n\n## Decisions"));
        let whole = Edit {
            append: Some("## Later\nA new part.".into()),
            ..Default::default()
        };
        assert!(whole
            .apply(NOTE)
            .unwrap()
            .ends_with("- none\n\n## Later\nA new part.\n"));
        // to an empty text: just what is added
        assert_eq!(whole.apply("").unwrap(), "## Later\nA new part.");
    }

    #[test]
    fn an_edit_changes_the_section_s_own_text_and_leaves_its_sub_sections() {
        // replaced: the ### Why under it stays, whole
        let r = Edit {
            section: Some("Decisions".into()),
            replace: Some("Retries: 3.".into()),
            ..Default::default()
        };
        let after = r.apply(NOTE).unwrap();
        assert!(
            after.contains("## Decisions\nRetries: 3.\n\n### Why\nLoad.\n\n## Open points"),
            "{after}"
        );
        // added to: after its own text, before the sub-section (not inside ### Why)
        let a = Edit {
            section: Some("Decisions".into()),
            append: Some("Timeout: 2 s.".into()),
            ..Default::default()
        };
        let after = a.apply(NOTE).unwrap();
        assert!(
            after.contains(
                "## Decisions\nRetries: 5.\n\nTimeout: 2 s.\n\n### Why\nLoad.\n\n## Open points"
            ),
            "{after}"
        );
        // reading it still gives its sub-sections
        let s = find(&after, "Decisions", None).unwrap();
        assert!(body(&after, &s).ends_with("### Why\nLoad."));
        // deeper levels too, and a section with no text of its own before its first sub-section
        let t = "## Plan\n### Steps\n1. a\n#### Detail\nd\n### Risks\nr\n## End\n";
        let a = Edit {
            section: Some("Plan".into()),
            append: Some("Owner: J.".into()),
            ..Default::default()
        };
        assert_eq!(
            a.apply(t).unwrap(),
            "## Plan\nOwner: J.\n\n### Steps\n1. a\n#### Detail\nd\n### Risks\nr\n## End\n"
        );
        let r = Edit {
            section: Some("Steps".into()),
            replace: Some("1. b".into()),
            ..Default::default()
        };
        assert_eq!(
            r.apply(t).unwrap(),
            "## Plan\n### Steps\n1. b\n\n#### Detail\nd\n### Risks\nr\n## End\n"
        );
        // the sub-section itself is changed by its own heading
        let w = Edit {
            section: Some("### Why".into()),
            replace: Some("Peak load.".into()),
            ..Default::default()
        };
        assert!(w
            .apply(NOTE)
            .unwrap()
            .contains("## Decisions\nRetries: 5.\n\n### Why\nPeak load.\n\n## Open points"));
    }

    #[test]
    fn a_missing_heading_is_refused_with_the_headings_there_are() {
        let e = Edit {
            section: Some("Rollout".into()),
            replace: Some("x".into()),
            ..Default::default()
        };
        let why = e.apply(NOTE).unwrap_err();
        assert!(why.contains("no section headed \"Rollout\""), "{why}");
        assert!(why.contains("## Overview, ## Decisions"), "{why}");
        // held to a level, the same words at another level are not it
        assert!(find(NOTE, "# Decisions", None).is_err());
        let none = find("no headings at all", "X", None).unwrap_err();
        assert!(none.contains("it has no headings"), "{none}");
    }

    #[test]
    fn duplicate_headings_are_told_apart_by_nth() {
        let t = "## Run\nfirst\n\n## Notes\nx\n\n## Run\nsecond\n";
        let why = find(t, "run", None).unwrap_err();
        assert!(
            why.contains("2 sections are headed \"run\" (lines 1, 7)"),
            "{why}"
        );
        let e = Edit {
            section: Some("Run".into()),
            nth: Some(2),
            replace: Some("changed".into()),
            ..Default::default()
        };
        assert_eq!(
            e.apply(t).unwrap(),
            "## Run\nfirst\n\n## Notes\nx\n\n## Run\nchanged\n"
        );
        assert!(find(t, "Run", Some(3))
            .unwrap_err()
            .contains("nth is 1 to 2"));
        assert!(find(t, "Run", Some(0)).is_err());
        assert_eq!(find(t, "Notes", Some(1)).unwrap().line, 4);
    }

    #[test]
    fn cjk_headings_and_text_are_cut_on_their_characters() {
        let t = "## 背景\n支付回调会重试三次。\n\n## 决定\n重试：五次。\n\n## 待办\n- 无\n";
        let e = Edit {
            section: Some("决定".into()),
            replace: Some("重试：三次。".into()),
            ..Default::default()
        };
        assert_eq!(
            e.apply(t).unwrap(),
            "## 背景\n支付回调会重试三次。\n\n## 决定\n重试：三次。\n\n## 待办\n- 无\n"
        );
        let a = Edit {
            section: Some("## 背景".into()),
            append: Some("日志在 SLS。".into()),
            ..Default::default()
        };
        assert!(a
            .apply(t)
            .unwrap()
            .contains("重试三次。\n\n日志在 SLS。\n\n## 决定"));
        // full-width spaces and mixed scripts compare as written
        assert!(find("## 发布　计划\nx", "发布 计划", None).is_ok());
    }

    #[test]
    fn headings_in_code_blocks_and_tags_are_not_sections() {
        let t = "## Real\n```\n## not a heading\n```\n#tag line\n\n## Next\ny\n";
        assert_eq!(outline(t), vec!["## Real", "## Next"]);
        let s = find(t, "Real", None).unwrap();
        assert_eq!(body(t, &s), "```\n## not a heading\n```\n#tag line");
        // a closing run of #s is no part of the words; CRLF lines work too
        assert_eq!(outline("## Done ##\r\nx\r\n"), vec!["## Done"]);
    }

    #[test]
    fn what_an_edit_needs_is_said() {
        let bad = [
            Edit {
                section: Some("A".into()),
                ..Default::default()
            },
            Edit {
                replace: Some("x".into()),
                ..Default::default()
            },
            Edit {
                section: Some("A".into()),
                replace: Some("x".into()),
                append: Some("y".into()),
                ..Default::default()
            },
        ];
        for e in bad {
            assert!(e.problem().is_some(), "{e:?}");
        }
        assert_eq!(
            find("## A\n", "  ", None).unwrap_err(),
            "name the section by its heading's words (Decisions, or ## Decisions)"
        );
    }
}
