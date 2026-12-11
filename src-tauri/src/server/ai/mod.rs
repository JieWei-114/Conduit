//! The AI assistant's side of Conduit: what it prepares and reads through the panels
//! (`assistant`), how secrets are masked before anything reaches it (`mask`), the AI panel's store
//! (`panel`), and the MCP server it connects to (`mcp`).

pub mod assistant;
pub mod mask;
pub mod mcp;
pub mod panel;
