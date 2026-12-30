//! **The Game service** (71-03, *The one handler*): the one path a change takes
//! from a caller to a game. Every route and every sweep that plays a game goes
//! through [`submit`], which, under the game's own lock and in this order:
//!
//! 1. refuses a game that was deleted, as one that does not exist;
//! 2. reloads a game a failed save left behind (`unsaved`), or answers 503;
//! 3. lets the caller look at the game and build its command (`prepare`), so a
//!    check that reads the game is made under the lock;
//! 4. applies the command ([`GameSession::apply_measured`]);
//! 5. saves the game and appends the change to the game log, in one
//!    transaction ([`persistence::save_game_logged`]);
//! 6. releases the lock; and
//! 7. publishes it to the game's watch channel ([`publish_to_watchers`]),
//!    unless the answer changed nothing.
//!
//! **A change has happened only once it is in the database** (D69, 71-03's
//! footnote). The session's `unsaved` flag is set before step 4 and cleared
//! once the save succeeds. A save that fails is retried by its error's class,
//! in place, while the caller waits: a transient one
//! ([`is_transient_database_error`]) up to [`SAVE_ATTEMPTS`] times, any other
//! not at all. A failure that remains means the change did not happen: the game is replaced
//! by its stored row, which clears the flag, nothing is published, and the
//! caller is told to try again with 503 and `Retry-After`. If the reload fails
//! too the flag stays set, and the game answers 503 to every message until a
//! reload succeeds. Nothing is retried after the caller has been answered.

use super::*;

mod handle;

pub use self::handle::{GameGuard, GameHandle, GameReadGuard};
use crate::game_state::{Applied, GameEvent, Viewer};
use crate::persistence::GameLogRow;

/// The log's actor for an administrator's change (GAME-11). The administrator
/// is the operator on the loopback admin routes and holds no account, so this
/// is a name no account's ID can be: IDs are UUIDs.
pub(crate) const ADMINISTRATOR: &str = "administrator";

/// How many times a save is tried before the change is given up: the first
/// try and two retries. A setting of the game service, listed in 4.4.1. A
/// choice for this step, not a measured one, until #402 sets the bounds a
/// failing database is held to: a transient failure (a locked database, a pool
/// timeout) is the kind a second try clears, and three tries at
/// [`SAVE_RETRY_DELAY`] keep a player's wait under half a second.
pub(crate) const SAVE_ATTEMPTS: u32 = 3;

/// How long a save waits before it is tried again. A setting of the game
/// service, listed in 4.4.1. The same choice as [`SAVE_ATTEMPTS`].
#[cfg(not(test))]
pub(crate) const SAVE_RETRY_DELAY: Duration = Duration::from_millis(100);
/// Short under test, which fails saves on purpose.
#[cfg(test)]
pub(crate) const SAVE_RETRY_DELAY: Duration = Duration::from_millis(5);

/// The `Retry-After` of the 503 a failed save answers, in seconds. The same
/// two seconds [`ApiProblem::from_sqlx`] gives a busy database.
pub(crate) const SAVE_FAILED_RETRY_AFTER_SECONDS: u32 = 2;

/// What a caller sends: the command, and what the answer needs to know.
pub(crate) struct Submission {
    command: GameCommand,
    elapsed_us: Option<u64>,
    wants_snapshot: bool,
}

impl Submission {
    pub(crate) fn new(command: GameCommand) -> Self {
        Self {
            command,
            elapsed_us: None,
            wants_snapshot: false,
        }
    }

    /// The microseconds an engine took to choose a move, which the move
    /// records.
    pub(crate) fn measured(mut self, elapsed_us: u64) -> Self {
        self.elapsed_us = Some(elapsed_us);
        self
    }

    /// The caller reads the game as the change left it, through
    /// [`Accepted::snapshot`]: a route, and the in-process link, which answer
    /// with the view the message produced.
    pub(crate) fn with_snapshot(mut self) -> Self {
        self.wants_snapshot = true;
        self
    }
}

