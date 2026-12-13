use super::*;
use crate::game_state::{Applied, PlayerLookup, Viewer};
use game_wire::{GameId, GameUpdate};
use tokio::sync::watch;

/// Sends a change to every open socket, as today's broadcasts do: the whole
/// game, unredacted, which each socket redacts to its own viewer (see
/// `stream_events`). **It publishes only what moved the version**; the Game
/// service calls it once a change is in the database, and never for an answer
/// that changed nothing or for a hide or a reminder, which no client is shown.
///
/// This is the old transport, which the served ui reads until the ui moves
/// onto [`updates_for`]; both are driven from the one place the Game service
/// publishes. The event's type here is the old envelope's: `GameFinished`
/// where the change ended the game (an abort too), `GameStarted` for the
/// start, otherwise `StateUpdated`.
pub(crate) fn publish(state: &AppState, applied: &Applied, game: &api::GameStateDto) {
    let ended = applied.finished.is_some() || matches!(applied.event, Some(GameEvent::Aborted));
    let game = game.clone();
    let event = if ended {
        GameEventDto::GameFinished { game }
    } else if matches!(applied.event, Some(GameEvent::Started)) {
        GameEventDto::GameStarted { game }
    } else {
        GameEventDto::StateUpdated { game }
    };
    let _ = state.events.send(event);
}

// ----- the watch channel of each game -------------------------------------------

/// What a game's `watch` channel holds (71-06, *How the Event stream uses
/// watch*): the latest value only, which a receiver that fell behind reads in
/// place of those it missed.
#[derive(Clone)]
pub(crate) enum Feed {
    /// Nothing has been published since the channel was made.
    Idle,
    /// The game as the last change left it, saved, and unredacted: each
    /// subscriber's [`GameSession::view_for`] redacts it.
    State(Arc<Published>),
    /// The game was deleted. Final: nothing follows it.
    Removed,
}

/// One published state of a game.
pub(crate) struct Published {
    pub(crate) version: i64,
    /// The game after the change. Never a game with an unsaved change: it is
    /// cloned under the lock once the save has succeeded.
    pub(crate) game: Arc<GameSession>,
    /// What the game shows of the accounts it mentions, read once for every
    /// viewer.
    pub(crate) players: PlayerLookup,
    /// The change that produced it, safe for any recipient; `None` for a
    /// change the wire has no event for.
    pub(crate) because: Option<api::game::GameEventDto>,
}

pub(crate) type Feeds = std::sync::Mutex<HashMap<String, watch::Sender<Feed>>>;

fn lock_feeds(feeds: &Feeds) -> std::sync::MutexGuard<'_, HashMap<String, watch::Sender<Feed>>> {
    // The map is changed in one statement at a time, so a panic elsewhere
    // leaves it whole.
    feeds
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Makes a game's channel, once.
pub(crate) fn open_feed(feeds: &Feeds, game_id: &str) {
    lock_feeds(feeds)
        .entry(game_id.to_string())
        .or_insert_with(|| watch::channel(Feed::Idle).0);
}

/// Marks a deleted game's channel `Removed` and drops it from the registry:
/// each receiver reads the mark, then the channel ends.
pub(crate) fn close_feed(feeds: &Feeds, game_id: &str) {
    if let Some(sender) = lock_feeds(feeds).remove(game_id) {
        sender.send_replace(Feed::Removed);
    }
}

impl AppState {
    /// Whether anybody is subscribed to the game's channel. Read under the
    /// game's write lock by the Game service, which then clones the game only
    /// if so.
    pub(crate) fn game_is_watched(&self, game_id: &str) -> bool {
        lock_feeds(&self.feeds)
            .get(game_id)
            .is_some_and(|sender| sender.receiver_count() > 0)
    }

