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

use api::game::{
    GameStateDto, GameSummaryDto, InvitationAcceptedDto, InvitationPreviewDto, OpenSeatDto,
};
use api::{EngineProfileDto, PlayerSessionDto};
use dioxus::core::{ScopeId, Task, spawn_forever};
use dioxus::prelude::*;
use game_wire::{
    GameId, GameLink, GameMessage, GameStatus, GameUpdate, GameView, NewSeat, PlayerId, SeatId,
    game_from_dto,
};
use rules_shared::{Alphabet, BoardState, Rack, TieredDictionary, VariantRules};

use crate::app::{Failure, get, mark_offline, post, post_for_text, sleep_ms};
use crate::compose::{RackTile, in_order, move_in_order, rack_tiles, shuffle};
use crate::link::{StreamEnd, WebLink, refusal_sentence, unreadable};
use crate::local_storage;
use crate::new_game::{
    ANSWER_LOST, AddRows, AddedSeat, Asked, DEFAULT_ENGINE_ID, NewGame, Stage, local_seat,
};
use crate::new_games::{self, NewGameId, NewGames};
use crate::seats::{GameList, hide_messages, is_member, is_only_invited};
use crate::state::{
    Composition, CompositionKey, Drawn, MOVE_HOLD_MS, Playback, Screen, SeatChoice, current_view,
    drop_ended, seats_held_by, seats_played_by, should_apply_update,
};
use crate::terms::{Term, TermsDraft, is_done};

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
    /// Changed by `change_new_games`, which keeps them for a reload.
    new_games: Signal<NewGames>,
    /// Each game's rows for adding a seat, which outlive the game's being open,
    /// as an answer may come later.
    add_rows: Signal<HashMap<GameId, AddRows>>,
    /// The terms chosen for the open game and not sent.
    terms: Signal<TermsDraft>,
    /// The bots to choose from, by engine and name, as the server lists them.
    pub bots: Signal<Vec<(String, String)>>,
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
        new_games: use_held(NewGames::default),
        add_rows: use_held(HashMap::new),
        terms: use_held(TermsDraft::default),
        bots: use_held(|| vec![(DEFAULT_ENGINE_ID.to_string(), "Greedy".to_string())]),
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

    /// The game being set up in the panel at the top of the list, if one is:
    /// one that exists is there for as long as it is open and has not started.
    pub fn new_game(&self) -> Option<(NewGameId, NewGame)> {
        let games = self.new_games.read();
        let (id, new_game) = games.in_panel()?;
        let is_set_up_here = match &new_game.stage {
            Stage::Local | Stage::Sending(_) => true,
            Stage::Created(game) => self
                .view()
                .is_some_and(|view| view.game_id == *game && view.status == GameStatus::Waiting),
        };
        is_set_up_here.then(|| (id, new_game.clone()))
    }

    /// The new games that are not in the panel.
    pub fn new_games_listed(&self) -> Vec<(NewGameId, NewGame)> {
        self.new_games.read().listed().cloned().collect()
    }

    fn viewer_now(&self) -> Option<PlayerId> {
        self.session
            .peek()
            .as_ref()
            .map(|session| PlayerId(session.player_id.clone()))
    }

    fn display_name_now(&self) -> String {
        self.session
            .peek()
            .as_ref()
            .map(|session| session.display_name.clone())
            .unwrap_or_default()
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

    /// Closes a game the player can no longer watch, and says why. An
    /// invitation taken back, by itself or with the whole game, is nothing gone
    /// wrong, so then the game just goes.
    fn leave(mut self, game: &GameId, why: &str) {
        if !self.has_left(game) {
            let was_invited = self.cache.peek().as_ref().is_some_and(|view| {
                view.game_id == *game && is_only_invited(view, self.viewer_now().as_ref())
            });
            self.turn_to(None);
            if !was_invited {
                self.error_message.set(Some(why.to_string()));
            }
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

    /// Changes which game is open. That puts away the new game's panel, unless
    /// what is opened is the game set up there.
    fn turn_to(mut self, game: Option<GameId>) {
        self.change_new_games(|games| games.opened(game.as_ref()));
        if *self.selected.peek() != game {
            // A game just opened is drawn whole.
            self.playback.set(None);
            self.terms.set(TermsDraft::default());
            self.selected.set(game);
        }
    }

    /// Opens a game: its last known state at once if that is held, and its
    /// current one when it comes.
    pub fn select(mut self, game: GameId) {
        self.turn_to(Some(game.clone()));
        self.run(async move {
            self.info_message.set(None);
            self.load_game(&game).await
        });
    }

    /// Opens a game whose state has just come in an answer.
    fn open(mut self, view: GameView) {
        self.turn_to(Some(view.game_id.clone()));
        self.info_message.set(None);
        self.on_server_state(view);
    }

    async fn load_game(self, game: &GameId) -> Result<(), String> {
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
                    self.turn_to(None);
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

    /// Whether the game is the open one and is no longer waiting for players.
    fn has_started(&self, game: &GameId) -> bool {
        // The last game's state is held until a game just opened is loaded.
        !self.has_left(game)
            && self
                .cache
                .peek()
                .as_ref()
                .is_some_and(|view| view.game_id == *game && view.status != GameStatus::Waiting)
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
    /// and after a reconnect. With no game open, opens the latest, unless one is
    /// in the panel, which opening another would put away.
    pub async fn load(mut self) -> Result<(), String> {
        if self.token().is_none() {
            self.info_message
                .set(Some("Sign in to see your games.".to_string()));
            return Ok(());
        }
        // Nothing else waits for this.
        spawn_forever(async move {
            self.for_this_session(self.load_bots()).await;
        });
        let was_listed = self
            .selected
            .peek()
            .clone()
            .filter(|game| self.is_listed(game));
        // Part of the list may be missing, which stops no game being opened.
        let listed = self.load_games().await;
        let open = self.selected.peek().clone();
        let latest = self.games.peek().games.first().map(|game| game.id.clone());
        match (open, latest) {
            (Some(game), _) => {
                self.info_message.set(None);
                let read = self.load_game(&game).await;
                // Removed by a message whose answer was lost with the connection.
                // One that was not listed was opened by its link, and stays.
                let is_unlisted = was_listed.as_ref() == Some(&game) && !self.is_listed(&game);
                if listed.is_ok() && is_unlisted && self.is_over(&game) {
                    self.turn_to(None);
                }
                read.and(listed)
            }
            (None, Some(_)) if self.new_games.peek().in_panel().is_some() => {
                self.info_message.set(None);
                listed
            }
            (None, Some(game)) => {
                self.info_message.set(None);
                self.turn_to(Some(game.clone()));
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

    /// Whether the game is the open one and is over.
    fn is_over(&self, game: &GameId) -> bool {
        !self.has_left(game)
            && self
                .cache
                .peek()
                .as_ref()
                .is_some_and(|view| view.game_id == *game && view.status.is_over())
    }

    /// Whether the game is in the player's list as last read.
    fn is_listed(&self, game: &GameId) -> bool {
        self.games.peek().games.iter().any(|row| row.id == *game)
    }

    /// Reads which bots there are to play with. The ones known stay where they
    /// cannot be read.
    async fn load_bots(mut self) {
        let listed: Result<Vec<EngineProfileDto>, Failure> = get(&self.url("/engines"), None).await;
        let bots: Vec<_> = listed
            .into_iter()
            .flatten()
            .map(|engine| (engine.id, engine.name))
            .collect();
        if !bots.is_empty() && *self.bots.peek() != bots {
            self.bots.set(bots);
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
        self.new_games.set(NewGames::default());
        self.add_rows.set(HashMap::new());
        self.terms.set(TermsDraft::default());
        self.cache.set(None);
        self.compositions.set(HashMap::new());
        self.playback.set(None);
        self.seat_choice.set(None);
        self.rack_orders.set(HashMap::new());
        self.chat_drafts.set(HashMap::new());
        self.drag.set(None);
    }
}

// ----- a new game -------------------------------------------------------------

/// Which game's rows that add a seat: those of a game that exists, or of a new
/// one.
#[derive(Clone, PartialEq)]
pub enum SetUp {
    Game(GameId),
    NewGame(NewGameId),
}

impl Client {
    pub fn add_rows(&self, of: &SetUp) -> AddRows {
        match of {
            SetUp::Game(game) => self.add_rows.read().get(game).cloned(),
            SetUp::NewGame(id) => {
                let games = self.new_games.read();
                games.get(*id).map(|game| game.rows.clone())
            }
        }
        .unwrap_or_default()
    }

    pub fn change_add_rows(mut self, of: &SetUp, change: impl FnOnce(&mut AddRows)) {
        match of {
            SetUp::Game(game) => self
                .add_rows
                .with_mut(|rows| change(rows.entry(game.clone()).or_default())),
            SetUp::NewGame(id) => self.change_new_games(|games| {
                if let Some(game) = games.get_mut(*id) {
                    change(&mut game.rows);
                }
            }),
        }
    }

    /// The seat a row asks for, or `None` while it does not say who for.
    pub fn seat_asked_for(&self, of: &SetUp, row: AddedSeat) -> Option<NewSeat> {
        let rows = self.add_rows(of);
        match rows.typed(row) {
            "" if row == AddedSeat::Bot => row.new_seat(&self.bots.read().first()?.0),
            typed => row.new_seat(typed),
        }
    }

    /// Changes the new games, and keeps them as they then are for a reload.
    fn change_new_games(mut self, change: impl FnOnce(&mut NewGames)) {
        self.new_games.with_mut(change);
        if let Some(PlayerId(player)) = self.viewer_now() {
            let kept = new_games::to_keep(&player, &self.new_games.peek());
            local_storage::save_new_games(kept.as_deref());
        }
    }

    /// Takes back the new games that this player had before the page was loaded
    /// again. Any that are somebody else's go, as all do with nobody signed in.
    pub fn take_back_new_games(mut self) {
        let Some(PlayerId(player)) = self.viewer_now() else {
            return local_storage::save_new_games(None);
        };
        let kept = local_storage::load_new_games()
            .and_then(|kept| new_games::taken_back(&kept, &player))
            .unwrap_or_default();
        self.new_games.set(kept);
        self.change_new_games(|_| {});
    }

    /// Opens the panel on a new game, which only the page knows of yet.
    pub fn set_up(self, game: NewGame) {
        self.change_new_games(|games| games.begin(game));
    }

    /// Puts a new game from the list back in the panel.
    pub fn choose_new_game(self, id: NewGameId) {
        self.change_new_games(|games| games.choose(id));
    }

    /// Changes a new game while it is only in the page: once its creation has
    /// been asked for, what was asked for stands.
    pub fn change_new_game(self, id: NewGameId, change: impl FnOnce(&mut NewGame)) {
        self.change_new_games(|games| {
            if let Some(game) = games.get_mut(id).filter(|game| game.stage == Stage::Local) {
                change(game);
            }
        });
    }

    /// Removes a new game: from the page alone, where only the page knows of it,
    /// and otherwise by calling it off. One that may have been saved stays on
    /// the server if it was.
    pub fn remove_new_game(self, id: NewGameId) {
        if self.is_created(id) {
            self.call_off();
        } else if self.is_local(id) {
            self.change_new_games(|games| games.remove(id));
        }
    }

    fn is_local(&self, id: NewGameId) -> bool {
        self.stage_of(id) == Some(Stage::Local)
    }

    fn stage_of(&self, id: NewGameId) -> Option<Stage> {
        let games = self.new_games.peek();
        games.get(id).map(|game| game.stage.clone())
    }

    /// Whether the new game exists, and so is the open one. While its creation
    /// is awaited the open game is another, which nothing done in the panel is
    /// meant for.
    fn is_created(&self, id: NewGameId) -> bool {
        matches!(self.stage_of(id), Some(Stage::Created(_)))
    }

    /// Adds the seat a new game's row asks for. One that needs nobody's answer
    /// waits in the page; the first that invites somebody creates the game.
    pub fn add_to_new_game(self, id: NewGameId, row: AddedSeat) {
        if self.is_created(id) {
            return self.add_seat(row);
        }
        let Some(seat) = self.seat_asked_for(&SetUp::NewGame(id), row) else {
            return;
        };
        match local_seat(&seat, &self.display_name_now()) {
            Some(local) => self.change_new_game(id, |game| {
                let typed = game.rows.typed(row).to_string();
                game.rows.added(row, &typed);
                game.add(local);
            }),
            None => self.create_game(id, Asked::Seat(row), Some(seat)),
        }
    }

    /// Does to a new game's seats what a message would do to a game's own,
    /// which it is sent once there is one.
    pub fn change_seats(self, id: NewGameId, message: GameMessage) {
        if self.is_created(id) {
            return self.send(message);
        }
        self.change_new_game(id, |game| match message {
            GameMessage::SeatsSwapped { a, b } => game.swap(a, b),
            GameMessage::SeatWithdrawn { seat } => game.remove(seat),
            _ => {}
        });
    }

    /// Starts a new game, creating it in the same request where nobody was
    /// invited.
    pub fn start_new_game(self, id: NewGameId) {
        if self.is_created(id) {
            self.start();
        } else {
            self.create_game(id, Asked::Start, None);
        }
    }

    /// Creates a new game, with the first person invited to it or, with nobody
    /// to wait for, started. Asked once: where the answer is lost the game may
    /// exist, so asking again is the player's to choose.
    ///
    /// The player may open another game before the answer comes. What was asked
    /// for is still done, and shows in the list alone.
    fn create_game(self, id: NewGameId, asked: Asked, invited: Option<NewSeat>) {
        if !self.is_local(id) {
            return;
        }
        let sent = self.new_games.peek().get(id).and_then(|game| {
            let request = game.request(&self.display_name_now(), invited.as_ref())?;
            let typed = match asked {
                Asked::Seat(row) => game.rows.typed(row).to_string(),
                Asked::Start => String::new(),
            };
            Some((request, typed))
        });
        let Some((request, typed)) = sent else {
            return;
        };
        self.change_new_game(id, |game| {
            game.rows.set_problem(asked, None);
            game.stage = Stage::Sending(asked);
        });
        self.run(async move {
            let answer = post_for_text(&self.url("/games"), self.token().as_deref(), &request)
                .await
                // An answer that cannot be read is as good as lost.
                .and_then(|text| {
                    let created: Option<GameStateDto> = serde_json::from_str(&text).ok();
                    created
                        .and_then(|dto| game_from_dto(&dto).ok())
                        .ok_or(Failure::Unreachable)
                });
            let view = match answer {
                Ok(view) => view,
                Err(failure) => {
                    self.not_created(id, &failure, asked).await;
                    return Ok(());
                }
            };
            let is_in_panel =
                matches!(self.new_games.peek().in_panel(), Some((shown, _)) if shown == id);
            // One not started stays in the panel, for more seats and then its
            // start, and what its rows hold goes on to the game that exists.
            let mut rows = self.add_rows(&SetUp::NewGame(id));
            if let Asked::Seat(row) = asked {
                rows.added(row, &typed);
            }
            self.change_add_rows(&SetUp::Game(view.game_id.clone()), |held| *held = rows);
            self.change_new_games(|games| match games.get_mut(id) {
                Some(game) if is_in_panel && asked != Asked::Start => {
                    game.stage = Stage::Created(view.game_id.clone());
                }
                _ => games.remove(id),
            });
            if is_in_panel {
                self.open(view);
            }
            self.relist().await;
            Ok(())
        });
    }

    /// Leaves a new game as it was, saying why where it was asked, in the panel or
    /// for when it is next there. Unless it was refused it may exist, so the
    /// list is read again: here, or once the server can be reached.
    async fn not_created(self, id: NewGameId, failure: &Failure, asked: Asked) {
        self.change_new_games(|games| {
            let Some(game) = games.get_mut(id) else {
                return;
            };
            game.stage = Stage::Local;
            match failure {
                Failure::Unreachable => game.may_have_been_created(ANSWER_LOST, asked),
                Failure::Broken { sentence } => game.may_have_been_created(sentence, asked),
                Failure::Busy { retry_after: None } => {
                    let problem = format!("{} Try again.", failure.sentence());
                    game.rows.set_problem(asked, Some(problem));
                }
                failure => game.rows.set_problem(asked, Some(failure.sentence())),
            }
        });
        if !matches!(failure, Failure::Refused { .. } | Failure::NotTheirs { .. }) {
            self.relist().await;
        }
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

    /// Adds the seat a row of the open game asks for. The row keeps what was
    /// typed until the seat is there, and says why if it is not.
    pub fn add_seat(self, row: AddedSeat) {
        let Some(game) = self.selected.peek().clone() else {
            return;
        };
        if let Some(seat) = self.seat_asked_for(&SetUp::Game(game), row) {
            self.ask(Asked::Seat(row), GameMessage::SeatAdded { seat });
        }
    }

    /// Starts the open game, or says beside the button why it does not.
    pub fn start(self) {
        self.ask(Asked::Start, GameMessage::Start);
    }

    /// Sends what sets the open game up, whose refusal shows where it was
    /// asked.
    fn ask(self, asked: Asked, message: GameMessage) {
        let Some(game) = self.selected.peek().clone() else {
            return;
        };
        let rows = SetUp::Game(game.clone());
        let mut typed = String::new();
        self.change_add_rows(&rows, |rows| {
            rows.set_problem(asked, None);
            if let Asked::Seat(row) = asked {
                typed = rows.typed(row).to_string();
            }
        });
        self.run(async move {
            match self.submit(&game, message).await {
                Ok(view) => {
                    if let Asked::Seat(row) = asked {
                        self.change_add_rows(&rows, |rows| rows.added(row, &typed));
                    }
                    self.answered(view);
                    self.relist().await;
                }
                // A game that has started meanwhile has no row to say it by.
                Err(problem) if self.has_started(&game) => return Err(problem),
                Err(problem) => {
                    self.change_add_rows(&rows, |rows| rows.set_problem(asked, Some(problem)));
                }
            }
            Ok(())
        });
    }

    /// What the open game's creator has chosen for its terms.
    pub fn terms(&self) -> TermsDraft {
        self.terms.read().clone()
    }

    pub fn choose_term(mut self, term: Term, chosen: String) {
        self.terms.with_mut(|terms| terms.choose(term, chosen));
    }

    /// Asks for the term chosen, which everybody in the game is then told of.
    /// Where the answer says no, or nothing, the game is read again, so that
    /// the control shows what it now has.
    pub fn change_term(mut self, term: Term) {
        let Some(view) = self.cache.peek().clone() else {
            return;
        };
        let Some(message) = self.terms.peek().message(term, &view) else {
            return;
        };
        let game = view.game_id;
        self.run(async move {
            let problem = match self.submit(&game, message.clone()).await {
                Ok(view) => {
                    self.answered(view);
                    None
                }
                Err(problem) => {
                    let _ = self.load_game(&game).await;
                    let is_done = self
                        .cache
                        .peek()
                        .as_ref()
                        .is_some_and(|view| view.game_id == game && is_done(&message, view));
                    (!is_done).then_some(problem)
                }
            };
            if self.has_left(&game) {
                return Ok(());
            }
            if self.has_started(&game) {
                return problem.map_or(Ok(()), Err);
            }
            self.terms.with_mut(|terms| terms.settle(term, problem));
            self.relist().await;
            Ok(())
        });
    }

    /// Calls the open game off, before its start, and takes it off the page and
    /// the list. Where the answer does not say that it was, the list does.
    pub fn call_off(self) {
        let Some(game) = self.selected.peek().clone() else {
            return;
        };
        self.run(async move {
            let problem = self.submit(&game, GameMessage::CallOff).await.err();
            let listed = self.load_games().await;
            let is_listed = self.is_listed(&game);
            let is_gone = problem.is_none() || (listed.is_ok() && !is_listed);
            if self.has_left(&game) {
                return Ok(());
            }
            if is_gone {
                self.turn_to(None);
                return Ok(());
            }
            // It may have started, in another tab, and is then shown in play.
            let _ = self.load_game(&game).await;
            problem.map_or(Ok(()), Err)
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
            self.turn_to(None);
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
    pub fn hide(self, view: GameView) {
        let Some(viewer) = self.viewer() else { return };
        self.run(async move {
            for message in hide_messages(&view, &viewer) {
                self.submit(&view.game_id, message).await?;
            }
            if self.selected.peek().as_ref() == Some(&view.game_id) {
                self.turn_to(None);
            }
            self.relist().await;
            Ok(())
        });
    }

    /// What an invitation's link is for this visitor, signed in or not.
    pub async fn preview(self, invitation: &str) -> Result<InvitationPreviewDto, Failure> {
        get(
            &self.url(&format!("/invitations/{invitation}/preview")),
            self.token_now().as_deref(),
        )
        .await
    }

    /// Accepts the invitation behind a link for the account signed in, and opens
    /// its game. `on_accepted` runs once the seat is theirs, and `on_refused`,
    /// with what the server said, where it refuses them.
    pub fn accept_link(
        self,
        invitation: String,
        on_accepted: impl FnOnce() + 'static,
        on_refused: impl FnOnce(String) + 'static,
    ) {
        self.run(async move {
            let answer: Result<InvitationAcceptedDto, Failure> = post(
                &self.url(&format!("/invitations/{invitation}/accept")),
                self.token_now().as_deref(),
                &(),
            )
            .await;
            let Some(accepted) = unless_refused(answer, on_refused)? else {
                return Ok(());
            };
            on_accepted();
            let view = game_from_dto(&accepted.game).map_err(|error| unreadable(&error).sentence());
            if let Ok(view) = &view {
                self.open(view.clone());
            }
            self.relist().await;
            view.map(|_| ())
        });
    }

    /// Declines the invitation behind a link, which takes no account: whoever
    /// is signed in here is not said to have declined it.
    pub fn decline_link(
        self,
        invitation: String,
        on_declined: impl FnOnce() + 'static,
        on_refused: impl FnOnce(String) + 'static,
    ) {
        self.run(async move {
            let url = self.url(&format!("/invitations/{invitation}/decline"));
            let answer = post_for_text(&url, None, &()).await;
            if unless_refused(answer, on_refused)?.is_some() {
                on_declined();
            }
            Ok(())
        });
    }
}

/// Gives a refusal, or a failure inside the server, to `on_refused`, and any
/// other failure back as its sentence: where the server was away or busy, the
/// same request may be taken next time.
fn unless_refused<T>(
    answer: Result<T, Failure>,
    on_refused: impl FnOnce(String),
) -> Result<Option<T>, String> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(
            Failure::Refused { sentence }
            | Failure::NotTheirs { sentence }
            | Failure::Broken { sentence },
        ) => {
            on_refused(sentence);
            Ok(None)
        }
        Err(failure) => Err(failure.sentence()),
    }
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
