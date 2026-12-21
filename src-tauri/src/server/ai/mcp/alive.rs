//! Which assistants' connections are still there. A client keeps one stream open to hear from
//! Conduit (the MCP GET stream); a client killed, or cut off, never says goodbye, and its
//! session would wait out the idle limit (hours) before ending. So each connection's stream is
//! watched: once it has dropped and nothing came from the client for [`GRACE`] (a live client
//! opens it again within seconds), the connection is closed, and its session ends as gone,
//! leaving a line on the task it was on. A connection that never opened a stream (a client that
//! only posts) cannot be told gone that way: its sessions end once it has been quiet for a while
//! (`sessions::QUIET`), and are taken back if it calls again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{Stream, StreamExt};
use once_cell::sync::Lazy;
use rmcp::model::ClientJsonRpcMessage;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::session::{
    EventStore, RestoreOutcome, ServerSseMessage, SessionId, SessionManager,
};

/// How long a connection whose stream dropped may stay quiet before it counts as gone.
pub(super) const GRACE: Duration = Duration::from_secs(45);

/// What is known of one connection: its open streams, when the last one dropped, and when the
/// client last sent anything.
#[derive(Debug)]
struct Live {
    open: usize,
    /// Whether it ever opened one: a client that never does is not judged by it
    streamed: bool,
    dropped: Option<Instant>,
    heard: Instant,
}

/// The connections' state, by MCP session id.
type Lives = Arc<Mutex<HashMap<String, Live>>>;

/// rmcp's own session manager, watched: every method is rmcp's, with what it says of the
/// connection noted on the way.
pub(super) struct Watched {
    inner: LocalSessionManager,
    lives: Lives,
}

impl Watched {
    pub(super) fn new(inner: LocalSessionManager) -> Self {
        Self {
            inner,
            lives: Default::default(),
        }
    }

    fn heard(&self, id: &SessionId) {
        let mut l = self.lives.lock().unwrap_or_else(|e| e.into_inner());
        l.entry(id.to_string())
            .and_modify(|x| x.heard = Instant::now())
            .or_insert(Live {
                open: 0,
                streamed: false,
                dropped: None,
                heard: Instant::now(),
            });
    }

    /// `s`, counted as an open stream of connection `id` until it is dropped (the client went,
    /// or Conduit closed it).
    fn tracked<S>(
        &self,
        id: &SessionId,
        s: S,
    ) -> impl Stream<Item = ServerSseMessage> + Send + Sync + 'static
    where
        S: Stream<Item = ServerSseMessage> + Send + Sync + 'static,
    {
        {
            let mut l = self.lives.lock().unwrap_or_else(|e| e.into_inner());
            let x = l.entry(id.to_string()).or_insert(Live {
                open: 0,
                streamed: false,
                dropped: None,
                heard: Instant::now(),
            });
            x.open += 1;
            x.streamed = true;
            x.dropped = None;
            x.heard = Instant::now();
        }
        let guard = StreamGuard {
            id: id.to_string(),
            lives: self.lives.clone(),
        };
        s.map(move |m| {
            let _held = &guard;
            m
        })
    }

