//! What the client holds, and the only code that changes it (71-07, *The
//! model*).
//!
//! [`Client`] is the signals and the handlers over them: a handler changes the
//! one thing it is about, and what is on the screen is worked out by
//! [`crate::state`]. Every state of a game the server sends, whether an answer
//! or a frame, goes through [`Client::on_server_state`].

use std::collections::{HashMap, HashSet};
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::task::Poll;

use api::PlayerSessionDto;
use api::game::{AcceptedDto, GameStateDto, GameSummaryDto, InvitationPreviewDto, OpenSeatDto};
use dioxus::core::{ScopeId, Task, spawn_forever};
use dioxus::prelude::*;
use game_wire::{
    GameId, GameLink, GameMessage, GameUpdate, GameView, PlayerId, SeatId, game_from_dto,
};
use rules_shared::{Alphabet, BoardState, Rack, TieredDictionary, VariantRules};

use crate::app::{Failure, get, mark_offline, post, sleep_ms};
use crate::components::games_panel::CustomGameSubmission;
use crate::compose::{RackTile, in_order, move_in_order, rack_tiles, shuffle};
use crate::link::{StreamEnd, WebLink, refusal_sentence, unreadable};
use crate::seats::{GameList, hide_messages, is_member};
use crate::state::{
    Composition, CompositionKey, Drawn, MOVE_HOLD_MS, Playback, Screen, SeatChoice, current_view,
    drop_ended, seats_held_by, seats_played_by, should_apply_update,
};

/// Delay between attempts to open a game's socket again.
const WEBSOCKET_RETRY_MS: u64 = 3000;

/// A tile being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drag {
    /// From the rack, by its place there.
    Rack(usize),
    /// From the square it was staged on.
    Staged(usize),
}

/// The client's state. Every field is a signal, so a copy is the same client.
#[derive(Clone, Copy, PartialEq)]
pub struct Client {
    pub server_url: Signal<String>,
    pub session: Signal<Option<PlayerSessionDto>>,
    pub games: Signal<GameList>,
    /// The game the player has open.
    selected: Signal<Option<GameId>>,
    /// The last state the server sent of the selected game. Written by
    /// `on_server_state` alone.
    cache: Signal<Option<GameView>>,
    /// The moves being composed, one for each game and seat.
    compositions: Signal<HashMap<CompositionKey, Composition>>,
    playback: Signal<Option<Playback>>,
    /// The task drawing moves one at a time, while there is one.
    stepping: Signal<Option<Task>>,
    /// The open game's socket is lost, or not yet open: moves may have been
    /// missed.
    is_cut_off: Signal<bool>,
    seat_choice: Signal<Option<SeatChoice>>,
    /// The order the player has put each rack in.
    rack_orders: Signal<HashMap<CompositionKey, Vec<usize>>>,
    chat_drafts: Signal<HashMap<GameId, String>>,
    pub drag: Signal<Option<Drag>>,
    /// By language, once fetched.
    pub dictionaries: Signal<HashMap<String, &'static TieredDictionary>>,
    dictionaries_asked_for: Signal<HashSet<String>>,
    /// The token each handler's work still to be done was asked for with, so
    /// that nobody waits for what the account before them asked for.
    requests: Signal<Vec<Option<String>>>,
    pub info_message: Signal<Option<String>>,
    pub error_message: Signal<Option<String>>,
}

/// A signal that a request may still write to after the component that made it
/// has gone: [`Client::run`]'s tasks outlive their caller, so what they write
/// belongs to the app as a whole.
pub fn use_held<T: 'static>(value: impl FnOnce() -> T) -> Signal<T> {
    use_hook(|| Signal::new_in_scope(value(), ScopeId::ROOT))
}

