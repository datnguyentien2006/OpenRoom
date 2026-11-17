//! zoom-http: the signalling adapter — HTTP + WebSocket, and the UI host.
//!
//! Layer position: an adapter under `app` (ADR-0011). Endpoints here are thin:
//! authenticate the session, authorise the action, then delegate to zoom-app.
//! Every server-side permission check lives in zoom-app or zoom-domain; this
//! crate never decides policy itself.

pub mod api;
