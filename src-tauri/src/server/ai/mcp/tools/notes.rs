//! Tools on Notes (knowledge, lessons, questions, notes): list, add, update.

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
    /// A question's open or answered.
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
    /// A topic's name; a new name makes the topic.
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
    /// A topic's name; a new name makes the topic.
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
    /// Any of title, body, kind (note, question), topic, answer (answers the question; "" opens it again), status (open, answered). Left out: kept.
    change: Value,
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

/// One note added, as note_add answers it.
fn add_note(a: NoteAddOne) -> Result<Value, String> {
    let kind = a.kind.unwrap_or_else(|| "note".into());
    if kind == "question" {
        return Err("a question is asked with `ask`".into());
    }
    let ch = panel::notes::Change {
        kind: Some(kind.clone()),
        title: Some(a.title.clone()),
        body: a.body,
        topic: a.topic,
        ..Default::default()
    };
    match panel::notes::create_as(&ch, &panel::current(), a.new.unwrap_or(false))? {
        panel::notes::Outcome::Done(n) => {
            assistant::record(
                "note_add",
                &format!("Kept {} {}", n.kind, n.title),
                true,
                json!({ "id": n.id }),
            );
            Ok(json!({ "note": note_line(&n) }))
        }
        panel::notes::Outcome::Proposed { inbox_id } => {
            assistant::record(
                "note_add",
                &format!("Proposed {kind}: {}", a.title),
                true,
                json!({ "proposal": inbox_id }),
            );
            Ok(
                json!({ "proposed": inbox_id, "status": format!("waits in the user's inbox for their yes; tell them in the chat there is new {kind} to keep") }),
            )
        }
    }
}

#[tool_router(router = notes_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Notes, by kind: knowledge, lessons, questions (open ones first) and notes; by topic, by words; newest first unless `sort` says. get N12 reads one whole. Not given every session: read them when the work calls for it."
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
        result(
            panel::notes::list(&f)
                .map(|ns| json!({ "notes": ns.iter().map(note_line).collect::<Vec<_>>() })),
        )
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
            return result(each(many, add_note));
        }
        let Some(title) = a.title else {
            return result(Err("give the note's title (or `notes` for several)".into()));
        };
        result(add_note(NoteAddOne {
            kind: a.kind,
            title,
            body: a.body,
            topic: a.topic,
            new: a.new,
        }))
    }

    #[tool(
        description = "Change a note (N12 or its id), or what you proposed while it waits (its inbox id); answer a question with `answer` (it is then answered; \"\" opens it again). A change to knowledge or a lesson waits for the user's yes."
    )]
    async fn note_update(
        &self,
        Parameters(a): Parameters<NoteUpdateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let keys = written(&a.change);
        let ch: panel::notes::Change = match serde_json::from_value(a.change) {
            Ok(c) => c,
            Err(e) => return result(Err(format!("the change could not be read: {e}"))),
        };
        let me = panel::current();
        // what it proposed, still waiting: changed where it waits
        if own_item(&a.id, &me).is_ok() {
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
        result(panel::notes::update(&a.id, &ch, &me).map(|o| match o {
            panel::notes::Outcome::Done(n) => {
                assistant::record("note_update", &format!("Changed the note {}", n.title), true, json!({ "id": n.id, "change": keys }));
                let mut line = note_line(&n);
                line.as_object_mut().expect("an object").remove("answer");
                json!({ "note": line, "saved": keys })
            }
            panel::notes::Outcome::Proposed { inbox_id } => {
                assistant::record("note_update", "Proposed a change to a note", true, json!({ "proposal": inbox_id, "change": keys }));
                json!({ "proposed": inbox_id, "status": "waits in the user's inbox; the note is unchanged until they approve" })
            }
        }))
    }
}