    /// A receiver on the game's channel, which has already seen its current
    /// value; `None` for a game with no channel (none, or deleted).
    pub(crate) fn subscribe_feed(&self, game_id: &str) -> Option<watch::Receiver<Feed>> {
        lock_feeds(&self.feeds)
            .get(game_id)
            .map(watch::Sender::subscribe)
    }
}

/// Sends the game's channel what a change left. Called by the Game service
/// once the change is in the database and the lock is released, so two
/// changes may reach it out of order: **only a newer version replaces the
/// value**, and a deleted game's channel takes nothing. Sends nothing for a
/// game with no channel.
pub(crate) async fn publish_to_watchers(
    state: &AppState,
    applied: &Applied,
    game: Arc<GameSession>,
) {
    let players = lookup_players(state, &game).await;
    let published = Arc::new(Published {
        version: game.version(),
        because: applied.event.as_ref().and_then(|event| event.to_dto(&game)),
        game,
        players,
    });
    let feeds = lock_feeds(&state.feeds);
    if let Some(sender) = feeds.get(&published.game.id) {
        sender.send_if_modified(|feed| match feed {
            Feed::Removed => false,
            Feed::State(latest) if latest.version >= published.version => false,
            Feed::Idle | Feed::State(_) => {
                *feed = Feed::State(published.clone());
                true
            }
        });
    }
}

/// What a game shows of each account it mentions (71-05): the display name from
/// Accounts and the rating from Ratings. A name that cannot be read falls back
/// to the one the game itself recorded, and an account the game has no name
/// for is left out of the view's `players`.
pub(crate) async fn lookup_players(state: &AppState, game: &GameSession) -> PlayerLookup {
    let mut lookup = PlayerLookup::default();
    for id in game.mentioned_players() {
        let recorded = || {
            game.seats()
                .iter()
                .find(|seat| seat.player.as_ref() == Some(&id))
                .map(|seat| seat.display_name.clone())
                .or_else(|| {
                    game.messages
                        .iter()
                        .find(|message| message.player_id == id.0)
                        .map(|message| message.display_name.clone())
                })
        };
        let display_name = match persistence::get_player_by_id(&state.db, &id.0).await {
            Ok(Some(record)) => Some(record.display_name),
            Ok(None) => recorded(),
            Err(error) => {
                tracing::warn!(game_id = %game.id, %error, "a display name could not be read for a game's view");
                recorded()
            }
        };
        let Some(display_name) = display_name else {
            continue;
        };
        let current_rating = match stats::current_player_rating(&state.db, &id.0).await {
            Ok(rating) => Some(rating),
            Err(error) => {
                tracing::warn!(game_id = %game.id, %error, "a rating could not be read for a game's view");
                None
            }
        };
        lookup.insert(game_wire::PlayerRef {
            id,
            display_name,
            current_rating,
        });
    }
    lookup
}

/// What one account is told of one game, from the channel (71-06). Read with
/// [`GameUpdates::next`].
pub(crate) struct GameUpdates {
    feed: watch::Receiver<Feed>,
    feeds: Arc<Feeds>,
    game_id: String,
    viewer: Viewer,
    /// The version last yielded: a state at or below it is never yielded, so a
    /// receiver sees versions only forward.
    last_version: i64,
    opening: Option<GameUpdate>,
    ended: bool,
}