/// Makes the client.
pub fn use_client(server_url: impl FnOnce() -> String) -> Client {
    Client {
        server_url: use_held(server_url),
        session: use_held(|| None),
        games: use_held(GameList::default),
        selected: use_held(|| None),
        cache: use_held(|| None),
        compositions: use_held(HashMap::new),
        playback: use_held(|| None),
        stepping: use_held(|| None),
        is_cut_off: use_held(|| true),
        seat_choice: use_held(|| None),
        rack_orders: use_held(HashMap::new),
        chat_drafts: use_held(HashMap::new),
        drag: use_held(|| None),
        dictionaries: use_held(HashMap::new),
        dictionaries_asked_for: use_held(HashSet::new),
        requests: use_held(Vec::new),
        info_message: use_held(|| Some("Loading games from server...".to_string())),
        error_message: use_held(|| None),
    }
}

// ----- reading ----------------------------------------------------------------

impl Client {
    pub fn token(&self) -> Option<String> {
        self.session
            .read()
            .as_ref()
            .map(|session| session.session_token.clone())
    }

    pub fn viewer(&self) -> Option<PlayerId> {
        self.session
            .read()
            .as_ref()
            .map(|session| PlayerId(session.player_id.clone()))
    }

    /// Whether something the player asked for is still being done.
    pub fn is_loading(&self) -> bool {
        self.requests.read().contains(&self.token())
    }

    pub fn selected(&self) -> Option<GameId> {
        self.selected.read().clone()
    }

    /// The open game, once its state is here.
    pub fn view(&self) -> Option<GameView> {
        current_view(self.selected.read().as_ref(), self.cache.read().as_ref()).cloned()
    }

    /// What the screens show of the open game.
    pub fn screen(&self) -> Option<Screen> {
        let (selected, cache) = (self.selected.read(), self.cache.read());
        let view = current_view(selected.as_ref(), cache.as_ref())?;
        Some(Screen::new(
            view,
            self.viewer().as_ref(),
            self.seat_choice.read().as_ref(),
            self.playback.read().as_ref(),
            &self.compositions.read(),
        ))
    }

    /// A rack's tiles in the order the player has put them in.
    pub fn rack_in_order(&self, key: &CompositionKey, tiles: &[RackTile]) -> Vec<RackTile> {
        in_order(tiles, self.rack_orders.read().get(key))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server_url.peek())
    }
}

// ----- the server's states ----------------------------------------------------

impl Client {
    /// The one place a game's state enters the client. The server does not say
    /// what a lost socket missed, so a state that comes, however it comes,
    /// before the first of a new one is drawn whole.
    fn on_server_state(mut self, view: GameView) {
        let fresh = *self.is_cut_off.peek();
        let selected = self.selected.peek().clone();
        if should_apply_update(selected.as_ref(), self.cache.peek().as_ref(), &view) {
            self.cache.set(Some(view));
        } else if !fresh || selected.as_ref() != Some(&view.game_id) {
            return;
        }
        let Some(view) = self.cache.peek().clone() else {
            return;
        };
        let own = seats_held_by(&view, self.viewer().as_ref());
        let before = self.playback.peek().clone();
        let after = Playback::after(before.as_ref(), &view, &own, fresh);
        let drew_a_move = !fresh
            && before.is_some_and(|before| before.game == after.game && before.shown < after.shown);
        self.draw(&view, after);
        self.play_back(drew_a_move);
    }

    /// Changes how much of the game is drawn, and drops the compositions that
    /// no longer stand on the board it leaves.
    fn draw(mut self, view: &GameView, playback: Playback) {
        let board = Drawn::new(view, Some(&playback)).board;
        self.playback.set(Some(playback));
        self.compositions
            .with_mut(|compositions| drop_ended(view, &board, compositions));
    }

    /// Draws the moves still to be shown, one at a time, each held for
    /// `MOVE_HOLD_MS` before the next. `drew_a_move` says one has just been
    /// drawn, and its hold starts now, whatever was being held before it.
    fn play_back(mut self, drew_a_move: bool) {
        if let Some(stepping) = *self.stepping.peek() {
            if !drew_a_move {
                return;
            }
            stepping.cancel();
        } else if !drew_a_move && !self.step() {
            return;
        }
        let stepping = spawn_forever(async move {
            loop {
                sleep_ms(MOVE_HOLD_MS).await;
                if !self.step() {
                    break;
                }
            }
            self.stepping.set(None);
        });
        self.stepping.set(Some(stepping));
    }

