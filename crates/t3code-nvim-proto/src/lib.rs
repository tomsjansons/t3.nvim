//! t3code-nvim's daemon ⇄ client protocol.
//!
//! JSON-RPC 2.0 over JSON lines: clients send requests (`{jsonrpc, id, method, params}`), the
//! daemon answers each (`{jsonrpc, id, result | error}`) and pushes events as notifications
//! (`{jsonrpc, method, params}`). The same types serve the Unix socket, Neovim and any future
//! RPC client; `schema/protocol.json` (generated from them, see [`schema`]) is the contract for
//! non-Rust clients.
//!
//! - [`frame`]: untyped JSON-RPC frames.
//! - [`request`], [`event`], [`response`]: the typed calls, events and results.
//! - [`secret`]: secret requests (`secret.card`, `secret.answer`) and the [`secret::Secret`] value type.
//! - [`error`]: the closed error set and its JSON-RPC codes.
//! - [`codec`]: the JSON-lines decoder and encoder, 1 MiB per frame.
//! - [`session`]: the `hello` rules and request-id correlation.
//!
//! **Compatibility.** Unknown fields in params are ignored, so newer clients can add optional
//! fields. Unknown request methods get a `bad_request` reply (JSON-RPC "method not found") and
//! the connection stays open. Clients must ignore events they don't know
//! ([`Event::parse`] returns `Ok(None)` for them). JSON-RPC batches (arrays) are not supported
//! and are refused as bad frames.
//!
//! Pure: no IO.
pub mod codec;
pub mod error;
pub mod event;
pub mod frame;
pub mod request;
pub mod response;
pub mod schema;
pub mod secret;
pub mod session;

#[cfg(test)]
mod tests;

pub use codec::{decode_line, encode, DecodeError, Decoder, EncodeError, MAX_FRAME};
pub use error::{ErrorKind, ProtoError, RpcError};
pub use event::Event;
pub use frame::{Frame, Id, ShapeError};
pub use request::{FileRef, Hello, Request, Role};
pub use session::{check_hello, Accept, Pending, Session};

/// The protocol's version. Bumped on any incompatible change to the types here.
pub const PROTOCOL_VERSION: u32 = 1;
