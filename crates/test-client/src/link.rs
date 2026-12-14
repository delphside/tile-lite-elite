//! `ExternalLink`: `game_wire::GameLink` over HTTP and the game's WebSocket
//! (71-05, *The interface layer*; 71-05b, *The envelope*).
//!
//! A message is turned into the api's own `GameMessageDto` by `game-wire` and
//! posted to the messages route; a frame is the api's `ServerMessageDto`, read
//! back into a `GameUpdate`, one to one, so neither direction has a DTO of its
//! own. Sign-in belongs to the link: it is built from a [`Session`], which is
//! what a sign-in gives, so the `Bot<L>` on top of it never signs in.
//!
//! The server has one socket for each game, `/games/{game_id}/events`, which
//! carries `State` and `GameRemoved` frames for the account's own view of that
//! game. A link may hold several, one per game, and tells its updates from
//! them in the order each socket gave them. There is no socket for the
//! account's list of seats yet (71-05b leaves which one carries `Seats` to
//! #10), so a link is scoped to the games it subscribes to, and never yields
//! `GameUpdate::Seats`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use api::game::{AcceptedDto, GameStateDto, ServerMessageDto};
use futures_util::StreamExt;
use game_wire::{
    Accepted, ErrorDto, GameId, GameLink, GameMessage, GameUpdate, LinkError, SubmitError, Variant,
    accepted_from_dto, game_from_dto, message_to_dto, update_from_dto,
};
use rules_shared::{Alphabet, VariantRules};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{self, Message};

use crate::session::{Session, synthetic};

/// Why a game's stream ended, as the close frame says (docs/1.10: 4000 plus
/// the HTTP status the failure stands for, or 1001 for the server stopping).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnd {
    /// 4404: the game was deleted; `GameRemoved` came first.
    Removed,
    /// 4403: the account no longer has a place in the game.
    NotInGame,
    /// 4500: the server failed while sending.
    ServerError,
    /// 1001: the server is stopping.
    GoingAway,
    /// Any other close code.
    Other(u16),
    /// The connection ended with no close frame.
    Dropped,
    /// A frame came that this build cannot read.
    Unreadable,
}

impl StreamEnd {
    /// What a close frame's code says; `None` is no frame at all.
    pub fn from_close_code(code: Option<u16>) -> Self {
        match code {
            Some(4404) => Self::Removed,
            Some(4403) => Self::NotInGame,
            Some(4500) => Self::ServerError,
            Some(1001) => Self::GoingAway,
            Some(other) => Self::Other(other),
            None => Self::Dropped,
        }
    }
}

/// Why a game's socket could not be opened.
#[derive(Debug, Clone, PartialEq)]
pub enum SubscribeError {
    Unreachable,
    /// The handshake was refused, with the body a route would have answered.
    Refused(Box<ErrorDto>),
}

/// What a reader task hands the link.
// An update is received, read and dropped, never held in bulk.
#[allow(clippy::large_enum_variant)]
enum Told {
    Update(GameUpdate),
    /// That game's stream is over; the reason is in `ends`.
    Ended,
}

type Variants = Arc<Mutex<HashMap<GameId, Variant>>>;
type Ends = Arc<Mutex<HashMap<GameId, StreamEnd>>>;

pub struct ExternalLink {
    session: Arc<Session>,
    told: mpsc::UnboundedReceiver<Told>,
    sender: mpsc::UnboundedSender<Told>,
    /// Streams subscribed to and not yet seen to end.
    open: usize,
    ends: Ends,
    /// The edition of each game seen, which a move's letters are read in.
    variants: Variants,
}

impl ExternalLink {
    /// A link on a signed-in session: no game yet, so `on_event` says
    /// `Closed` until one is subscribed to.
    pub fn new(session: Arc<Session>) -> Self {
        let (sender, told) = mpsc::unbounded_channel();
        Self {
            session,
            told,
            sender,
            open: 0,
            ends: Arc::default(),
            variants: Arc::default(),
        }
    }