/// A change the game accepted.
pub(crate) struct Accepted {
    /// What `apply` answered.
    pub(crate) applied: Applied,
    /// The game once the change was saved, where the submission asked.
    pub(crate) snapshot: Option<Arc<GameSession>>,
}

impl Accepted {
    /// What a client of the new wire is told of an accepted message
    /// (`game_wire::Accepted`): the game as `viewer` may see it once the change
    /// was saved, with the reason the message changed nothing where it did not.
    /// For a submission made `with_snapshot`; the one mapping the in-process
    /// link and `POST /games/{game_id}/messages` share. The change has
    /// happened, so nothing here answers 503: a name or rating that cannot be
    /// read falls back (`lookup_players`).
    pub(crate) async fn told_to(
        &self,
        state: &AppState,
        viewer: &Viewer,
    ) -> Result<game_wire::Accepted, ApiProblem> {
        let Some(game) = &self.snapshot else {
            tracing::error!("an answer was read from a submission that asked for no snapshot");
            return Err(ApiProblem::internal());
        };
        let players = lookup_players(state, game).await;
        let view = game
            .view_as(Some(viewer), &players)
            .ok_or_else(ApiProblem::internal)?;
        Ok(game_wire::Accepted {
            view,
            reason: self.applied.info,
        })
    }
}

/// Why a submission did not become a change.
#[derive(Debug)]
pub(crate) enum SubmitError {
    /// The game refused the command, and is as it was.
    Refused(ApplyError),
    /// Anything else: no such game, a caller's own check, a database that
    /// would not save.
    Problem(ApiProblem),
}

impl From<ApiProblem> for SubmitError {
    fn from(problem: ApiProblem) -> Self {
        Self::Problem(problem)
    }
}

impl From<SubmitError> for ApiProblem {
    fn from(error: SubmitError) -> Self {
        match error {
            SubmitError::Refused(error) => ApiProblem::from(Refusal::from(error)),
            SubmitError::Problem(problem) => problem,
        }
    }
}

fn game_not_found() -> ApiProblem {
    ApiProblem::new(Reason::GameNotFound, "Game not found")
}

/// The 503 a game answers while a change could not be saved, and while the
/// game is unreadable after one.
pub(crate) fn unavailable() -> ApiProblem {
    ApiProblem::new(Reason::ServiceBusy, BUSY_MESSAGE)
        .with_retry_after(SAVE_FAILED_RETRY_AFTER_SECONDS)
}

enum Run {
    /// No such game: never there, or deleted.
    Gone,
    /// The caller's `prepare` chose to send nothing.
    Skipped,
    Accepted(Box<Accepted>),
}

/// Sends `submission` to the game.
pub(crate) async fn submit(
    state: &AppState,
    game_id: &str,
    submission: Submission,
) -> Result<Accepted, SubmitError> {
    submit_with(state, game_id, |_| Ok(submission)).await
}

/// Sends what `prepare` builds from the game as it stands under the lock, for a
/// caller whose checks read the game: they are made under the lock the change
/// is applied under.
pub(crate) async fn submit_with(
    state: &AppState,
    game_id: &str,
    prepare: impl FnOnce(&GameSession) -> Result<Submission, ApiProblem>,
) -> Result<Accepted, SubmitError> {
    let handle = state
        .game_handle(game_id)
        .await
        .ok_or_else(game_not_found)?;
    match run(state, handle, |game| prepare(game).map(Some)).await? {
        Run::Accepted(accepted) => Ok(*accepted),
        Run::Gone => Err(game_not_found().into()),
        Run::Skipped => Err(SubmitError::Problem(ApiProblem::internal())),
    }
}

/// `submit_with` for a caller that may decide, under the lock, to send nothing,
/// and for which a game that is gone is no failure: `Ok(None)` for both.
pub(crate) async fn submit_if(
    state: &AppState,
    game_id: &str,
    prepare: impl FnOnce(&GameSession) -> Result<Option<Submission>, ApiProblem>,
) -> Result<Option<Accepted>, SubmitError> {
    let Some(handle) = state.game_handle(game_id).await else {
        return Ok(None);
    };
    submit_if_handle(state, handle, prepare).await
}

