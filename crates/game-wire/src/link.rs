//! The client core: the one interface every client sits on.

use std::time::Duration;

use crate::{ErrorDto, GameId, GameMessage, GameUpdate, GameView, InfoReason};

/// Every client, the web client, the test client, an external harness and
/// the server's own bots, calls these two and sees only the two enums. Two
/// implementations, chosen at compile time: the server's `InProcessLink`,
/// which hands the enums over as Rust values, and an external link, which
/// turns them into JSON over HTTPS and the WebSocket. Sign-in belongs to the
/// link, so nothing above it signs in.
pub trait GameLink {
    /// The next update in this subscription's scope. A bot object's link is
    /// scoped to its seat's game; the web client's to one game; an external
    /// harness may subscribe to every seated game.
    async fn on_event(&mut self) -> Result<GameUpdate, LinkError>;

    /// Send a message for a game. The answer is the server's: accepted,
    /// with the state it produced, or refused. The same state also arrives
    /// through `on_event`; a client keeps the higher version.
    async fn submit(&self, game_id: GameId, message: GameMessage) -> Result<Accepted, SubmitError>;
}

/// A message the server accepted.
#[derive(Debug, Clone, PartialEq)]
pub struct Accepted {
    /// The state the message produced, for this sender.
    pub view: GameView,
    /// A reason that informs on the success, as for a keep after the start;
    /// `None` for every other message.
    pub reason: Option<InfoReason>,
}

/// The subscription ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkError {
    /// The link closed: the connection or the server's side of it ended.
    Closed,
}

/// Why a submitted message did not change the game.
#[derive(Debug, Clone, PartialEq)]
pub enum SubmitError {
    /// Valid but not allowed: overtaken, illegal, not this caller's to send,
    /// or no such game. Final. Over HTTP, a 4xx with its body, boxed so that
    /// every `Result` carrying this error stays small.
    Refused(Box<ErrorDto>),
    /// The change did not happen because its save failed, and the game was
    /// reloaded or waits for a reload. Over HTTP, 503 and its `Retry-After`;
    /// in-process, the Game service returns the same value.
    NotSaved { retry_after: Duration },
    /// The server could not be reached; only an external link returns it.
    Unreachable,
}
