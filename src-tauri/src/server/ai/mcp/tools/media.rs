//! Pictures and video: the assistant writes the request, the user pays for it.

use rmcp::{handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router, ErrorData as McpError};
use serde::Deserialize;
use serde_json::json;

use crate::server::ai::mcp::answer::result;
use crate::server::ai::mcp::Conduit;
use crate::server::ai::{assistant, panel};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct MediaArgs {
    /// `picture` or `video`.
    kind: Option<String>,
    /// What to make: the subject, the setting, the style, the light, any words in it.
    prompt: Option<String>,
    /// 1:1, 16:9, 9:16, 4:3, 3:4, 3:2, 2:3; a video 16:9 or 9:16.
    shape: Option<String>,
    /// How many pictures (1 to 4), or seconds of video (3 to 15).
    count: Option<u32>,
    /// One prepared before: how it stands, and where its files are.
    id: Option<String>,
}

#[tool_router(router = media_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(description = "Write a request for a picture or a video. It costs money, so it waits on the Pictures page of the AI panel, where the user picks the model, sees the price and presses the button: tell them. With `id`: how one stands, and its files on this Mac.")]
    async fn media_prepare(&self, Parameters(a): Parameters<MediaArgs>) -> Result<CallToolResult, McpError> {
        if let Some(id) = a.id {
            return result(panel::media::get(&id).map(|m| json!({ "state": m.state, "error": m.error, "files": panel::media::paths(&m) })));
        }
        let wish = panel::media::Wish { prompt: a.prompt.unwrap_or_default(), shape: a.shape.unwrap_or_default(), count: a.count.unwrap_or(0), ..Default::default() };
        let r = panel::media::ask(wish, a.kind.as_deref().unwrap_or("picture"), &[], &panel::current());
        if r.is_ok() {
            assistant::record("Wrote a request for a picture or video");
        }
        result(r.map(|m| json!({ "id": m.id, "price": format!("about ${:.2}", m.price), "status": "waiting for the user on the Pictures page" })))
    }
}