/// `submit_if` for a pass that visits every game by its handle.
pub(crate) async fn submit_if_handle(
    state: &AppState,
    handle: GameHandle,
    prepare: impl FnOnce(&GameSession) -> Result<Option<Submission>, ApiProblem>,
) -> Result<Option<Accepted>, SubmitError> {
    match run(state, handle, prepare).await? {
        Run::Accepted(accepted) => Ok(Some(*accepted)),
        Run::Gone | Run::Skipped => Ok(None),
    }
}

/// Tells every game that names the account that its player was renamed (71-03,
/// *Which changes move which counter*; 71-09's rename argument): one
/// `UpdateUserDetails` to each game, in every state, through the Game service,
/// which saves, logs and publishes it as any change.
///
/// Whether a game still names the account is read under the game's own lock,
/// in `prepare`, because `apply` of the message has nothing to check and would
/// move the version of any game it reached. The set is
/// [`GameSession::mentioned_players`]: a seat's player, an invited seat's
/// addressee, the creator and a chat entry's author. It is not the set DEL-2
/// refuses a deletion for (`persistence::game_ids_mentioning_player`), which
/// is wider and is not narrowed to this.
///
/// Every stored game is reached because every stored game is held: `create`
/// puts a new game in the map as soon as it is saved, and only a game being
/// deleted leaves it. **Eviction of idle games from memory (#408) must change
/// this**, to read the stored candidates (as DEL-2's query does) and load each
/// one it evicted, or a rename would miss them.
///
/// The rename is already stored, so a game that cannot be saved is logged and
/// the rest still told; its watchers read the new name with the next change.
///
/// A game just saved by `create` may be a moment from the map: its insert waits
/// on the map's lock, and a pass that walked the map in that instant misses the
/// game. No client holds a stale name from it, because nobody can read the game
/// before it is in the map (every route finds a game through the map), and a
/// name is looked up when a view is built, not stored in the game.
pub(crate) async fn tell_games_of_rename(state: &AppState, player_id: &str) {
    let player = PlayerId(player_id.to_string());
    for handle in state.game_handles().await {
        let result = submit_if_handle(state, handle, |game| {
            Ok(game.mentioned_players().contains(&player).then(|| {
                Submission::new(GameCommand::System(SystemMessage::UpdateUserDetails {
                    player: player.clone(),
                }))
            }))
        })
        .await;
        if let Err(error) = result {
            tracing::warn!(player_id, ?error, "a game was not told of a rename");
        }
    }
}

async fn run(
    state: &AppState,
    handle: GameHandle,
    prepare: impl FnOnce(&GameSession) -> Result<Option<Submission>, ApiProblem>,
) -> Result<Run, SubmitError> {
    let Some(mut game) = lock_handle(handle).await else {
        return Ok(Run::Gone);
    };
    if game.is_unsaved() && reload(state, &mut game).await.is_err() {
        return Err(unavailable().into());
    }
    let Some(Submission {
        command,
        elapsed_us,
        wants_snapshot,
    }) = prepare(&game)?
    else {
        return Ok(Run::Skipped);
    };

    let actor = actor_of(&command);
    let before = game.version();
    let was_over = matches!(
        game.status,
        api::GameStatus::Finished | api::GameStatus::Aborted
    );
    game.set_unsaved(true);
    let applied = match game.apply_measured(command, now_unix_seconds(), elapsed_us) {
        Ok(applied) => applied,
        Err(error) => {
            // A refused message changed nothing.
            game.set_unsaved(false);
            return Err(SubmitError::Refused(error));
        }
    };
    let moved = applied.version != before;

    match &applied.event {
        Some(event) => {
            let row = log_row(&game, &applied, event, actor);
            save(state, &mut game, &[row]).await?;
        }
        // Nothing changed, so there is nothing to save.
        None => game.set_unsaved(false),
    }

    // The watch channel is sent what the change left, cloned under the lock
    // and only where somebody is watching: a subscriber joins the channel
    // before it reads the game, so one who joins later reads this change.
    if moved {
        log_lifecycle(&game, &applied, was_over);
    }
    let watched = moved && state.game_is_watched(&game.id);
    let snapshot = (watched || wants_snapshot).then(|| Arc::new(GameSession::clone(&game)));
    // An engine seat on turn needs a bot (71-06, *The model*): started once the
    // change is saved, and only if one is not already running for the seat.
    let bots = if moved {
        bots::engine_seats_to_run(&game)
    } else {
        Vec::new()
    };
    let game_id = game.id.clone();
    drop(game);

    if watched && let Some(game) = &snapshot {
        publish_to_watchers(state, &applied, game.clone()).await;
    }
    for seat in bots {
        bots::ensure_bot(state, &game_id, seat);
    }
    Ok(Run::Accepted(Box::new(Accepted {
        applied,
        snapshot: if wants_snapshot { snapshot } else { None },
    })))
}

