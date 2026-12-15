//! The request protocols: HTTP, gRPC (with reflection and status details), WebSocket,
//! Server-Sent Events, and the webhook receiver.

pub mod encoding;
pub mod grpc;
pub mod http;
pub mod sse;
pub mod webhook;
pub mod ws;