    /// Draws the next move of the open game. Says whether there was one.
    fn step(self) -> bool {
        let view = current_view(self.selected.peek().as_ref(), self.cache.peek().as_ref()).cloned();
        let playback = self.playback.peek().clone();
        let (Some(view), Some(mut playback)) = (view, playback) else {
            return false;
        };
        if !playback.step(&view) {
            return false;
        }
        self.draw(&view, playback);
        true
    }

    /// Watches the open game until the task is dropped or the server says
    /// there is nothing more to watch.
    pub async fn watch(mut self, game: GameId, token: Option<String>) {
        let url = self.server_url.peek().clone();
        let mut link = WebLink::new(url, token, game.clone(), Alphabet::latin26());
        self.is_cut_off.set(true);
        loop {
            if link.subscribe().await.is_ok() {
                while let Ok(update) = link.on_event().await {
                    match update {
                        GameUpdate::Game { view, .. } => {
                            self.on_server_state(view);
                            self.is_cut_off.set(false);
                        }
                        GameUpdate::GameRemoved(removed) if removed == game => {
                            return self.leave(&game, "That game has been deleted.");
                        }
                        GameUpdate::GameRemoved(_) | GameUpdate::Seats(_) => {}
                    }
                }
            }
            match link.end() {
                StreamEnd::Removed => return self.leave(&game, "That game has been deleted."),
                StreamEnd::NotInGame => return self.leave(&game, "You are not in that game."),
                StreamEnd::Lost => {
                    self.is_cut_off.set(true);
                    mark_offline();
                }
            }
            sleep_ms(WEBSOCKET_RETRY_MS).await;
        }
    }

    /// Closes a game the player can no longer watch, and says why.
    fn leave(mut self, game: &GameId, why: &str) {
        if self.selected.peek().as_ref() == Some(game) {
            self.selected.set(None);
            self.error_message.set(Some(why.to_string()));
        }
        spawn_forever(async move {
            self.for_this_session(self.relist()).await;
        });
    }
}

// ----- the games --------------------------------------------------------------

impl Client {
    /// Runs a handler's requests, showing that it is working and then what
    /// went wrong, if anything did.
    fn run(mut self, work: impl Future<Output = Result<(), String>> + 'static) {
        // Not the calling component's own task: a page that closes itself on
        // success would cancel what is still to do.
        spawn_forever(async move {
            let asked_by = self.token_now();
            self.requests.push(asked_by.clone());
            self.error_message.set(None);
            if let Some(Err(error)) = self.for_this_session(work).await {
                self.error_message.set(Some(error));
            }
            self.requests.with_mut(|requests| {
                let done = requests.iter().position(|token| *token == asked_by);
                done.map(|index| requests.swap_remove(index));
            });
        });
    }

    /// Does the work for as long as the session that asked for it lasts. An
    /// answer that comes after signing out goes nowhere, and nothing more is
    /// sent: the next person's token is not the one that asked. `None` if the
    /// session ended first.
    pub async fn for_this_session<T>(self, work: impl Future<Output = T>) -> Option<T> {
        let asked_by = self.token_now();
        let mut work = pin!(work);
        poll_fn(move |context| {
            if self.token_now() != asked_by {
                return Poll::Ready(None);
            }
            work.as_mut().poll(context).map(Some)
        })
        .await
    }

    /// The token, for a task, which has nothing to draw again when it changes.
    pub fn token_now(&self) -> Option<String> {
        self.session
            .peek()
            .as_ref()
            .map(|session| session.session_token.clone())
    }

    /// Opens a game: its last known state at once if that is held, and its
    /// current one when it comes.
    pub fn select(mut self, game: GameId) {
        if self.selected.peek().as_ref() != Some(&game) {
            // A game just opened is drawn whole.
            self.playback.set(None);
            self.selected.set(Some(game.clone()));
        }
        self.run(async move {
            self.info_message.set(None);
            self.load_game(&game).await
        });
    }