/// The two changes an operator reads the server's log for, whoever made them:
/// a game starting and a game finishing.
fn log_lifecycle(game: &GameSession, applied: &Applied, was_over: bool) {
    if matches!(applied.event, Some(GameEvent::Started)) {
        tracing::info!(game_id = %game.id, status = ?game.status, "game started");
    }
    if game.status == api::GameStatus::Finished && !was_over {
        tracing::info!(game_id = %game.id, winner_seat = ?game.winner_seat, "game finished");
    }
}

/// Who made the change, for the log's `actor_id`: the account that sent the
/// message, the administrator for an administrator's, the renamed player for a
/// rename, the accepter of an emailed link, nobody for the server's own and
/// for a link's decline.
fn actor_of(command: &GameCommand) -> Option<String> {
    match command {
        GameCommand::Player { sender, .. } => Some(sender.0.clone()),
        GameCommand::System(SystemMessage::AdminAbort) => Some(ADMINISTRATOR.to_string()),
        // The renamed player made the change, though no message of theirs did.
        GameCommand::System(SystemMessage::UpdateUserDetails { player }) => Some(player.0.clone()),
        // They accepted, though by the link and not by a message of theirs.
        GameCommand::System(SystemMessage::LinkAccepted { by, .. }) => Some(by.0.clone()),
        GameCommand::System(_) => None,
    }
}

fn log_row(
    game: &GameSession,
    applied: &Applied,
    event: &GameEvent,
    actor_id: Option<String>,
) -> GameLogRow {
    let payload = match event.to_dto(game) {
        Some(dto) => serde_json::to_string(&dto),
        // An event the wire has no name for is logged under its own.
        None => serde_json::to_string(&serde_json::json!({ "kind": event.kind() })),
    };
    GameLogRow {
        version: applied.version,
        kind: event.kind().to_string(),
        actor_id,
        payload_json: payload.expect("a game event should serialize"),
        activity: event.is_activity(),
    }
}

/// Saves a game and its log rows under the lock the caller holds, and clears
/// the `unsaved` flag. A failure that remains leaves the game as its stored row
/// has it, and says to try again.
async fn save(
    state: &AppState,
    game: &mut GameGuard,
    log: &[GameLogRow],
) -> Result<(), SubmitError> {
    match save_with_retries(state, game, log).await {
        Ok(()) => {
            game.set_unsaved(false);
            Ok(())
        }
        Err(error) => {
            tracing::error!(game_id = %game.id, %error, "a change could not be saved; reloading the game");
            if let Err(error) = Box::pin(reload(state, game)).await {
                tracing::error!(game_id = %game.id, %error, "the game could not be reloaded; it stays unsaved");
            }
            Err(unavailable().into())
        }
    }
}