/// The updates one account is told of one game: **the game as it now is, then
/// each state after it** (71-06, *A subscription starts with the current
/// state*), each built with [`GameSession::view_for`] for this account, and
/// `GameRemoved` when the game is deleted, which ends them.
///
/// - The channel is joined before the game is read, so no change falls
///   between: a state the first view already includes is passed over by its
///   version.
/// - A receiver that fell behind reads the latest state and the version
///   jumps; its `because` is then `None`, which tells the client to rebuild
///   everything. The first view has none either.
/// - **A game with a change that could not be saved** (D69) is never shown as
///   it is in memory: it is reloaded first, and a reader whose reload failed is
///   told 503 until the stored row can be read. What is published was saved.
/// - An account with no seat in the game and not its creator is refused.
pub(crate) async fn updates_for(
    state: &AppState,
    game_id: &str,
    viewer: impl Into<Viewer>,
) -> Result<GameUpdates, ApiProblem> {
    let viewer: Viewer = viewer.into();
    let not_found = || ApiProblem::new(Reason::GameNotFound, "Game not found");
    let feed = state.subscribe_feed(game_id).ok_or_else(not_found)?;
    // `read_game` reloads a game a failed save left `unsaved`, so a reader
    // never sees a change that did not happen (D69). Where the reload fails
    // too, the stored row cannot be read, and the reader is told so: 503,
    // rather than the in-memory game, which is ahead of the database.
    let game = {
        let guard = state
            .read_saved_game(game_id)
            .await?
            .ok_or_else(not_found)?;
        Arc::new(GameSession::clone(&guard))
    };
    if viewer.access(&game) == ViewerAccess::Rejected {
        return Err(ApiProblem::new(
            Reason::NotInGame,
            "Only a player in this game can watch it live",
        ));
    }
    let players = lookup_players(state, &game).await;
    let view = game.view_as(Some(&viewer), &players).ok_or_else(|| {
        tracing::error!(game_id, "a game's variant is unknown to this build");
        ApiProblem::internal()
    })?;
    Ok(GameUpdates {
        feed,
        feeds: state.feeds.clone(),
        game_id: game_id.to_string(),
        viewer,
        last_version: view.version,
        opening: Some(GameUpdate::Game {
            view,
            because: None,
        }),
        ended: false,
    })
}

/// **The last subscriber to leave takes the published game with it** (71-06):
/// the channel holds a full clone of the game, which nothing reads once nobody
/// listens, so it is replaced with `Idle`. Done under the registry's lock,
/// which a subscriber and a publisher also take, so a subscriber that joins
/// after reads the game itself, and one that joined before is still counted.
impl Drop for GameUpdates {
    fn drop(&mut self) {
        if let Some(sender) = lock_feeds(&self.feeds).get(&self.game_id) {
            // This receiver is still counted: it is the last if it is alone.
            if sender.receiver_count() <= 1 {
                sender.send_if_modified(|feed| match feed {
                    Feed::State(_) => {
                        *feed = Feed::Idle;
                        true
                    }
                    Feed::Idle | Feed::Removed => false,
                });
            }
        }
    }
}

