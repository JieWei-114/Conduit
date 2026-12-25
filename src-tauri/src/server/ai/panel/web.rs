//! The Web page: the user searches and reads with what the assistants search and read with, and
//! sees what a page gives them.

use axum::{extract::Path, routing, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::answer;
use crate::server::ai::files::engines;
use crate::server::ai::files::search::{self, Place, PLACES};

/// What is shown of a page at one time.
const SHOWN: usize = 40_000;

pub fn routes() -> Router {
    Router::new().route("/places", routing::get(places_route)).route("/search", routing::post(search_route)).route("/read", routing::post(read_route))
        .route("/engines", routing::get(|| async { answer(Ok::<_, String>(engines::all().await)) }).post(engine_route))
        .route("/engines/:id", routing::delete(|Path(id): Path<String>| async move { answer(engines::forget_key(&id)) }))
}

async fn places_route() -> Json<Value> {
    answer(Ok::<_, String>(PLACES.iter().map(|p| json!({ "id": p.0, "name": p.2 })).collect::<Vec<_>>()))
}

/// Places by their names; none named: the web.
pub fn places(named: &[String]) -> Result<Vec<Place>, String> {
    if named.is_empty() {
        return Ok(vec![Place::Web]);
    }
    let known = || PLACES.iter().map(|p| p.0).collect::<Vec<_>>().join(", ");
    named.iter().map(|n| PLACES.iter().find(|p| p.0 == n.trim().to_lowercase()).map(|p| p.1).ok_or_else(|| format!("there is no place `{n}`: {}", known()))).collect()
}

#[derive(Deserialize)]
struct Search {
    q: String,
    #[serde(default)]
    places: Vec<String>,
    #[serde(default)]
    recent: String,
}
async fn search_route(Json(s): Json<Search>) -> Json<Value> {
    let found = async { search::search(&[s.q.chars().take(200).collect()], &places(&s.places)?, &s.recent).await };
    answer(found.await)
}

/// A key, or for SearXNG its address.
#[derive(Deserialize)]
struct SetUp {
    id: String,
    given: String,
}
async fn engine_route(Json(s): Json<SetUp>) -> Json<Value> {
    answer(if s.id == "searxng" { engines::set_address(&s.given).await } else { engines::set_key(&s.id, &s.given).await })
}

#[derive(Deserialize)]
struct Read {
    url: String,
    /// the parts that bear on this, as an assistant gets them; empty: the page from its beginning
    #[serde(default)]
    q: String,
}
async fn read_route(Json(r): Json<Read>) -> Json<Value> {
    answer(search::open(&r.url).await.map(|p| {
        let (text, more) = search::passages(&p.text, &r.q, if r.q.is_empty() { SHOWN } else { search::GIVEN });
        json!({ "title": p.title, "text": text, "more": more, "drawn": p.drawn })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_that_is_not_known_is_said_and_never_left_out_in_silence() {
        assert_eq!(places(&[]).unwrap(), [Place::Web]);
        assert_eq!(places(&["News".into(), "papers".into()]).unwrap(), [Place::News, Place::Papers]);
        assert!(places(&["web".into(), "bing".into()]).unwrap_err().contains("bing"));
    }
}
