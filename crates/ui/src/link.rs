//! `WebLink`: `game_wire::GameLink` for the web and desktop clients (71-05,
//! *The interface layer*), over HTTP and the game's WebSocket.
//!
//! A link is scoped to one game. It turns a message into the api's JSON and a
//! frame into a `GameUpdate`, and decides nothing: what an update does to the
//! screen is [`crate::client`]'s.

use std::time::Duration;

use api::game::{AcceptedDto, ServerMessageDto};
use game_wire::{
    Accepted, ErrorDto, GameId, GameLink, GameMessage, GameUpdate, LinkError, SubmitError,
    WireError, accepted_from_dto, message_to_dto, update_from_dto,
};
use rules_shared::Alphabet;

use crate::app::{Failure, mark_online, post, websocket_url};

/// How long to wait when the server says it could not save and gives no time.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(1);

/// Why a game's socket ended, as its close code says (docs/4.4.3 *WebSocket*).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnd {
    /// `4404`: the game was deleted.
    Removed,
    /// `4403`: the game is not this account's to watch, or no longer is.
    NotInGame,
    /// Anything a new connection may cure.
    Lost,
}

impl StreamEnd {
    fn from_close_code(code: u16) -> Self {
        match code {
            4404 => Self::Removed,
            4403 => Self::NotInGame,
            _ => Self::Lost,
        }
    }
}

pub struct WebLink {
    server_url: String,
    token: Option<String>,
    game: GameId,
    /// The alphabet a message's tiles are written in.
    alphabet: Alphabet,
    socket: Option<socket::Socket>,
    end: StreamEnd,
}

impl WebLink {
    /// A link that sends messages. It hears nothing until `subscribe`.
    pub fn new(
        server_url: String,
        token: Option<String>,
        game: GameId,
        alphabet: Alphabet,
    ) -> Self {
        Self {
            server_url,
            token,
            game,
            alphabet,
            socket: None,
            end: StreamEnd::Lost,
        }
    }

    /// Opens the game's socket. The server's first frame is the game as it is
    /// now, then each state after it.
    pub async fn subscribe(&mut self) -> Result<(), LinkError> {
        let url = websocket_url(&self.server_url, &self.game.0, self.token.as_deref())
            .map_err(|_| LinkError::Closed)?;
        self.end = StreamEnd::Lost;
        self.socket = Some(socket::open(&url).await.ok_or(LinkError::Closed)?);
        Ok(())
    }

    /// Why the socket ended, once `on_event` has said it did.
    pub fn end(&self) -> StreamEnd {
        self.end
    }
}

impl GameLink for WebLink {
    async fn on_event(&mut self) -> Result<GameUpdate, LinkError> {
        loop {
            let socket = self.socket.as_mut().ok_or(LinkError::Closed)?;
            match socket::next(socket).await {
                Ok(text) => {
                    mark_online();
                    if let Some(update) = read_frame(&text) {
                        return Ok(update);
                    }
                }
                Err(end) => {
                    self.socket = None;
                    self.end = end;
                    return Err(LinkError::Closed);
                }
            }
        }
    }

    async fn submit(&self, game_id: GameId, message: GameMessage) -> Result<Accepted, SubmitError> {
        let accepted: AcceptedDto = post(
            &format!("{}/games/{}/messages", self.server_url, game_id.0),
            self.token.as_deref(),
            &message_to_dto(&message, &self.alphabet),
        )
        .await
        .map_err(submit_error)?;
        accepted_from_dto(&accepted).map_err(|error| submit_error(unreadable(&error)))
    }
}

/// One frame, or `None` for one this build does not know, which is skipped: a
/// newer server may send a kind this client has never heard of.
fn read_frame(text: &str) -> Option<GameUpdate> {
    let frame: ServerMessageDto = serde_json::from_str(text).ok()?;
    update_from_dto(frame).ok()
}

/// A game this build cannot read, said as any other failure is.
pub fn unreadable(error: &WireError) -> Failure {
    Failure::said(format!(
        "The server sent a game this version can't read ({error}). Reload to update."
    ))
}

