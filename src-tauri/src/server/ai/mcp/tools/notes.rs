//! Tools on Notes (knowledge, lessons, questions, notes): list, add, update, delete (proposed).

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{assistant, panel};

use super::inbox::own_item;
use super::tasks::written;
use crate::server::ai::mcp::answer::{each, result};
use crate::server::ai::mcp::Conduit;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NoteListArgs {
    /// knowledge, lesson, question or note; left out: every kind.
    kind: Option<String>,
    /// A question's open, answered or withdrawn (taken back by the assistant).
    status: Option<String>,
    /// Only this topic's.
    topic: Option<String>,
    /// Words to find in the title, text or answer.
    q: Option<String>,
    /// newest (default), oldest, changed (last changed first) or title.
    sort: Option<String>,
    /// At most this many. Default 50, at most 200.
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NoteAddOne {
    /// knowledge (how something works, where it is), lesson (a mistake and the rule it became) or note (a record the user asked for, a decision). Default note.
    kind: Option<String>,
    /// One line: what is noted.
    title: String,
    /// More: the context, what is known so far.
    body: Option<String>,
    /// A topic's name; a new name makes the topic. Left out: the topic this session is on.
    topic: Option<String>,
    /// true: add even though one like it is there (a different thing).
    new: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NoteAddArgs {
    /// knowledge, lesson or note (see each of `notes`). Default note.
    kind: Option<String>,
    /// One line (one note; leave out when you give `notes`).
    title: Option<String>,
    /// More: the context, what is known.
    body: Option<String>,
    /// A topic's name; a new name makes the topic. Left out: the topic this session is on.
    topic: Option<String>,
    /// true: add even though one like it is there (a different thing).
    new: Option<bool>,
    /// Several at once (up to 50), each with the fields above.
    notes: Option<Vec<NoteAddOne>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NoteUpdateArgs {
    /// The note: N12 or its id.
    id: String,
    /// Any of title, body (the whole text, replaced), kind (knowledge, lesson, question, note: making it knowledge or a lesson waits for the user's yes), topic, answer (answers the question; "" opens it again: an answer the user wrote is kept as a draft, yours is emptied), status (open, answered). Left out: kept.
    change: Option<Value>,
    /// Change one part of its text instead of sending it whole: the section under this `## heading` (`Decisions`, or `## Decisions` for that level), with `text` or `append`.
    section: Option<String>,
    /// Which of several sections with the same heading (1 for the first).
    nth: Option<usize>,
    /// The section's new text: replaces what is under its heading down to its first sub-heading (the heading and its sub-sections stay).
    text: Option<String>,
    /// Added at the end of the section's own text (before its first sub-heading), or of the whole text when no section is named.
    append: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NoteDeleteOne {
    /// The note: N12 or its id.
    id: String,
    /// Why it should go: duplicate (it says what `of` says), stale (it no longer holds), merged (what it held is in `of` now) or answered (a question answered or no longer asked).
    reason: String,
    /// For duplicate and merged: the note that stays (N3).
    of: Option<String>,
    /// More, in a line (optional): what makes it stale, where the answer went.
    why: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NoteDeleteArgs {
    /// The notes to delete (1 to 50), each with its reason: one proposal the user approves in one go.
    notes: Vec<NoteDeleteOne>,
}

/// A note as note_list gives it: what it is, a field only when it says something.
fn note_line(n: &panel::notes::Note) -> Value {
    let mut v = json!({ "ref": n.short, "kind": n.kind, "title": n.title });
    let o = v.as_object_mut().expect("an object");
    if !n.status.is_empty() {
        o.insert("status".into(), json!(n.status));
    }
    if let Some(t) = &n.topic {
        o.insert("topic".into(), json!(t));
    }
    // its first line, when the title does not say it all (get N12 reads it whole)
    let first: String = [&n.answer, &n.body]
        .iter()
        .find_map(|t| t.lines().find(|l| !l.trim().is_empty()))
        .unwrap_or("")
        .chars()
        .take(140)
        .collect();
    if !first.trim().is_empty() {
        o.insert(
            if n.answer.trim().is_empty() {
                "summary"
            } else {
                "answer"
            }
            .into(),
            json!(first),
        );
    }
    v
}

/// A note whole, as `get N12` gives it: like a task's (see `task_whole`), no id beside its
/// number and a field only when it says something. `asked` says the question was asked of the
/// user (not one kept open to find out), answered or not; `status` says where it stands.
pub(super) fn note_whole(n: &panel::notes::Note) -> Value {
    let mut v = json!(n);
    if let Some(o) = v.as_object_mut() {
        for k in ["id", "inboxId", "hidden", "asked"] {
            o.remove(k);
        }
        if n.inbox_id.is_some() {
            o.insert("asked".into(), json!(true));
        }
        if n.recurrences <= 1 {
            o.remove("recurrences");
        }
        o.retain(|_, x| !(x.is_null() || x.as_str().is_some_and(str::is_empty)));
    }
    v
}

/// What a proposal of knowledge or lessons tells the assistant to do: say so in the chat, in
/// words that read right ("new knowledge", "a new lesson", "new lessons").
fn waits_status(kinds: &[&str]) -> String {
    let n = |k: &str| kinds.iter().filter(|x| **x == k).count();
    let mut what = vec![];
    if n("knowledge") > 0 {
        what.push("new knowledge".to_string());
    }
    match n("lesson") {
        0 => {}
        1 => what.push("a new lesson".into()),
        _ => what.push("new lessons".into()),
    }
    if what.is_empty() {
        what.push("something new".into());
    }
    let waits = if kinds.len() == 1 { "waits" } else { "wait" };
    format!(
        "{waits} in the user's inbox for their yes; tell them in the chat there is {} to keep",
        what.join(" and ")
    )
}

/// One note added, as note_add answers it.
fn add_note(a: NoteAddOne) -> Result<Value, String> {
    let kind = a.kind.unwrap_or_else(|| "note".into());
    if kind == "question" {
        return Err("a question is asked with `ask`".into());
    }
    // no topic: the topic this session is on
    let topic = a
        .topic
        .or_else(|| super::tasks::picked_session().and_then(|s| panel::sessions::picked(&s).1));
    let ch = panel::notes::Change {
        kind: Some(kind.clone()),
        title: Some(a.title.clone()),
        body: a.body,
        topic,
        ..Default::default()
    };
    match panel::notes::create_as(&ch, &panel::current(), a.new.unwrap_or(false))? {
        panel::notes::Outcome::Done(n) => {
            assistant::record(&format!("Kept {} {}", n.kind, n.title));
            Ok(json!({ "note": note_line(&n) }))
        }
        panel::notes::Outcome::Proposed { inbox_id } => {
            assistant::record(&format!("Proposed {kind}: {}", a.title));
            Ok(
                json!({ "proposed": inbox_id, "kind": kind, "status": waits_status(&[kind.as_str()]) }),
            )
        }
    }
}

#[tool_router(router = notes_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Notes, by kind: knowledge, lessons, questions (open ones first) and notes; by topic, by words (Chinese, Japanese and Korean found anywhere in the text); newest first unless `sort` says. With `q`, `near` holds those close in meaning though without the words (when the user has that on): ask in a plain sentence, and again in parts when it takes several notes. get N12 reads one whole. Not given every session: read them when the work calls for it."
    )]
    async fn note_list(
        &self,
        Parameters(a): Parameters<NoteListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let f = panel::notes::Filter {
            kind: a.kind.unwrap_or_default(),
            status: a.status.unwrap_or_default(),
            topic: a.topic.unwrap_or_default(),
            q: a.q.unwrap_or_default(),
            sort: a.sort.unwrap_or_default(),
            limit: Some(a.limit.unwrap_or(50).min(200)),
            for_assistant: true,
        };
        result(match panel::notes::list(&f) {
            Err(e) => Err(e),
            Ok(ns) => {
                let mut v = json!({ "notes": ns.iter().map(note_line).collect::<Vec<_>>() });
                let there: std::collections::HashSet<String> =
                    ns.into_iter().map(|n| n.id).collect();
                // enough to choose from; each costs the assistant's context
                let most = f.limit.unwrap_or(6).min(6);
                let near = tokio::task::spawn_blocking(move || panel::meaning::near(&f, most))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                match near {
                    Ok(near) => {
                        let near: Vec<Value> = near
                            .iter()
                            .filter(|n| !there.contains(&n.note.id))
                            .map(|n| {
                                let mut l = note_line(&n.note);
                                let o = l.as_object_mut().expect("an object");
                                o.remove("summary");
                                o.remove("answer");
                                o.insert("passage".into(), json!(n.passage));
                                l
                            })
                            .collect();
                        if !near.is_empty() {
                            v["near"] = json!(near);
                        }
                    }
                    // those with the words are still an answer
                    Err(e) => eprintln!("ai panel: a search by meaning failed ({e})"),
                }
                Ok(v)
            }
        })
    }

    #[tool(
        description = "Keep what is worth keeping: knowledge you learned (how a system works, where something is), a lesson (a mistake and the rule it became), or a note the user asked for; several at once with `notes`. Knowledge and lessons wait in the inbox for the user's yes: tell them in the chat. One like a note there is refused with its number (change that one); a lesson learned again is counted. A question is asked with `ask`. Never a secret."
    )]
    async fn note_add(
        &self,
        Parameters(a): Parameters<NoteAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(many) = a.notes {
            if a.title.is_some() {
                return result(Err(
                    "give either one note's fields or `notes`, not both".into()
                ));
            }
            // what waits is said once for the lot, not with each item
            return result(each(many, add_note).map(|mut v| {
                let mut kinds: Vec<String> = vec![];
                for it in v["items"].as_array_mut().into_iter().flatten() {
                    if let Some(o) = it.as_object_mut() {
                        if o.remove("status").is_some() {
                            kinds.push(
                                o.get("kind")
                                    .and_then(Value::as_str)
                                    .unwrap_or("knowledge")
                                    .to_string(),
                            );
                            o.remove("kind");
                        }
                    }
                }
                if !kinds.is_empty() {
                    let k: Vec<&str> = kinds.iter().map(String::as_str).collect();
                    v["status"] = json!(waits_status(&k));
                }
                v
            }));
        }
        let Some(title) = a.title else {
            return result(Err("give the note's title (or `notes` for several)".into()));
        };
        result(
            add_note(NoteAddOne {
                kind: a.kind,
                title,
                body: a.body,
                topic: a.topic,
                new: a.new,
            })
            .map(|mut v| {
                // the kind is for a batch's one status; here the status says it
                if let Some(o) = v.as_object_mut() {
                    o.remove("kind");
                }
                v
            }),
        )
    }

    #[tool(
        description = "Change a note (N12 or its id), or what you proposed while it waits (its inbox id); answer a question with `answer` (it is then answered; \"\" opens it again: the user's answer is kept as a draft, yours is emptied). A long text is changed a part at a time: `section` (its ## heading) with `text` (replaced) or `append`, or `append` alone (added at the end), never resent whole. A change to knowledge or a lesson, or making a note one, waits for the user's yes."
    )]
    async fn note_update(
        &self,
        Parameters(a): Parameters<NoteUpdateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let change = a.change.unwrap_or_else(|| json!({}));
        let mut keys = written(&change);
        let ch: panel::notes::Change = match serde_json::from_value(change) {
            Ok(c) => c,
            Err(e) => return result(Err(format!("the change could not be read: {e}"))),
        };
        let edit = (a.section.is_some() || a.text.is_some() || a.append.is_some()).then(|| {
            panel::sections::Edit {
                section: a.section.clone().filter(|s| !s.trim().is_empty()),
                nth: a.nth,
                replace: a.text.clone(),
                append: a.append.clone(),
            }
        });
        if edit.is_none() && keys.is_empty() {
            return result(Err(
                "give the change, or a part of the text (section with text or append, or append)"
                    .into(),
            ));
        }
        if let Some(e) = &edit {
            keys.push(match &e.section {
                Some(s) => format!("section {}", s.trim()),
                None => "body (appended)".into(),
            });
        }
        let me = panel::current();
        // what it proposed, still waiting: changed where it waits
        if own_item(&a.id, &me).is_ok() {
            if edit.is_some() {
                return result(Err(
                    "what waits in the inbox is changed whole: give `change` with its body".into(),
                ));
            }
            match panel::notes::amend_proposal(&a.id, &ch, &me) {
                Ok(Some(id)) => {
                    return result(Ok(
                        json!({ "proposal": id, "status": "changed; it still waits for the user" }),
                    ))
                }
                Ok(None) => {}
                Err(e) => return result(Err(e)),
            }
        }
        result(panel::notes::update_with(&a.id, &ch, edit.as_ref(), &me).map(|o| match o {
            panel::notes::Outcome::Done(n) => {
                assistant::record(&format!("Changed the note {}", n.title));
                let mut line = note_line(&n);
                line.as_object_mut().expect("an object").remove("answer");
                json!({ "note": line, "saved": keys })
            }
            panel::notes::Outcome::Proposed { inbox_id } => {
                assistant::record("Proposed a change to a note");
                json!({ "proposed": inbox_id, "status": "waits in the user's inbox; the note is unchanged until they approve" })
            }
        }))
    }

    #[tool(
        description = "Ask the user to delete notes that pile up: several at once (`notes`), each with its reason: duplicate or merged (with `of`, the note that stays), stale, or answered (a question). One proposal in the inbox, approved in one go; what goes is kept in the recycle bin for 30 days. Notes are never deleted any other way."
    )]
    async fn note_delete(
        &self,
        Parameters(a): Parameters<NoteDeleteArgs>,
    ) -> Result<CallToolResult, McpError> {
        let asks: Vec<panel::notes::DeleteAsk> = a
            .notes
            .into_iter()
            .map(|n| panel::notes::DeleteAsk {
                id: n.id,
                reason: n.reason,
                of: n.of,
                why: n.why,
            })
            .collect();
        let n = asks.len();
        result(
            panel::notes::propose_delete(&asks, &panel::current()).map(|id| {
                assistant::record(&format!(
                    "Proposed deleting {n} note{}",
                    if n == 1 { "" } else { "s" }
                ));
                json!({ "proposed": id, "status": "waits in the user's inbox; the notes stay until they approve, then go to the recycle bin (restorable for 30 days)" })
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_note_read_whole_is_lean_and_an_answered_question_still_says_it_was_asked() {
        // Arrange: a question asked of the user, answered (its inbox item no longer waits)
        let n = super::panel::notes::Note {
            id: "6f1c-uuid".into(),
            short: "N3".into(),
            kind: "question".into(),
            title: "Which region?".into(),
            body: String::new(),
            answer: "ap-southeast-1".into(),
            status: "answered".into(),
            answered_at: Some("2026-12-11T00:00:00Z".into()),
            answered_by: Some("you".into()),
            topic: None,
            inbox_id: Some("inbox-uuid".into()),
            asked: false,
            recurrences: 1,
            stale: None,
            hidden: false,
            created_by: "assistant".into(),
            created_at: "2026-12-10T00:00:00Z".into(),
            updated_at: "2026-12-11T00:00:00Z".into(),
        };
        // Act
        let v = super::note_whole(&n);
        // Assert
        let o = v.as_object().unwrap();
        for gone in [
            "id",
            "inboxId",
            "hidden",
            "recurrences",
            "body",
            "topic",
            "stale",
        ] {
            assert!(!o.contains_key(gone), "{gone} in {v}");
        }
        assert_eq!(v["ref"], "N3");
        assert_eq!(v["asked"], true, "asked of the user, answered or not");
        assert_eq!(v["status"], "answered");
        let open = super::note_whole(&super::panel::notes::Note {
            inbox_id: None,
            ..n
        });
        assert!(
            open.get("asked").is_none(),
            "one kept open to find out was not asked"
        );
    }

    #[test]
    fn what_waits_for_a_yes_is_said_in_words_that_read_right() {
        assert_eq!(
            super::waits_status(&["lesson"]),
            "waits in the user's inbox for their yes; tell them in the chat there is a new lesson to keep"
        );
        assert!(super::waits_status(&["knowledge"]).ends_with("there is new knowledge to keep"));
        let many = super::waits_status(&["knowledge", "lesson", "lesson"]);
        assert!(many.starts_with("wait in"), "{many}");
        assert!(
            many.ends_with("new knowledge and new lessons to keep"),
            "{many}"
        );
    }
}