    /// Opens a game whose state has just come in an answer.
    fn open(mut self, view: GameView) {
        if self.selected.peek().as_ref() != Some(&view.game_id) {
            self.playback.set(None);
            self.selected.set(Some(view.game_id.clone()));
        }
        self.info_message.set(None);
        self.on_server_state(view);
    }

    async fn load_game(mut self, game: &GameId) -> Result<(), String> {
        let token = self.token();
        let answer: Result<GameStateDto, Failure> =
            get(&self.url(&format!("/games/{}", game.0)), token.as_deref()).await;
        let view = answer.and_then(|dto| game_from_dto(&dto).map_err(|error| unreadable(&error)));
        match view {
            Ok(view) => {
                self.on_server_state(view);
                Ok(())
            }
            Err(_) if self.has_left(game) => Ok(()),
            Err(failure) => {
                // Only an answer that the game is not theirs to see closes it.
                // One the server could not give now may come next time.
                if matches!(failure, Failure::NotTheirs { .. }) {
                    self.selected.set(None);
                }
                Err(failure.sentence())
            }
        }
    }

    /// Whether the player has gone on to another game, whose screen is no place
    /// to say what went wrong in this one.
    fn has_left(&self, game: &GameId) -> bool {
        self.selected.peek().as_ref() != Some(game)
    }

    /// Reads the player's games and the seats anybody may take. The seats it
    /// could not read are left as they were.
    pub async fn load_games(mut self) -> Result<(), String> {
        let Some(token) = self.token() else {
            return Ok(());
        };
        let games: Vec<GameSummaryDto> = get(&self.url("/games"), Some(&token))
            .await
            .map_err(|failure: Failure| failure.sentence())?;
        let open: Result<Vec<OpenSeatDto>, Failure> =
            get(&self.url("/open-seats"), Some(&token)).await;
        // An answer for an account that has since signed out is not shown.
        if self.token_now().as_ref() != Some(&token) {
            return Ok(());
        }
        let mut list = GameList::new(&games, open.as_deref().unwrap_or_default());
        if open.is_err() {
            list.open_seats = self.games.peek().open_seats.clone();
        }
        if *self.games.peek() != list {
            self.games.set(list);
        }
        open.map(|_| ()).map_err(|failure| failure.sentence())
    }

    /// Reads the list again after something that may have changed it. What was
    /// asked for is done whether or not this can be read, so a failure is not
    /// reported as that one's; the list is read again before long anyway.
    async fn relist(self) {
        let _ = self.load_games().await;
    }

    /// Reads everything on the screen again: at the start, after signing in
    /// and after a reconnect. With no game open, opens the latest.
    pub async fn load(mut self) -> Result<(), String> {
        if self.token().is_none() {
            self.info_message
                .set(Some("Sign in to see your games.".to_string()));
            return Ok(());
        }
        // Part of the list may be missing, which stops no game being opened.
        let listed = self.load_games().await;
        let open = self.selected.peek().clone();
        let latest = self.games.peek().games.first().map(|game| game.id.clone());
        match (open, latest) {
            (Some(game), _) => {
                self.info_message.set(None);
                self.load_game(&game).await.and(listed)
            }
            (None, Some(game)) => {
                self.info_message.set(None);
                self.playback.set(None);
                self.selected.set(Some(game.clone()));
                self.load_game(&game).await.and(listed)
            }
            (None, None) => {
                listed?;
                self.info_message
                    .set(Some("No games yet. Create one to begin.".to_string()));
                Ok(())
            }
        }
    }

    /// Reads everything again after the server was out of reach.
    pub async fn reload_after_reconnect(mut self) {
        if let Some(Err(error)) = self.for_this_session(self.load()).await {
            self.error_message.set(Some(error));
        }
    }

    pub fn reload(self) {
        self.run(self.load());
    }

    pub fn refresh(self) {
        self.run(self.load_games());
    }

    /// Drops everything that belongs to the account whose session has ended,
    /// so that the next person to sign in on this device sees none of it.
    pub fn sign_out(mut self) {
        self.session.set(None);
        self.games.set(GameList::default());
        self.selected.set(None);
        self.cache.set(None);
        self.compositions.set(HashMap::new());
        self.playback.set(None);
        self.seat_choice.set(None);
        self.rack_orders.set(HashMap::new());
        self.chat_drafts.set(HashMap::new());
        self.drag.set(None);
    }