    /// The connections gone at `now`: their stream dropped at least [`GRACE`] before, none
    /// opened since, and nothing heard from the client after it dropped.
    fn gone_at(&self, now: Instant) -> Vec<String> {
        let l = self.lives.lock().unwrap_or_else(|e| e.into_inner());
        l.iter()
            .filter(|(_, x)| {
                x.open == 0
                    && x.dropped
                        .is_some_and(|d| now.saturating_duration_since(d) >= GRACE && x.heard <= d)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The connections that never opened a stream and from which nothing came for `quiet` at
    /// `now`: a client that only posts, gone quiet (see `end_quiet_connections`).
    pub(super) fn quiet_at(&self, now: Instant, quiet: Duration) -> Vec<String> {
        let l = self.lives.lock().unwrap_or_else(|e| e.into_inner());
        l.iter()
            .filter(|(_, x)| !x.streamed && now.saturating_duration_since(x.heard) >= quiet)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The connections with a stream open now, by MCP session id: their clients are there.
    pub(super) fn streaming(&self) -> Vec<String> {
        let l = self.lives.lock().unwrap_or_else(|e| e.into_inner());
        l.iter()
            .filter(|(_, x)| x.open > 0)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The connections whose stream dropped and was not opened again, by MCP session id: their
    /// clients are not there, whether or not they are gone for good yet.
    pub(super) fn dropped(&self) -> Vec<String> {
        let l = self.lives.lock().unwrap_or_else(|e| e.into_inner());
        l.iter()
            .filter(|(_, x)| x.streamed && x.open == 0)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Close the connections that are gone: each one's session ends as gone (see
    /// `SessionSlot`), and what it said when it connected is no longer kept for it.
    pub(super) async fn close_gone(&self) -> usize {
        let gone = self.gone_at(Instant::now());
        for id in &gone {
            self.lives
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
            let mcp = id.clone();
            let sessions = tokio::task::spawn_blocking(move || {
                let s = super::sessions_of_connection(&mcp);
                // gone, it resumes nothing
                let _ = crate::server::ai::panel::db::with(|c| {
                    c.execute("DELETE FROM mcp_sessions WHERE id = ?1", [&mcp])
                });
                s
            })
            .await
            .unwrap_or_default();
            for s in &sessions {
                super::mark_gone(s);
            }
            eprintln!(
                "ai panel: connection {id} went away without closing{}; closed",
                if sessions.is_empty() {
                    String::new()
                } else {
                    format!(" (session {})", sessions.join(", "))
                }
            );
            let sid: SessionId = Arc::from(id.as_str());
            if let Err(e) = self.inner.close_session(&sid).await {
                eprintln!("ai panel: connection {id} could not be closed ({e})");
            }
        }
        gone.len()
    }
}

/// Drops with its stream: the connection has one stream fewer open.
struct StreamGuard {
    id: String,
    lives: Lives,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        let mut l = self.lives.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(x) = l.get_mut(&self.id) {
            x.open = x.open.saturating_sub(1);
            if x.open == 0 {
                x.dropped = Some(Instant::now());
            }
        }
    }
}

impl SessionManager for Watched {
    type Error = <LocalSessionManager as SessionManager>::Error;
    type Transport = <LocalSessionManager as SessionManager>::Transport;

    async fn create_session(&self) -> Result<(SessionId, Self::Transport), Self::Error> {
        let (id, t) = self.inner.create_session().await?;
        self.heard(&id);
        Ok((id, t))
    }

    async fn initialize_session(
        &self,
        id: &SessionId,
        message: ClientJsonRpcMessage,
    ) -> Result<rmcp::model::ServerJsonRpcMessage, Self::Error> {
        self.heard(id);
        self.inner.initialize_session(id, message).await
    }

    async fn has_session(&self, id: &SessionId) -> Result<bool, Self::Error> {
        self.inner.has_session(id).await
    }

    async fn close_session(&self, id: &SessionId) -> Result<(), Self::Error> {
        self.lives
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id.as_ref());
        self.inner.close_session(id).await
    }

    async fn create_stream(
        &self,
        id: &SessionId,
        message: ClientJsonRpcMessage,
    ) -> Result<impl Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error> {
        self.heard(id);
        self.inner.create_stream(id, message).await
    }

    async fn accept_message(
        &self,
        id: &SessionId,
        message: ClientJsonRpcMessage,
    ) -> Result<(), Self::Error> {
        self.heard(id);
        self.inner.accept_message(id, message).await
    }

    async fn create_standalone_stream(
        &self,
        id: &SessionId,
    ) -> Result<impl Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error> {
        let s = self.inner.create_standalone_stream(id).await?;
        Ok(self.tracked(id, s))
    }

    // a GET with Last-Event-ID: the client opening its stream again
    async fn resume(
        &self,
        id: &SessionId,
        last_event_id: String,
    ) -> Result<impl Stream<Item = ServerSseMessage> + Send + Sync + 'static, Self::Error> {
        let s = self.inner.resume(id, last_event_id).await?;
        Ok(self.tracked(id, s))
    }

    async fn restore_session(
        &self,
        id: SessionId,
    ) -> Result<RestoreOutcome<Self::Transport>, Self::Error> {
        self.heard(&id);
        self.inner.restore_session(id).await
    }

    fn event_store(&self) -> Option<Arc<dyn EventStore>> {
        self.inner.event_store()
    }
}

/// The one watched manager every `/mcp` route serves from.
pub(super) static WATCHED: Lazy<Arc<Watched>> = Lazy::new(|| {
    // a connection idle this long is closed, and its session ends. An assistant is often idle
    // for a long while (the user reads, thinks, is away), so it is long
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = Some(Duration::from_secs(8 * 3600));
    Arc::new(Watched::new(sessions))
});

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_connection_counts_as_gone_only_once_its_stream_dropped_and_it_stayed_quiet() {
        let w = Watched::new(LocalSessionManager::default());
        let id: SessionId = Arc::from("conn-1");
        w.heard(&id);
        // never streamed: left to the idle limit
        assert!(w.gone_at(Instant::now() + GRACE * 2).is_empty());
        let s = w.tracked(&id, futures_util::stream::empty());
        assert_eq!(w.streaming(), vec!["conn-1".to_string()]);
        assert!(
            w.gone_at(Instant::now() + GRACE * 2).is_empty(),
            "streaming"
        );
        drop(s);
        let dropped = Instant::now();
        assert!(w.streaming().is_empty());
        assert_eq!(w.dropped(), vec!["conn-1".to_string()]);
        // within the grace: a live client opens it again
        assert!(w.gone_at(dropped + GRACE / 2).is_empty());
        assert_eq!(
            w.gone_at(dropped + GRACE + Duration::from_secs(1)),
            vec!["conn-1".to_string()]
        );
        // heard from after it dropped (a call): there after all
        std::thread::sleep(Duration::from_millis(5));
        w.heard(&id);
        assert!(w.gone_at(Instant::now() + GRACE * 2).is_empty());
        // a stream opened again: not gone, however long after
        let again = w.tracked(&id, futures_util::stream::empty());
        assert!(w.gone_at(Instant::now() + GRACE * 4).is_empty());
        // two streams (a reconnect before the old one closed): gone only when both are
        let third = w.tracked(&id, futures_util::stream::empty());
        drop(again);
        assert_eq!(w.streaming().len(), 1);
        drop(third);
        let at = Instant::now();
        assert_eq!(w.gone_at(at + GRACE * 2).len(), 1);
    }

    #[tokio::test]
    async fn only_a_connection_that_never_streamed_counts_as_quiet_and_only_once_it_was() {
        let quiet = Duration::from_secs(1800);
        let w = Watched::new(LocalSessionManager::default());
        let posts: SessionId = Arc::from("posts-only");
        let streams: SessionId = Arc::from("streams");
        w.heard(&posts);
        w.heard(&streams);
        let s = w.tracked(&streams, futures_util::stream::empty());
        let now = Instant::now();
        // a client that only posts, heard from just now: not yet
        assert!(w.quiet_at(now + quiet / 2, quiet).is_empty());
        // past the limit: the one that only posts, never one with a stream (open or dropped:
        // its stream tells, see `gone_at`)
        assert_eq!(w.quiet_at(now + quiet * 2, quiet), vec!["posts-only".to_string()]);
        drop(s);
        assert_eq!(w.quiet_at(now + quiet * 2, quiet), vec!["posts-only".to_string()]);
        // it called again: there
        std::thread::sleep(Duration::from_millis(5));
        w.heard(&posts);
        assert!(w.quiet_at(Instant::now() + quiet / 2, quiet).is_empty());
    }
}