/// One save, retried while its error is transient.
async fn save_with_retries(
    state: &AppState,
    game: &GameSession,
    log: &[GameLogRow],
) -> Result<(), sqlx::Error> {
    let mut attempt = 1;
    loop {
        match save_once(state, game, log).await {
            Ok(()) => return Ok(()),
            Err(error) if is_transient_database_error(&error) && attempt < SAVE_ATTEMPTS => {
                tracing::warn!(game_id = %game.id, attempt, %error, "a save failed; trying again");
                tokio::time::sleep(SAVE_RETRY_DELAY).await;
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

async fn save_once(
    state: &AppState,
    game: &GameSession,
    log: &[GameLogRow],
) -> Result<(), sqlx::Error> {
    #[cfg(test)]
    if let Some(error) = state.save_failures.lock().expect("lock").pop_front() {
        return Err(error);
    }
    persistence::save_game_logged(&state.db, game, log).await
}

/// Locks a game found earlier for writing. `None` where the game was deleted
/// meanwhile: the deleter holds the game's write lock while it sets `deleted`,
/// so a task that waited for the lock finds the flag, and answers as for a
/// game that does not exist.
async fn lock_handle(handle: GameHandle) -> Option<GameGuard> {
    let guard = handle.write().await;
    (!guard.deleted).then_some(guard)
}

/// `lock_handle` for reading, with the same check of `deleted`: a reader of a
/// deleted game answers as for one that does not exist.
async fn read_handle(handle: GameHandle) -> Option<GameReadGuard> {
    let guard = handle.read().await;
    (!guard.deleted).then_some(guard)
}

/// A game's write lock for a test, which asks about the game's state and has
/// no use for the service's other paths. Not compiled outside tests.
#[cfg(test)]
pub(in crate::app) async fn lock_handle_for_test(handle: GameHandle) -> Option<GameGuard> {
    lock_handle(handle).await
}

/// [`lock_handle_for_test`] for reading.
#[cfg(test)]
pub(in crate::app) async fn read_handle_for_test(handle: GameHandle) -> Option<GameReadGuard> {
    read_handle(handle).await
}

/// The deleter's lock: the game's write lock whether or not it was deleted
/// meanwhile, since [`delete_game_unless`] answers for a game already gone.
async fn lock_to_delete(handle: GameHandle) -> GameGuard {
    handle.write().await
}

/// The deleter's last step, with the game's lock held: marks the game
/// `deleted` and removes it from the map. Any task already holding its handle
/// finds the flag when it gets the lock (`lock_handle`) and saves nothing.
async fn retire_game(state: &AppState, game: &mut GameGuard) {
    game.deleted = true;
    state.games.write().await.remove(&game.id);
}

/// [`delete_game`], which refuses a game in play where `refuse_in_play`: the
/// status is read under the game's write lock, so a game cannot start between
/// the check and the deletion.
pub(crate) async fn delete_game_unless(
    state: &AppState,
    game_id: &str,
    refuse_in_play: bool,
) -> Result<Deletion, sqlx::Error> {
    let mut guard = match state.game_handle(game_id).await {
        Some(handle) => Some(lock_to_delete(handle).await),
        None => None,
    };
    // A game a failed save left unsaved is reloaded before its status is read,
    // as `run` does: the status in memory is ahead of the database.
    let mut skip_in_play_check = false;
    if let Some(game) = guard.as_mut()
        && !game.deleted
        && game.is_unsaved()
    {
        match reload(state, game).await {
            Ok(()) => {}
            // No stored row: there is no status to read, so the in-play check is
            // skipped and the deletion below answers "no such game".
            Err(sqlx::Error::RowNotFound) => skip_in_play_check = true,
            Err(error) => return Err(error),
        }
    }
    if refuse_in_play
        && !skip_in_play_check
        && guard
            .as_ref()
            .is_some_and(|game| !game.deleted && game.status == api::GameStatus::Active)
    {
        return Ok(Deletion::InPlay);
    }
    let deleted = persistence::delete_game(&state.db, game_id).await?;
    if deleted && let Some(guard) = guard.as_mut() {
        retire_game(state, guard).await;
    }
    if deleted {
        events::close_feed(&state.feeds, game_id);
    }
    Ok(if deleted {
        Deletion::Deleted
    } else {
        Deletion::NoSuchGame
    })
}

/// A game's read lock, for a reader that must not see a change that did not
/// happen (71-03, *One version, moved in one place*; D69): `Ok(None)` for a
/// game that was deleted, the game as it is stored otherwise. A game a failed
/// save left `unsaved` is reloaded under its write lock first; where the reload
/// fails too, **the reader is told 503**, and never given the in-memory game.
/// A list of games skips the one it is told of ([`read_saved_or_skip`]).
pub(crate) async fn read_saved(
    state: &AppState,
    handle: GameHandle,
) -> Result<Option<GameReadGuard>, ApiProblem> {
    let Some(guard) = read_handle(handle.clone()).await else {
        return Ok(None);
    };
    if !guard.is_unsaved() {
        return Ok(Some(guard));
    }
    drop(guard);
    if let Some(mut writer) = lock_handle(handle.clone()).await
        && writer.is_unsaved()
        && let Err(error) = reload(state, &mut writer).await
    {
        tracing::error!(game_id = %writer.id, %error, "an unsaved game could not be reloaded for a reader");
    }
    let Some(guard) = read_handle(handle).await else {
        return Ok(None);
    };
    if guard.is_unsaved() {
        return Err(unavailable());
    }
    Ok(Some(guard))
}

/// `read_saved` for a pass over every game: a game that is stuck is left out of
/// this pass, and the next reads it again.
pub(crate) async fn read_saved_or_skip(
    state: &AppState,
    handle: GameHandle,
) -> Option<GameReadGuard> {
    read_saved(state, handle).await.ok().flatten()
}

/// Replaces the game with its stored row, which has no `unsaved` flag.
async fn reload(state: &AppState, game: &mut GameGuard) -> Result<(), sqlx::Error> {
    match Box::pin(persistence::load_game(&state.db, &game.id)).await? {
        Some(stored) => {
            **game = stored;
            Ok(())
        }
        None => Err(sqlx::Error::RowNotFound),
    }
}

/// Saves a new game, logs `Created` as its first row at version 1, and puts the
/// game in the map in the same step, before the caller awaits anything else:
/// every stored game is held, so a pass that visits the held games (a rename's
/// fan-out) reaches it. Nothing is subscribed to a game that was not there, so
/// nothing is published. The handle is returned for the caller's own reads.
///
/// Between the save's commit and the insert there is an instant, the insert's
/// wait on the map's lock, in which the game is stored and not held. A rename
/// whose fan-out walked the map then misses it, and no client can hold a stale
/// name from that: nobody reads the game before it is in the map, and the names
/// in a view are looked up when the view is built.
///
/// Where `starts`, the creator's start is applied before that save, under the
/// rules of any start, so the game is stored started or not at all.
pub(crate) async fn create(
    state: &AppState,
    mut game: GameSession,
    creator_player_id: &str,
    starts: bool,
) -> Result<GameHandle, SubmitError> {
    let created = GameLogRow {
        version: game.version(),
        kind: "created".to_string(),
        actor_id: Some(creator_player_id.to_string()),
        payload_json: serde_json::to_string(&api::game::GameEventDto::Created)
            .expect("a game event should serialize"),
        // The insert gives a new game its `last_activity_at`.
        activity: false,
    };
    let mut log = vec![created];
    let mut started = None;
    if starts {
        let creator = PlayerId(creator_player_id.to_string());
        let start = GameCommand::sent_by(creator, GameMessage::Start);
        let actor = actor_of(&start);
        let applied = game
            .apply(start, now_unix_seconds())
            .map_err(SubmitError::Refused)?;
        if let Some(event) = &applied.event {
            log.push(log_row(&game, &applied, event, actor));
        }
        started = Some(applied);
    }
    save_with_retries(state, &game, &log)
        .await
        .map_err(|error| {
            tracing::error!(game_id = %game.id, %error, "a new game could not be saved");
            unavailable()
        })?;
    if let Some(applied) = &started {
        log_lifecycle(&game, applied, false);
    }
    let game_id = game.id.clone();
    let bots = bots::engine_seats_to_run(&game);
    let handle = state.insert_game(game).await;
    // As after any change (`run`), once the bot can find the game.
    for seat in bots {
        bots::ensure_bot(state, &game_id, seat);
    }
    Ok(handle)
}
