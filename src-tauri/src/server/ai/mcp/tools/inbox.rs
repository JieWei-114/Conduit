//! The inbox: questions the assistant asks, withdrawing one, and `read_result`, how anything it
//! prepared, asked or proposed went.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{assistant, mask, panel};

use crate::server::ai::mcp::answer::{body_page, result, WAIT_MAX};
use crate::server::ai::mcp::{stop_waiting, Conduit};
use crate::server::text::counted;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct InboxListArgs {
    /// Words the title holds (all of them, any case).
    q: Option<String>,
    /// At most this many, newest first. Default 50, at most 200.
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct WithdrawArgs {
    /// What to take back, 1 to 200: a question's number (N12, from ask) or the id of a question or proposal that waits (inbox_list gives them).
    ids: Vec<String>,
    /// Why, in a few words, for the user (e.g. "rewritten in Chinese").
    why: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct AskArgs {
    /// One line: what you need to know.
    title: String,
    /// The question in full: what you know, what you need decided.
    question: String,
    /// Choices, if there are some.
    options: Option<Vec<String>>,
    /// The option you recommend, by its place in `options` (0 is the first).
    recommended: Option<usize>,
    /// Whether the user may pick several.
    multiple: Option<bool>,
    /// Whether you are stuck until it is answered: the user is notified.
    blocking: Option<bool>,
    /// The task it is about, if one.
    task: Option<String>,
    /// The topic it belongs to (Notes keeps it there).
    topic: Option<String>,
    /// true: nobody can answer it yet (not the user either): kept in Notes to be found out.
    open: Option<bool>,
    /// true: ask even though an open question like it is there (a different one).
    new: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ReadResultArgs {
    /// What to read: the id a `*_prepare` tool returned, a question's number (N12, from ask), or a proposal's id.
    id: String,
    /// How long to wait for the user to act on it, in seconds; 0 to only look. At most 300 (900 for a question or proposal).
    wait_seconds: Option<u64>,
    /// A long body comes 16 KB at a time: the character to go on from (`bodyNext`).
    from: Option<usize>,
}

/// The longest a wait for the user's answer or decision may take.
const INBOX_WAIT_MAX: u64 = 900;

#[tool_router(router = inbox_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Ask a question; every question is kept in Notes (N12) with its answer. For the user (default): it waits in their inbox, with options and the one you recommend, when they are away, the answer can wait while you go on, or it should be on record (while they talk with you, ask in the chat); blocking notifies them; say in the chat that it waits. `open: true`: one nobody can answer yet, kept to be found out (no inbox). The answer comes with your next call, or read_result N12 (wait_seconds to wait)."
    )]
    async fn ask(&self, Parameters(a): Parameters<AskArgs>) -> Result<CallToolResult, McpError> {
        let me = panel::current();
        let open = a.open.unwrap_or(false);
        // a question is shown in the inbox and kept in Notes: no secret in any part of it
        let parts = [a.title.as_str(), a.question.as_str()]
            .into_iter()
            .chain(a.options.iter().flatten().map(String::as_str));
        if let Err(e) = panel::refuse_secret(parts, &me) {
            return result(Err(e));
        }
        if !a.new.unwrap_or(false) {
            if let Err(e) = no_question_like(&a.title, &a.question, a.topic.as_deref()) {
                return result(Err(e));
            }
        }
        let note = match panel::notes::create_as(
            &panel::notes::Change {
                kind: Some("question".into()),
                title: Some(a.title.clone()),
                body: Some(a.question.clone()),
                topic: a.topic.clone(),
                ..Default::default()
            },
            &me,
            // looked for above, by its title and by what it asks
            true,
        )
        .and_then(panel::notes::Outcome::done)
        {
            Ok(n) => n,
            Err(e) => return result(Err(e)),
        };
        if open {
            assistant::record(&format!("Wrote down a question: {}", a.title));
            return result(Ok(
                json!({ "ref": note.short, "status": "kept in Notes as an open question; write the answer in when you find it (note_update)" }),
            ));
        }
        let asked = panel::inbox::ask(
            &a.title,
            &a.question,
            &a.options.unwrap_or_default(),
            a.recommended,
            a.multiple.unwrap_or(false),
            a.blocking.unwrap_or(false),
            a.task.as_deref(),
            &me,
        )
        .and_then(|id| {
            panel::inbox::link_note(&id, &note.id, &note.short)?;
            panel::notes::link_inbox(&note.id, &id)?;
            Ok(id)
        });
        match asked {
            Ok(_) => {
                assistant::record(&format!("Asked: {}", a.title));
                result(Ok(
                    json!({ "ref": note.short, "status": "in the user's inbox, kept in Notes; the answer comes with your next call, or read_result with this ref" }),
                ))
            }
            Err(e) => {
                // not asked: not kept as asked either
                let _ = panel::notes::delete(&note.id);
                result(Err(e))
            }
        }
    }

    #[tool(
        description = "Questions (by N12) and proposals (by id) assistants made that still wait (this session's and earlier ones'), newest first, at most `limit` (50; `more` says when there are more), and the inbox's room (at most 200 wait). `q` narrows by title words. note_update changes a waiting note proposal; withdraw anything else to change it."
    )]
    async fn inbox_list(
        &self,
        Parameters(a): Parameters<InboxListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let me = panel::current();
        let this = match &me {
            panel::Actor::Assistant { session, .. } => session.clone(),
            panel::Actor::You => None,
        };
        let q =
            a.q.as_deref()
                .map(str::to_lowercase)
                .filter(|q| !q.trim().is_empty());
        let open = panel::inbox::open_count().unwrap_or(0);
        let limit = a.limit.unwrap_or(50).clamp(1, 200);
        let mine = panel::inbox::list(&Default::default()).map(|items| {
            let mut mine: Vec<Value> = items
                .into_iter()
                .filter(|it| own_item(&it.id, &me).is_ok())
                .filter(|it| q.as_deref().is_none_or(|q| q.split_whitespace().all(|w| it.title.to_lowercase().contains(w))))
                .map(|it| {
                    // a question by its number in Notes (what ask gave), anything else by its id
                    let mut v = match it.body["noteRef"].as_str() {
                        Some(r) => json!({ "ref": r }),
                        None => json!({ "id": it.id }),
                    };
                    v["kind"] = json!(it.kind);
                    v["title"] = json!(it.title);
                    v["at"] = json!(it.created_at);
                    if it.session_id.is_some() && it.session_id == this {
                        v["thisSession"] = json!(true);
                    }
                    v
                })
                .collect();
            mine.reverse();
            let total = mine.len();
            mine.truncate(limit);
            let mut v = json!({ "waiting": mine, "inbox": { "open": open, "most": panel::inbox::MAX_OPEN, "room": (panel::inbox::MAX_OPEN - open).max(0) } });
            if total > limit {
                v["more"] = json!(format!("{limit} of {total} shown, newest first: pass a larger limit (at most 200), or narrow with q"));
            }
            v
        });
        result(mine)
    }

    #[tool(
        description = "Take back waiting questions (N12) or proposals (their id), this session's or earlier ones', with why; says for each whether it was taken back. A question taken back reads withdrawn in Notes."
    )]
    async fn inbox_withdraw(
        &self,
        Parameters(a): Parameters<WithdrawArgs>,
    ) -> Result<CallToolResult, McpError> {
        if a.ids.is_empty() || a.ids.len() > 200 {
            return result(Err("give 1 to 200 ids".into()));
        }
        let me = panel::current();
        let why = a.why.as_deref().map(str::trim).filter(|w| !w.is_empty());
        let outcome: Vec<Value> = a
            .ids
            .iter()
            .map(|id| {
                let done = inbox_id_of(id).and_then(|item| {
                    own_item(&item, &me)?;
                    panel::inbox::withdraw(&item, why)
                });
                match done {
                    Ok(()) => json!({ "id": id, "withdrawn": true }),
                    Err(e) => json!({ "id": id, "withdrawn": false, "why": e }),
                }
            })
            .collect();
        let n = outcome.iter().filter(|o| o["withdrawn"] == true).count();
        assistant::record(&format!(
            "Withdrew {n} of {}",
            counted(a.ids.len(), "inbox item")
        ));
        result(Ok(json!({ "withdrawn": n, "items": outcome })))
    }

    #[tool(
        description = "How something went once the user acted on it. A question (N12) or proposal: open, answered (with the answer), approved, rejected (with why) or dropped. Something you prepared: a request's status, headers and body (16 KB at a time: `from` = `bodyNext` reads on; 64 KB in all), a query's outcome or Redis replies, a publish's offset, a check's result, a saved recipe or webhook response, a WS/SSE tab's state and latest messages (refreshed while open); secrets masked. `opened: false` (with why): not opened, replaced, put back or declined; do not prepare it again unless the user asks."
    )]
    async fn read_result(
        &self,
        Parameters(a): Parameters<ReadResultArgs>,
    ) -> Result<CallToolResult, McpError> {
        let me = panel::current();
        // a question (N12, or its inbox item) or a proposal: how it stands, waited for in steps
        // so a pause or the end of the session stops the wait too
        let question = match a.id.trim().trim_start_matches('#') {
            r if panel::ref_digits(r, 'N').is_some() => match panel::notes::get(r) {
                Ok(Some(n)) => Some(n),
                Ok(None) => return result(Err(format!("there is no note {r}"))),
                Err(e) => return result(Err(e)),
            },
            _ => None,
        };
        // an inbox item, the caller's or not (another's is refused, not taken for a prepared id)
        let in_inbox = panel::inbox::get(&a.id).ok().flatten().is_some();
        if question.is_some() || in_inbox {
            let end = tokio::time::Instant::now()
                + std::time::Duration::from_secs(a.wait_seconds.unwrap_or(0).min(INBOX_WAIT_MAX));
            loop {
                let now = match &question {
                    Some(n) => match panel::notes::get(&n.id) {
                        Ok(Some(n)) => {
                            json!({ "ref": n.short, "title": n.title, "status": n.status, "answer": n.answer, "answeredBy": n.answered_by })
                        }
                        _ => return result(Err(format!("{} is gone", n.short))),
                    },
                    None => match own_item(&a.id, &me) {
                        Ok(it) => {
                            json!({ "status": it.status, "answer": it.answer, "title": it.title })
                        }
                        Err(e) => return result(Err(e)),
                    },
                };
                let waiting = matches!(now["status"].as_str(), Some("open"));
                if !waiting || tokio::time::Instant::now() >= end {
                    return result(Ok(now));
                }
                if let Some(why) = stop_waiting(&me) {
                    return result(Err(why));
                }
                tokio::time::sleep(
                    (end - tokio::time::Instant::now()).min(std::time::Duration::from_millis(500)),
                )
                .await;
            }
        }
        // an id never given (a typo, a task's number): said at once, not waited on
        let id = a.id.trim();
        let issued = assistant::issued(id);
        if issued == assistant::Issued::Never
            && assistant::result_of(id, std::time::Duration::ZERO)
                .await
                .is_none()
        {
            let task = panel::ref_digits(id, 'T').is_some();
            let why = if task {
                format!("{id} is a task: get {id} reads it; read_result takes what a *_prepare, ask or a proposal answered with")
            } else {
                format!("there is no prepared item, question or proposal {id:?}: read_result takes the id a *_prepare answered with (the latest 2000 are known, across restarts), a question's number (N12) or a proposal's id")
            };
            return result(Err(why));
        }
        // its response goes to the Conduit that prepared it, never here: said at once, not
        // waited on
        if issued == assistant::Issued::Elsewhere {
            assistant::record("Looked for a response: prepared by another Conduit");
            return result(Ok(
                json!({ "sent": false, "status": "it was prepared by another Conduit running on the same data (the app beside a development server, say): its window sends it, and only that Conduit can give the response; call read_result through it" }),
            ));
        }
        let wait = std::time::Duration::from_secs(a.wait_seconds.unwrap_or(0).min(WAIT_MAX));
        match assistant::result_of(&a.id, wait).await {
            Some(v) => {
                assistant::record("Read the response to a prepared request");
                // the window masks what it reports; this holds whatever it missed (a provider's
                // error that echoes a token). Masked whole, then paged: a secret is never split
                result(Ok(body_page(mask::mask_for_ai(v), a.from.unwrap_or(0))))
            }
            None => {
                assistant::record("Looked for a response: not sent yet");
                // prepared before Conduit restarted: a window that kept the tab can still send
                // it, but one that was closed meanwhile has lost it
                let status = match issued {
                    assistant::Issued::BeforeRestart => "the user has not sent it yet; it was prepared before Conduit last restarted, so if no tab shows it any more, prepare it again",
                    assistant::Issued::Unknown => "no response yet, and Conduit could not read its store to tell when this was prepared; call again later",
                    _ => "the user has not sent it yet; call again later, or with wait_seconds",
                };
                result(Ok(json!({ "sent": false, "status": status })))
            }
        }
    }
}