impl GameUpdates {
    /// The next update, waiting for it; `None` once the stream has ended: the
    /// game was removed (after `GameRemoved`), the account no longer has a
    /// place in it, or the server is stopping.
    pub(crate) async fn next(&mut self) -> Option<GameUpdate> {
        if let Some(opening) = self.opening.take() {
            return Some(opening);
        }
        while !self.ended {
            if self.feed.changed().await.is_err() {
                self.ended = true;
                return None;
            }
            let published = match &*self.feed.borrow_and_update() {
                Feed::Idle => continue,
                Feed::Removed => {
                    self.ended = true;
                    return Some(GameUpdate::GameRemoved(GameId(self.game_id.clone())));
                }
                Feed::State(published) if published.version > self.last_version => {
                    published.clone()
                }
                Feed::State(_) => continue,
            };
            // Tier follows the account's seat as the game now stands.
            if self.viewer.access(&published.game) == ViewerAccess::Rejected {
                self.ended = true;
                return None;
            }
            let Some(view) = published
                .game
                .view_as(Some(&self.viewer), &published.players)
            else {
                tracing::error!(game_id = %published.game.id, "a game's variant is unknown to this build");
                self.ended = true;
                return None;
            };
            let because = (published.version == self.last_version + 1)
                .then(|| published.because.clone())
                .flatten();
            self.last_version = published.version;
            return Some(GameUpdate::Game { view, because });
        }
        None
    }
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct EventsQuery {
    token: Option<String>,
}

/// Browsers' native `WebSocket` API can't set custom headers on the
/// handshake, so unlike every other endpoint the session token travels as
/// a query parameter here instead of `Authorization: Bearer` — see
/// `player_id_for_token`. Previously this endpoint had no auth check at
/// all: anyone who knew or guessed a `game_id`, logged in or not, could
/// connect and receive that game's full state, including every seat's
/// rack. Now it's gated by the same `resolve_viewer_access` rule as every
/// other game-state endpoint, and `stream_events` redacts each outgoing
/// event to this specific connection's resolved tier.
pub(crate) async fn game_events(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    Query(query): Query<EventsQuery>,
    websocket: WebSocketUpgrade,
) -> Result<Response, ApiProblem> {
    let had_token = query.token.is_some();
    let player_id = match query.token {
        Some(token) => player_id_for_token(&state, &token).await,
        None => None,
    };

    let access = {
        // A read guard: the access check changes nothing.
        let Some(game) = state.read_saved_game(&game_id).await? else {
            return Err(ApiProblem::new(Reason::GameNotFound, "Game not found"));
        };
        resolve_viewer_access(&game, player_id.as_deref())
    };
    if access == ViewerAccess::Rejected {
        // Split as the HTTP routes split it: 401 for no valid credential, 403
        // for a signed-in caller who is not in the game. A browser cannot read
        // a refused handshake's status, so the client treats both as a failed
        // connection.
        return Err(match (player_id, had_token) {
            (Some(_), _) => ApiProblem::new(
                Reason::NotInGame,
                "Only a player in this game can watch it live",
            ),
            (None, true) => {
                ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
            }
            (None, false) => ApiProblem::new(
                Reason::SignInRequired,
                "Sign in and be part of this game to watch it live",
            ),
        });
    }

    let events = state.events.subscribe();
    let deleted = state.deleted_games.subscribe();
    let shutdown = state.shutdown.subscribe();
    Ok(websocket.on_upgrade(move |socket| {
        stream_events(socket, game_id, access, events, deleted, shutdown)
    }))
}

/// Closes the socket with `code`: **4000 plus the HTTP status the failure
/// stands for** (docs/1.10 *Rules for every system*), or 1001 for the
/// server going away. The peer may already have gone, so the send is
/// best-effort.
async fn close_with(socket: &mut WebSocket, code: u16) {
    let _ = socket
        .send(Message::Close(Some(axum::extract::ws::CloseFrame {
            code,
            reason: "".into(),
        })))
        .await;
}

/// Close code for a failure of the server's own while sending.
pub(crate) const CLOSE_SERVER_ERROR: u16 = 4500;
/// Close code for a game deleted under the socket, as a read of it answers 404.
pub(crate) const CLOSE_GAME_DELETED: u16 = 4404;
/// Close code for the server stopping.
pub(crate) const CLOSE_GOING_AWAY: u16 = 1001;
/// How long the server waits, once it has told the sockets it is stopping, for
/// each to write its `1001` before the listener drains. A setting of the
/// WebSocket area: a close frame is one small write on a connection that is
/// already open, so half a second is long enough for the open sockets of one
/// instance, and short beside the platform's own grace period for a stop.
pub(crate) const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);

/// How many events the one broadcast channel holds for a socket that is
/// reading slowly; a socket that falls further behind is closed with `4500`
/// (the client reconnects for the current state). A setting of the WebSocket
/// area, listed in 4.4.1. Every game's every change goes through it, and a
/// game of engines alone is not paced, so a burst is a whole game's moves: at
/// most its placements, one a tile at the least, 104 for the largest bag (102
/// tiles and the blanks of the editions), with a pass or an exchange between
/// some. Two such games at once come to 208, rounded up to 256. A choice, not
/// a measurement: the channel holds `256` states of the games it carries, a
/// few tens of kilobytes each, which the 2-CPU host's memory carries
/// comfortably.
pub(crate) const EVENT_CHANNEL_CAPACITY: usize = 256;