    /// Signs in through the server's sign-in route and builds the link on
    /// what it gave.
    pub async fn sign_in(
        endpoint: &crate::Endpoint,
        display_name: &str,
        password: &str,
    ) -> Result<Self, crate::SignInError> {
        Ok(Self::new(
            Session::sign_in(endpoint, display_name, password).await?,
        ))
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// Opens the game's socket. The server's first frame is the game as it is
    /// now, then each state after it. An account with no place in the game is
    /// refused here (403), as it is on the HTTP read.
    pub async fn subscribe(&mut self, game: &GameId) -> Result<(), SubscribeError> {
        let endpoint = self.session.endpoint();
        let url = endpoint.websocket_url(&format!(
            "/games/{}/events?token={}",
            game.0,
            self.session.token()
        ));
        let mut request = tungstenite::client::IntoClientRequest::into_client_request(url)
            .map_err(|_| SubscribeError::Unreachable)?;
        if let Some(address) = endpoint.forwarded_for
            && let Ok(value) = address.to_string().parse()
        {
            request.headers_mut().insert("x-forwarded-for", value);
        }
        let (stream, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|error| match error {
                tungstenite::Error::Http(response) => {
                    let status = response.status().as_u16();
                    let body = response
                        .body()
                        .as_deref()
                        .and_then(|bytes| serde_json::from_slice::<ErrorDto>(bytes).ok())
                        .unwrap_or_else(|| synthetic(status, "the handshake was refused"));
                    SubscribeError::Refused(Box::new(body))
                }
                _ => SubscribeError::Unreachable,
            })?;
        self.ends.lock().unwrap().remove(game);
        self.open += 1;
        tokio::spawn(read_frames(
            stream,
            game.clone(),
            self.sender.clone(),
            self.ends.clone(),
            self.variants.clone(),
        ));
        Ok(())
    }

    /// Why the game's stream ended, once `on_event` has said so.
    pub fn end_of(&self, game: &GameId) -> Option<StreamEnd> {
        self.ends.lock().unwrap().get(game).copied()
    }

    /// The alphabet a message's tiles are written in. Only a placement and an
    /// exchange carry tiles; any other message is converted with the default
    /// edition's, which it never reads.
    async fn alphabet_for(
        &self,
        game_id: &GameId,
        message: &GameMessage,
    ) -> Result<Alphabet, SubmitError> {
        if !matches!(
            message,
            GameMessage::Place { .. } | GameMessage::Exchange { .. }
        ) {
            return Ok(VariantRules::official().alphabet);
        }
        let known = self.variants.lock().unwrap().get(game_id).cloned();
        let variant = match known {
            Some(variant) => variant,
            None => {
                let dto: GameStateDto = self.session.get(&format!("/games/{}", game_id.0)).await?;
                let view = game_from_dto(&dto).map_err(unreadable)?;
                self.variants
                    .lock()
                    .unwrap()
                    .insert(game_id.clone(), view.variant.clone());
                view.variant
            }
        };
        Ok(variant.rules().alphabet)
    }
}

fn unreadable(error: game_wire::WireError) -> SubmitError {
    SubmitError::Refused(Box::new(synthetic(
        0,
        &format!("the server sent a game this build cannot read: {error}"),
    )))
}

impl GameLink for ExternalLink {
    /// The next update of any game subscribed to. A game whose stream ends is
    /// dropped from the link, and the link is `Closed` once none is left.
    /// Cancelling the call loses nothing: a frame is taken only when it is
    /// returned.
    async fn on_event(&mut self) -> Result<GameUpdate, LinkError> {
        loop {
            if self.open == 0 {
                return Err(LinkError::Closed);
            }
            match self.told.recv().await {
                Some(Told::Update(update)) => return Ok(update),
                Some(Told::Ended) => self.open -= 1,
                None => return Err(LinkError::Closed),
            }
        }
    }

    async fn submit(&self, game_id: GameId, message: GameMessage) -> Result<Accepted, SubmitError> {
        let alphabet = self.alphabet_for(&game_id, &message).await?;
        let dto = message_to_dto(&message, &alphabet);
        let answer: AcceptedDto = self
            .session
            .post(&format!("/games/{}/messages", game_id.0), &dto)
            .await?;
        let accepted = accepted_from_dto(&answer).map_err(unreadable)?;
        self.variants
            .lock()
            .unwrap()
            .insert(game_id, accepted.view.variant.clone());
        Ok(accepted)
    }
}

/// One game's socket, read until it ends: each text frame is a
/// `ServerMessageDto`, one `GameUpdate`; the close frame's code is why it
/// ended.
async fn read_frames(
    mut stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    game: GameId,
    told: mpsc::UnboundedSender<Told>,
    ends: Ends,
    variants: Variants,
) {
    let end = loop {
        match stream.next().await {
            Some(Ok(Message::Text(text))) => {
                let update = serde_json::from_str::<ServerMessageDto>(&text)
                    .ok()
                    .and_then(|frame| update_from_dto(frame).ok());
                let Some(update) = update else {
                    break StreamEnd::Unreadable;
                };
                if let GameUpdate::Game { view, .. } = &update {
                    variants
                        .lock()
                        .unwrap()
                        .insert(view.game_id.clone(), view.variant.clone());
                }
                if told.send(Told::Update(update)).is_err() {
                    return; // the link is gone
                }
            }
            Some(Ok(Message::Close(frame))) => {
                break StreamEnd::from_close_code(frame.map(|frame| u16::from(frame.code)));
            }
            // Pings are answered by the library; nothing else is sent.
            Some(Ok(_)) => {}
            Some(Err(_)) | None => break StreamEnd::Dropped,
        }
    };
    ends.lock().unwrap().insert(game, end);
    let _ = told.send(Told::Ended);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 71-05's close codes, each the end of its game's stream (docs/1.10: 4000
    /// plus the HTTP status, 1001 for going away).
    #[test]
    fn each_close_code_is_the_end_it_names() {
        assert_eq!(StreamEnd::from_close_code(Some(4403)), StreamEnd::NotInGame);
        assert_eq!(StreamEnd::from_close_code(Some(4404)), StreamEnd::Removed);
        assert_eq!(
            StreamEnd::from_close_code(Some(4500)),
            StreamEnd::ServerError
        );
        assert_eq!(StreamEnd::from_close_code(Some(1001)), StreamEnd::GoingAway);
        assert_eq!(
            StreamEnd::from_close_code(Some(4401)),
            StreamEnd::Other(4401)
        );
        assert_eq!(StreamEnd::from_close_code(None), StreamEnd::Dropped);
    }

    #[test]
    fn a_websocket_url_follows_the_servers_scheme() {
        let plain = crate::Endpoint::new("http://127.0.0.1:3000/");
        assert_eq!(plain.websocket_url("/a"), "ws://127.0.0.1:3000/a");
        let secure = crate::Endpoint::new("https://rehearsal.example");
        assert_eq!(secure.websocket_url("/a"), "wss://rehearsal.example/a");
    }
}