/// A question like this one, asked before in its topic, as task_add looks for a task: the same
/// title in other words, or the same question (of three words or more) in other words. One still
/// open is to be read or changed, not asked twice; one answered already has its answer, given
/// back. One the assistant took back may be asked again.
fn no_question_like(title: &str, question: &str, topic: Option<&str>) -> Result<(), String> {
    let topic = topic.map(str::trim).filter(|t| !t.is_empty());
    let there = panel::notes::list(&panel::notes::Filter {
        kind: "question".into(),
        for_assistant: true,
        ..Default::default()
    })?;
    let same_topic = |n: &panel::notes::Note| {
        n.topic.as_deref().map(str::to_lowercase) == topic.map(str::to_lowercase)
    };
    let Some(n) = there.iter().find(|n| {
        n.status != "withdrawn"
            && same_topic(n)
            && (panel::alike::alike(title, &n.title)
                // a short question ("Which?") says nothing without its title
                || (panel::alike::word_count(question) >= 3 && panel::alike::alike(question, &n.body)))
    }) else {
        return Ok(());
    };
    Err(if n.status == "answered" {
        format!(
            "a question like this was answered already: {} \"{}\": {}. Go by that answer; if this is a different question, pass new: true",
            n.short,
            n.title,
            panel::clip(&n.answer, 300)
        )
    } else {
        format!(
            "an open question like this is there already: {} \"{}\"{}. Read how it stands with read_result {}, change it with note_update, or pass new: true if this is a different question",
            n.short,
            n.title,
            if n.asked { " (waiting in the user's inbox)" } else { "" },
            n.short
        )
    })
}