    pub fn create_game(self, submission: CustomGameSubmission) {
        self.run(async move {
            let request = api::CreateGameRequest {
                seats: submission.seats,
                seed: None,
                variant: submission.variant,
                language: None,
                board_layout: None,
                move_time_limit_seconds: submission.move_time_limit_seconds,
            };
            let created: GameStateDto =
                post(&self.url("/games"), self.token().as_deref(), &request)
                    .await
                    .map_err(|failure| failure.sentence())?;
            let view = game_from_dto(&created).map_err(|error| unreadable(&error).sentence())?;
            // Only now that the server has taken it: a refusal leaves the form
            // up with the values that caused it.
            let mut draft_open = submission.draft_open;
            draft_open.set(false);
            let game = view.game_id.clone();
            // Open before the start, so that the bots' moves are seen as they
            // are made, and listed, since the open game shows in its own row.
            self.open(view);
            self.relist().await;
            if submission.start_immediately {
                let started = match self.submit(&game, GameMessage::Start).await {
                    Err(_) if self.has_left(&game) => return Ok(()),
                    answer => answer?,
                };
                self.on_server_state(started);
                self.relist().await;
            }
            Ok(())
        });
    }
}

// ----- messages ---------------------------------------------------------------

impl Client {
    async fn submit(self, game: &GameId, message: GameMessage) -> Result<GameView, String> {
        // Only a tile's letter needs the alphabet, and only the open game has
        // tiles to send.
        let alphabet = self.cache.peek().as_ref().map_or_else(
            || VariantRules::official().alphabet,
            |view| view.variant.rules().alphabet,
        );
        let link = WebLink::new(
            self.server_url.peek().clone(),
            self.token(),
            game.clone(),
            alphabet,
        );
        link.submit(game.clone(), message)
            .await
            .map(|accepted| accepted.view)
            .map_err(|error| refusal_sentence(&error))
    }

    /// Sends a message about the open game.
    pub fn send(self, message: GameMessage) {
        let Some(game) = self.selected.peek().clone() else {
            return;
        };
        self.run(async move {
            let view = match self.submit(&game, message).await {
                Err(_) if self.has_left(&game) => return Ok(()),
                answer => answer?,
            };
            self.answered(view);
            self.relist().await;
            Ok(())
        });
    }

    /// Shows the game as an accepted message left it, or closes it where the
    /// message took the player out of it. The server closes the game's socket
    /// then too, maybe before this answer comes, and that is no error.
    fn answered(mut self, view: GameView) {
        if is_member(&view, self.viewer().as_ref()) {
            self.on_server_state(view);
        } else if self
            .selected
            .peek()
            .as_ref()
            .is_none_or(|open| *open == view.game_id)
        {
            self.selected.set(None);
            self.error_message.set(None);
        }
    }

    /// Takes a turn for a seat. A word that was played ends as any word does,
    /// when the board is drawn with its squares taken, so one started since is
    /// left alone.
    pub fn take_turn(mut self, key: CompositionKey, message: GameMessage) {
        let exchanged = matches!(message, GameMessage::Exchange { .. })
            .then(|| self.compositions.peek().get(&key).cloned())
            .flatten();
        self.run(async move {
            let view = match self.submit(&key.game, message).await {
                Err(_) if self.has_left(&key.game) => return Ok(()),
                answer => answer?,
            };
            // The tiles drawn may be the letters given back, so the rack does
            // not show that the choice is spent.
            self.compositions.with_mut(|all| {
                if exchanged.is_some() && all.get(&key) == exchanged.as_ref() {
                    all.remove(&key);
                }
            });
            self.info_message.set(None);
            self.on_server_state(view);
            self.relist().await;
            Ok(())
        });
    }

