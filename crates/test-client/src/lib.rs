//! `test-client`: WP A's drivers (#71; 71-test-approach, *A test client, as its
//! own crate*).
//!
//! Everything a server does is a response to a client or an update provoked
//! by another, so two instances of this client, one acting and one watching,
//! cover the server from outside, the way the real client meets it. It
//! compiles against `game-wire`, so it rebuilds the same objects the server
//! sends and asserts on the state it receives, never on rendered output, and
//! the DTOs are the `api` crate's own: a disagreement with the server is a
//! build failure.
//!
//! - [`ExternalLink`] is `game_wire::GameLink` over HTTP and the game's
//!   WebSocket. It is built by signing in, so a `Bot<ExternalLink>` never
//!   signs in, and it is the same bot the server runs over its in-process
//!   link.
//! - [`Client`] is the scripted driver built on a link: sign in, create, add
//!   seats, accept and decline (by message or by link), start, play, pass,
//!   exchange, chat, withdraw, abort, hide, read the list, and wait for the next update with a
//!   timeout.
//! - The `test-client` binary signs in, subscribes and logs what arrives:
//!   #10's skeleton, which attaches an engine to it.
//!
//! It is native: it needs tokio. The web client's link is WP B's, over the
//! browser's own `fetch` and `WebSocket`.
//!
//! **The crate never reaches the image.** The Dockerfile builds only the
//! packages it names, and nothing here is one of them.

mod client;
mod link;
mod session;

pub use client::{Client, NewGame, NotQuiet, PASSWORD, WaitError};
pub use link::{ExternalLink, StreamEnd, SubscribeError};
pub use session::{Endpoint, Session, SignInError};
