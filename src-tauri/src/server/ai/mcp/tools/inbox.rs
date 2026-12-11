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
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct WithdrawArgs {
    /// The ids of questions or proposals that wait (inbox_list gives them), 1 to 200.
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
        let note = match panel::notes::create_as(
            &panel::notes::Change {
                kind: Some("question".into()),
                title: Some(a.title.clone()),
                body: Some(a.question.clone()),
                topic: a.topic.clone(),
                ..Default::default()
            },
            &me,
            a.new.unwrap_or(false),
        )
        .and_then(panel::notes::Outcome::done)
        {
            Ok(n) => n,
            Err(e) => return result(Err(e)),
        };
        if open {
            assistant::record(
                "ask",
                &format!("Wrote down a question: {}", a.title),
                true,
                json!({ "ref": note.short, "open": true }),
            );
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
                assistant::record(
                    "ask",
                    &format!("Asked: {}", a.title),
                    true,
                    json!({ "ref": note.short, "blocking": a.blocking }),
                );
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
        description = "Questions and proposals assistants made that still wait (this session's and earlier ones'), newest first, and the inbox's room (at most 200 wait). `q` narrows by title words. note_update changes a waiting note proposal; withdraw anything else to change it."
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
        let mine = panel::inbox::list(&Default::default()).map(|items| {
            let mut mine: Vec<Value> = items
                .into_iter()
                .filter(|it| own_item(&it.id, &me).is_ok())
                .filter(|it| q.as_deref().is_none_or(|q| q.split_whitespace().all(|w| it.title.to_lowercase().contains(w))))
                .map(|it| json!({ "id": it.id, "kind": it.kind, "title": it.title, "at": it.created_at, "thisSession": it.session_id.is_some() && it.session_id == this }))
                .collect();
            mine.reverse();
            json!({ "waiting": mine, "inbox": { "open": open, "most": panel::inbox::MAX_OPEN, "room": (panel::inbox::MAX_OPEN - open).max(0) } })
        });
        result(mine)
    }

    #[tool(
        description = "Take back waiting questions or proposals (this session's or earlier ones'), with why; says for each whether it was taken back."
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
            .map(
                |id| match own_item(id, &me).and_then(|_| panel::inbox::withdraw(id, why)) {
                    Ok(()) => json!({ "id": id, "withdrawn": true }),
                    Err(e) => json!({ "id": id, "withdrawn": false, "why": e }),
                },
            )
            .collect();
        let n = outcome.iter().filter(|o| o["withdrawn"] == true).count();
        assistant::record(
            "inbox_withdraw",
            &format!("Withdrew {n} of {}", counted(a.ids.len(), "inbox item")),
            n > 0,
            json!({ "why": why }),
        );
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
            r if r.len() > 1
                && r[..1].eq_ignore_ascii_case("n")
                && r[1..].chars().all(|c| c.is_ascii_digit()) =>
            {
                match panel::notes::get(r) {
                    Ok(Some(n)) => Some(n),
                    Ok(None) => return result(Err(format!("there is no note {r}"))),
                    Err(e) => return result(Err(e)),
                }
            }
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
        let wait = std::time::Duration::from_secs(a.wait_seconds.unwrap_or(0).min(WAIT_MAX));
        match assistant::result_of(&a.id, wait).await {
            Some(v) => {
                assistant::record(
                    "read_result",
                    "Read the response to a prepared request",
                    true,
                    json!({ "id": a.id }),
                );
                // the window masks what it reports; this holds whatever it missed (a provider's
                // error that echoes a token). Masked whole, then paged: a secret is never split
                result(Ok(body_page(mask::mask_for_ai(v), a.from.unwrap_or(0))))
            }
            None => {
                assistant::record(
                    "read_result",
                    "Looked for a response: not sent yet",
                    true,
                    json!({ "id": a.id }),
                );
                result(Ok(json!({
                    "sent": false,
                    "status": "the user has not sent it yet; call again later, or with wait_seconds",
                })))
            }
        }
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