    /// Sends what the player has typed about the open game. Chat is not held up
    /// by, and does not hold up, anything else. What the server does not take
    /// goes back to be sent again, before anything typed since.
    pub fn chat(mut self) {
        let Some(game) = self.selected.peek().clone() else {
            return;
        };
        let body = self.chat_draft(&game).trim().to_string();
        if body.is_empty() {
            return;
        }
        self.set_chat_draft(&game, String::new());
        spawn_forever(async move {
            self.error_message.set(None);
            let sent = self.submit(&game, GameMessage::ChatPosted { body: body.clone() });
            match self.for_this_session(sent).await {
                Some(Ok(view)) => self.on_server_state(view),
                Some(Err(error)) => {
                    let since = self.chat_draft(&game);
                    let unsent = if since.is_empty() {
                        body
                    } else {
                        format!("{body} {since}")
                    };
                    self.set_chat_draft(&game, unsent);
                    if !self.has_left(&game) {
                        self.error_message.set(Some(error));
                    }
                }
                None => {}
            }
        });
    }

    /// What the player has typed to say about a game and not sent.
    pub fn chat_draft(&self, game: &GameId) -> String {
        self.chat_drafts
            .read()
            .get(game)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_chat_draft(mut self, game: &GameId, draft: String) {
        self.chat_drafts
            .with_mut(|drafts| drafts.insert(game.clone(), draft));
    }

    /// Takes a seat, and opens its game.
    pub fn accept(self, game: GameId, seat: SeatId) {
        self.run(async move { self.accepted(&game, seat).await });
    }

    async fn accepted(self, game: &GameId, seat: SeatId) -> Result<(), String> {
        let taken = self
            .submit(game, GameMessage::InvitationAccepted { seat })
            .await;
        // Read again whether or not it was had: a seat somebody else took
        // should go from the list.
        if let Ok(view) = &taken {
            self.open(view.clone());
        }
        self.relist().await;
        taken.map(|_| ())
    }

    pub fn decline(self, game: GameId, seat: SeatId) {
        self.run(async move {
            let view = self
                .submit(&game, GameMessage::InvitationDeclined { seat })
                .await?;
            self.answered(view);
            self.relist().await;
            Ok(())
        });
    }

    /// Takes a game the player is done with off their list, and closes it if it is
    /// open.
    pub fn hide(mut self, view: GameView) {
        let Some(viewer) = self.viewer() else { return };
        self.run(async move {
            for message in hide_messages(&view, &viewer) {
                self.submit(&view.game_id, message).await?;
            }
            if self.selected.peek().as_ref() == Some(&view.game_id) {
                self.selected.set(None);
            }
            self.relist().await;
            Ok(())
        });
    }

    /// Claims an invitation's link, which makes the seat the visitor's to
    /// answer and answers nothing (INV-5). Says which seat of which game, which
    /// the link's preview knows and the claimed game does not: another of its
    /// seats may be waiting for the same player.
    async fn claim(self, invitation: &str) -> Result<(GameId, SeatId), String> {
        let _: AcceptedDto = post(
            &self.url(&format!("/invitations/{invitation}/claim")),
            self.token().as_deref(),
            &(),
        )
        .await
        .map_err(|failure| failure.sentence())?;
        match self
            .preview(invitation)
            .await
            .map_err(|failure| failure.sentence())?
        {
            InvitationPreviewDto::Yours { game_id, seat } => Ok((GameId(game_id), SeatId(seat))),
            _ => Err("This invitation is no longer available.".to_string()),
        }
    }

    /// What an invitation's link is for this visitor, signed in or not.
    pub async fn preview(self, invitation: &str) -> Result<InvitationPreviewDto, Failure> {
        get(
            &self.url(&format!("/invitations/{invitation}/preview")),
            self.token_now().as_deref(),
        )
        .await
    }

    /// A game's state, for something other than the open game.
    pub async fn read_game(self, game: &GameId) -> Result<GameView, Failure> {
        let answer: Result<GameStateDto, Failure> = get(
            &self.url(&format!("/games/{}", game.0)),
            self.token_now().as_deref(),
        )
        .await;
        answer.and_then(|dto| game_from_dto(&dto).map_err(|error| unreadable(&error)))
    }

    /// Answers the invitation behind a link, claiming the link first if it is
    /// not yet the player's. `on_claimed` is told the seat once it is theirs,
    /// so that an answer which then fails can be given again; `on_done` runs
    /// once the whole answer is in.
    pub fn answer_link(
        self,
        link: Link,
        answer: LinkAnswer,
        on_claimed: impl FnOnce(GameId, SeatId) + 'static,
        on_done: impl FnOnce() + 'static,
    ) {
        self.run(async move {
            let (game, seat) = match link {
                Link::Claimed(game, seat) => (game, seat),
                Link::Unclaimed(invitation) => {
                    let (game, seat) = self.claim(&invitation).await?;
                    on_claimed(game.clone(), seat);
                    (game, seat)
                }
            };
            match answer {
                LinkAnswer::Accept => self.accepted(&game, seat).await?,
                LinkAnswer::Decline => {
                    let view = self
                        .submit(&game, GameMessage::InvitationDeclined { seat })
                        .await?;
                    self.answered(view);
                    self.relist().await;
                }
                LinkAnswer::Later => self.relist().await,
            }
            on_done();
            Ok(())
        });
    }
}

/// The invitation behind a link, before and after it is the player's.
#[derive(Debug, Clone, PartialEq)]
pub enum Link {
    Unclaimed(String),
    Claimed(GameId, SeatId),
}

/// What a visitor says to the invitation behind a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkAnswer {
    Accept,
    Decline,
    /// It waits in their list of invitations.
    Later,
}