fn submit_error(failure: Failure) -> SubmitError {
    match failure {
        Failure::Unreachable => SubmitError::Unreachable,
        Failure::Busy { retry_after } => SubmitError::NotSaved {
            retry_after: retry_after.unwrap_or(DEFAULT_RETRY_AFTER),
        },
        other => SubmitError::Refused(Box::new(ErrorDto {
            detail: other.sentence(),
            ..ErrorDto::default()
        })),
    }
}

/// The sentence to show for a message that changed nothing.
pub fn refusal_sentence(error: &SubmitError) -> String {
    match error {
        SubmitError::Refused(body) => body.sentence().to_string(),
        SubmitError::NotSaved { retry_after } => Failure::busy(retry_after.as_secs()).sentence(),
        SubmitError::Unreachable => Failure::Unreachable.sentence(),
    }
}

#[cfg(target_arch = "wasm32")]
mod socket {
    use super::StreamEnd;
    use futures_util::StreamExt;
    use gloo_net::websocket::{Message, WebSocketError, futures::WebSocket};

    pub type Socket = WebSocket;

    pub async fn open(url: &str) -> Option<Socket> {
        WebSocket::open(url).ok()
    }

    /// The next text frame, or why there is none.
    pub async fn next(socket: &mut Socket) -> Result<String, StreamEnd> {
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => return Ok(text),
                Some(Ok(Message::Bytes(_))) => {}
                Some(Err(WebSocketError::ConnectionClose(event))) => {
                    return Err(StreamEnd::from_close_code(event.code));
                }
                // The browser reports a failed connection as an error and then
                // the close that says why.
                Some(Err(_)) => {}
                None => return Err(StreamEnd::Lost),
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod socket {
    use super::StreamEnd;
    use futures_util::StreamExt;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

    pub type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

    pub async fn open(url: &str) -> Option<Socket> {
        Some(tokio_tungstenite::connect_async(url).await.ok()?.0)
    }

    /// The next text frame, or why there is none.
    pub async fn next(socket: &mut Socket) -> Result<String, StreamEnd> {
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => return Ok(text.to_string()),
                Some(Ok(Message::Close(Some(frame)))) => {
                    return Err(StreamEnd::from_close_code(frame.code.into()));
                }
                Some(Ok(Message::Close(None))) | Some(Err(_)) | None => {
                    return Err(StreamEnd::Lost);
                }
                Some(Ok(_)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/4.4.3 *WebSocket*: `4404` and `4403` end the watching; every other
    /// close, the server's own `4500` and `1001` included, is retried.
    #[test]
    fn a_close_code_says_whether_to_come_back() {
        assert_eq!(StreamEnd::from_close_code(4404), StreamEnd::Removed);
        assert_eq!(StreamEnd::from_close_code(4403), StreamEnd::NotInGame);
        for code in [1000, 1001, 1006, 4401, 4500] {
            assert_eq!(StreamEnd::from_close_code(code), StreamEnd::Lost, "{code}");
        }
    }

    #[test]
    fn a_frame_is_read_and_an_unknown_one_is_skipped() {
        assert_eq!(
            read_frame(r#"{"kind":"game_removed","game_id":"g"}"#),
            Some(GameUpdate::GameRemoved(GameId("g".into())))
        );
        for unknown in [r#"{"kind":"from_the_future"}"#, "not json", ""] {
            assert_eq!(read_frame(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn each_way_a_message_fails_says_what_to_do() {
        for (failure, expected) in [
            (Failure::Unreachable, "Can't reach the server."),
            (
                Failure::Busy { retry_after: None },
                "The server is busy, so that did not happen. Try again in 1 second.",
            ),
            (
                Failure::busy(5),
                "The server is busy, so that did not happen. Try again in 5 seconds.",
            ),
            (
                Failure::said("QI is not a word.".into()),
                "QI is not a word.",
            ),
        ] {
            assert_eq!(refusal_sentence(&submit_error(failure)), expected);
        }
    }
}