/// The inbox item `id` names: a question's number in Notes (N12, as ask gave it) or the item's
/// own id.
fn inbox_id_of(id: &str) -> Result<String, String> {
    let r = id.trim().trim_start_matches('#');
    let is_note_ref = panel::ref_digits(r, 'N').is_some();
    if !is_note_ref {
        return Ok(r.to_string());
    }
    let n = panel::notes::get(r)?
        .filter(|n| !n.hidden)
        .ok_or_else(|| format!("there is no note {r}"))?;
    match (n.kind.as_str(), n.inbox_id) {
        ("question", Some(i)) => Ok(i),
        ("question", None) => Err(format!(
            "{r} is an open question kept in Notes, never asked in the inbox: nothing to take back"
        )),
        _ => Err(format!("{r} is no question")),
    }
}

/// An inbox item the assistant may read and take back: one an assistant asked or proposed, in
/// any of its sessions (one reconnected keeps hold of what it proposed before). A connection
/// with an agent's token reaches only its own session's, so one agent cannot touch another's.
pub(super) fn own_item(id: &str, me: &panel::Actor) -> Result<panel::inbox::Item, String> {
    let it = panel::inbox::get(id)?.ok_or("there is no such item")?;
    match me {
        panel::Actor::Assistant {
            session: Some(s),
            agent: Some(_),
        } if it.session_id.as_deref() != Some(s) => {
            Err("there is no such item in this agent's session".into())
        }
        panel::Actor::Assistant { .. } if it.session_id.is_none() => {
            Err("that item is not one an assistant asked or proposed".into())
        }
        _ => Ok(it),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(r: Result<CallToolResult, McpError>) -> String {
        serde_json::to_value(r.unwrap()).unwrap().to_string()
    }

    /// What a window reports for a prepared change goes back masked too, whatever it missed.
    // it reads the AI panel's store (whether the assistant is paused), so it holds the store's
    // test guard: no other test may use the store meanwhile
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn read_result_says_an_id_never_given_is_none() {
        // "garbage" and "T1" were answered "not sent yet", as if the user had yet to act
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        let ask = |id: &str| ReadResultArgs {
            id: id.into(),
            wait_seconds: Some(30),
            from: None,
        };
        let started = std::time::Instant::now();
        let out = text(Conduit::new().read_result(Parameters(ask("garbage"))).await);
        assert!(
            out.contains("no prepared item, question or proposal"),
            "{out}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "waited on an unknown id"
        );
        let out = text(Conduit::new().read_result(Parameters(ask("T1"))).await);
        assert!(out.contains("T1 is a task: get T1"), "{out}");
    }

    // ids starting with a multi-byte character were sliced at their first byte and panicked, so
    // the request hung until the client gave up
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn ids_in_any_script_are_answered_not_panicked_on() {
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        for id in ["é1", "任务", "😀", "Ｎ1"] {
            let out = text(
                Conduit::new()
                    .read_result(Parameters(ReadResultArgs {
                        id: id.into(),
                        wait_seconds: Some(0),
                        from: None,
                    }))
                    .await,
            );
            assert!(out.contains("no prepared item"), "{id}: {out}");
            let out = text(
                Conduit::new()
                    .inbox_withdraw(Parameters(WithdrawArgs {
                        ids: vec![id.into()],
                        why: None,
                    }))
                    .await,
            );
            assert!(!out.is_empty(), "{id}");
        }
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn read_result_masks_what_the_window_reported() {
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        let id = uuid::Uuid::new_v4().to_string();
        assert!(assistant::claim(
            &id,
            json!({ "sent": true, "ok": false, "error": "401: Authorization: Bearer ghp_LeakedTokenValue99 rejected" })
        ));
        let out = text(
            Conduit::new()
                .read_result(Parameters(ReadResultArgs {
                    id: id.clone(),
                    wait_seconds: Some(0),
                    from: None,
                }))
                .await,
        );
        assert!(!out.contains("ghp_LeakedTokenValue99"), "{out}");
        assert!(out.contains("rejected"), "{out}");
        // a second window's answer to the same change does not replace the first
        assert!(!assistant::claim(&id, json!({ "sent": false })));
        let again = text(
            Conduit::new()
                .read_result(Parameters(ReadResultArgs {
                    id,
                    wait_seconds: Some(0),
                    from: None,
                }))
                .await,
        );
        // the first answer stays: its error text, not the second's "not sent"
        assert!(again.contains("rejected"), "{again}");
    }
}

#[cfg(test)]
mod asking_tests {
    use super::*;
    use crate::server::ai::panel::{db, notes, Actor};

    fn out(r: Result<CallToolResult, McpError>) -> (bool, Value) {
        let r = r.unwrap();
        let text = r.content[0].as_text().unwrap().text.clone();
        (
            r.is_error == Some(true),
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    fn ask_args(title: &str, question: &str) -> AskArgs {
        AskArgs {
            title: title.into(),
            question: question.into(),
            options: None,
            recommended: None,
            multiple: None,
            blocking: None,
            task: None,
            topic: Some("deploy".into()),
            open: None,
            new: None,
        }
    }

    /// A question is refused with a secret in any part, found when asked again in other words
    /// (and answered when it was), taken back by its N12 and then not counted open anywhere.
    // the store's test guard is held across the calls on purpose: no other test may use it
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn a_question_is_asked_once_without_secrets_and_taken_back_by_its_number() {
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        db::with(|c| {
            c.execute(
                "INSERT INTO sessions (id, started_at) VALUES ('s1', ?1)",
                [db::now()],
            )
        })
        .unwrap();
        let me = Actor::Assistant {
            session: Some("s1".into()),
            agent: None,
        };
        panel::CURRENT
            .scope(me, async {
                let c = Conduit::new();
                // a secret in an option is refused like one in a note, and nothing is kept
                let mut leaky = ask_args("Which key?", "Use which one?");
                leaky.options = Some(vec!["password=Hunter2Hunter2".into(), "the other".into()]);
                let (err, v) = out(c.ask(Parameters(leaky)).await);
                assert!(
                    err && v.as_str().unwrap().contains("looks like it holds a secret"),
                    "{v}"
                );
                assert!(notes::list(&Default::default()).unwrap().is_empty());

                let (err, v) = out(c
                    .ask(Parameters(ask_args(
                        "Which region do we deploy to?",
                        "Staging is in ap-southeast-1, production in eu-west-1: which one first?",
                    )))
                    .await);
                assert!(!err, "{v}");
                let first = v["ref"].as_str().unwrap().to_string();
                // the same question under another title is found by what it asks
                let (err, v) = out(c
                    .ask(Parameters(ask_args(
                        "Region?",
                        "Staging is in ap-southeast-1, production in eu-west-1: which one first?",
                    )))
                    .await);
                assert!(err && v.as_str().unwrap().contains(&first), "{v}");
                // a short question ("Which?") is no match on its own: its title says what it asks
                for t in ["Triage question 1", "Triage question 2"] {
                    let (err, v) = out(c.ask(Parameters(ask_args(t, "Which?"))).await);
                    assert!(!err, "{v}");
                }
                for t in ["Triage question 1", "Triage question 2"] {
                    let n = notes::list(&Default::default()).unwrap();
                    let id = n.iter().find(|n| n.title == t).unwrap().short.clone();
                    c.inbox_withdraw(Parameters(WithdrawArgs {
                        ids: vec![id],
                        why: None,
                    }))
                    .await
                    .unwrap();
                }

                // listed by its number, and taken back by it
                let (_, list) = out(c
                    .inbox_list(Parameters(InboxListArgs {
                        q: None,
                        limit: Some(1),
                    }))
                    .await);
                assert_eq!(list["waiting"][0]["ref"], json!(first), "{list}");
                assert!(list["waiting"][0].get("id").is_none(), "{list}");
                let (_, w) = out(c
                    .inbox_withdraw(Parameters(WithdrawArgs {
                        ids: vec![first.clone()],
                        why: Some("asked in the chat".into()),
                    }))
                    .await);
                assert_eq!(w["withdrawn"], json!(1), "{w}");
                // withdrawn in Notes too: not open, not counted open, read so
                let n = notes::get(&first).unwrap().unwrap();
                assert_eq!(n.status, "withdrawn");
                assert_eq!(notes::counts(None).unwrap()["openQuestions"], json!(0));
                let (_, r) = out(c
                    .read_result(Parameters(ReadResultArgs {
                        id: first.clone(),
                        wait_seconds: Some(0),
                        from: None,
                    }))
                    .await);
                assert_eq!(r["status"], json!("withdrawn"), "{r}");
                // taken back, it may be asked again
                let (err, v) = out(c
                    .ask(Parameters(ask_args(
                        "Which region do we deploy to?",
                        "Which one first?",
                    )))
                    .await);
                assert!(!err, "{v}");
                // answered, the answer comes back instead of the question going out twice
                let again = v["ref"].as_str().unwrap().to_string();
                notes::update(
                    &again,
                    &serde_json::from_value(json!({ "answer": "staging first" })).unwrap(),
                    &Actor::You,
                )
                .unwrap();
                let (err, v) = out(c
                    .ask(Parameters(ask_args(
                        "Which region do we deploy to first?",
                        "x",
                    )))
                    .await);
                assert!(err && v.as_str().unwrap().contains("staging first"), "{v}");
            })
            .await;
    }
}