// ----- composing --------------------------------------------------------------

impl Client {
    /// Changes the move the player is composing: the open game's, for the seat
    /// they are acting for.
    pub fn compose(mut self, change: impl FnOnce(&mut Composition, &BoardState, &Rack)) {
        let Some(screen) = self.screen() else { return };
        let (Some(key), Some(rack)) = (screen.key.clone(), screen.rack().copied()) else {
            return;
        };
        let mut composition = screen.composition;
        change(&mut composition, &screen.drawn.board, &rack);
        self.compositions.with_mut(|compositions| {
            if composition == Composition::default() {
                compositions.remove(&key);
            } else {
                compositions.insert(key, composition);
            }
        });
        // What the last attempt said is about an arrangement that is gone.
        self.error_message.set(None);
        self.info_message.set(None);
    }

    /// Picks which of their seats a player acts for.
    pub fn choose_seat(mut self, seat: u8) {
        if let Some(view) = self.view() {
            self.seat_choice.set(Some(SeatChoice {
                game: view.game_id.clone(),
                seat,
                moves: view.moves.len(),
                on_turn: view.current_seat,
                own: seats_played_by(&view, self.viewer().as_ref()),
            }));
        }
    }

    fn reorder(mut self, change: impl FnOnce(&mut Vec<usize>)) {
        let Some(screen) = self.screen() else { return };
        let (Some(key), Some(rack)) = (screen.key.clone(), screen.rack()) else {
            return;
        };
        let tiles = self.rack_in_order(&key, &rack_tiles(rack, &[]));
        let mut order = tiles.iter().map(|tile| tile.id).collect();
        change(&mut order);
        self.rack_orders
            .with_mut(|orders| orders.insert(key, order));
    }

    pub fn shuffle_rack(self) {
        self.reorder(|order| shuffle(order));
    }

    pub fn move_rack_tile(self, dragged: usize, target: usize) {
        self.reorder(|order| move_in_order(order, dragged, target));
    }

    /// Fetches the word list a game's preview checks against, once for each
    /// language.
    pub fn need_dictionary(mut self, language: String) {
        if !self
            .dictionaries_asked_for
            .with_mut(|asked| asked.insert(language.clone()))
        {
            return;
        }
        let (url, token) = (self.server_url.peek().clone(), self.token());
        spawn_forever(async move {
            match crate::app::load_client_dictionary(&url, &language, token).await {
                Some(dictionary) => self
                    .dictionaries
                    .with_mut(|known| known.insert(language, dictionary)),
                // Asked again when the next game in this language is opened.
                None => {
                    self.dictionaries_asked_for
                        .with_mut(|asked| asked.remove(&language));
                    None
                }
            };
        });
    }
}
