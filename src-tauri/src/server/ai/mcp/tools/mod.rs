//! The MCP tools, grouped by what they work on. Each file adds its own router of tools;
//! `Conduit::new` combines them into one.

pub(super) mod agents;
pub(super) mod briefing;
pub(super) mod code;
pub(super) mod commands;
pub(super) mod data;
pub(super) mod deploy;
pub(super) mod inbox;
pub(super) mod media;
pub(super) mod notes;
pub(super) mod observe;
pub(super) mod panels;
pub(super) mod recipes;
pub(super) mod requests;
pub(super) mod sources;
pub(super) mod summaries;
pub(super) mod tasks;
pub(super) mod watch;
pub(super) mod web;