/// `state.events` is a single broadcast channel shared by every game on the
/// server, not one per game — every subscriber sees every game's events
/// unless it filters, which this previously didn't do at all (the path's
/// `game_id` was captured but never used). That meant a socket opened for
/// one game silently received full state for every other game in progress
/// too. The client already discarded non-matching events, so this was
/// invisible in normal play, but the leak was real on the wire.
pub(crate) fn event_belongs_to_game(event: &GameEventDto, game_id: &str) -> bool {
    let game = match event {
        GameEventDto::StateUpdated { game }
        | GameEventDto::GameStarted { game }
        | GameEventDto::GameFinished { game } => game,
    };
    game.id == game_id
}

/// Redacts an event's embedded `GameStateDto` to `access`'s tier before
/// forwarding it to this specific connection. The broadcast itself always
/// carries the full, unredacted state (every HTTP handler broadcasts that
/// way too — see the "broadcast the unredacted dto" notes throughout this
/// file); redaction only ever happens at the point data actually leaves the
/// server to a specific caller, which for a WebSocket is here, per message,
/// not once at connection time.
pub(crate) fn redact_event(event: GameEventDto, access: &ViewerAccess) -> GameEventDto {
    match event {
        GameEventDto::StateUpdated { game } => GameEventDto::StateUpdated {
            game: redact_game_state(game, access),
        },
        GameEventDto::GameStarted { game } => GameEventDto::GameStarted {
            game: redact_game_state(game, access),
        },
        GameEventDto::GameFinished { game } => GameEventDto::GameFinished {
            game: redact_game_state(game, access),
        },
    }
}

pub(crate) async fn stream_events(
    mut socket: WebSocket,
    game_id: String,
    access: ViewerAccess,
    mut rx: broadcast::Receiver<GameEventDto>,
    mut deleted: broadcast::Receiver<String>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    // A socket upgraded after the stop was signalled subscribed to a value it
    // has already seen, so `changed()` would never fire for it: close it now.
    if *shutdown.borrow_and_update() {
        close_with(&mut socket, CLOSE_GOING_AWAY).await;
        return;
    }
    loop {
        let event = tokio::select! {
            _ = shutdown.changed() => {
                close_with(&mut socket, CLOSE_GOING_AWAY).await;
                return;
            }
            removed = deleted.recv() => {
                match removed {
                    Ok(id) if id == game_id => {
                        close_with(&mut socket, CLOSE_GAME_DELETED).await;
                        return;
                    }
                    // Another game's, or this receiver fell behind: keep
                    // listening; a game that is gone stays gone.
                    _ => continue,
                }
            }
            received = rx.recv() => match received {
                Ok(event) => event,
                // The sender is gone: every `AppState` has been dropped, so
                // the server is stopping.
                Err(broadcast::error::RecvError::Closed) => {
                    close_with(&mut socket, CLOSE_GOING_AWAY).await;
                    return;
                }
                // This socket fell behind the broadcast and missed events: a
                // failure of the server's, which the client answers by
                // reconnecting for the current state.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    tracing::warn!(game_id, "a WebSocket fell behind the broadcast; closing it");
                    close_with(&mut socket, CLOSE_SERVER_ERROR).await;
                    return;
                }
            },
        };
        if !event_belongs_to_game(&event, &game_id) {
            continue;
        }
        let event = redact_event(event, &access);

        let message = match serde_json::to_string(&event) {
            Ok(message) => message,
            Err(error) => {
                tracing::error!(game_id, %error, "a game event did not serialise; closing the socket");
                close_with(&mut socket, CLOSE_SERVER_ERROR).await;
                return;
            }
        };

        // A failed send is the peer's: it has gone, and there is nobody to tell.
        if socket.send(Message::Text(message.into())).await.is_err() {
            return;
        }
    }
}
