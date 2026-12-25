//! The AI assistant's side of Conduit: what it prepares and reads through the panels
//! (`assistant`), how secrets are masked before anything reaches it (`mask`), the AI panel's store
//! (`panel`), the MCP server it connects to (`mcp`), and Claude Code's own MCP servers and
//! plugins, managed from the AI panel (`claude`).

pub mod assistant;
pub mod claude;
pub mod clients;
pub mod code;
pub mod files;
pub mod mask;
pub mod mcp;
pub mod panel;
