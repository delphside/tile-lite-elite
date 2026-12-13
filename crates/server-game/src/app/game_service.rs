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
//! 7. publishes ([`publish`]: the old broadcast the served ui reads, and
//!    [`publish_to_watchers`]: the game's watch channel), unless the answer
//!    changed nothing.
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
    viewer: Option<String>,
    wants_state: bool,
    wants_snapshot: bool,
}

impl Submission {
    pub(crate) fn new(command: GameCommand) -> Self {
        Self {
            command,
            elapsed_us: None,
            viewer: None,
            wants_state: true,
            wants_snapshot: false,
        }
    }

    /// The microseconds an engine took to choose a move, which the move
    /// records.
    pub(crate) fn measured(mut self, elapsed_us: u64) -> Self {
        self.elapsed_us = Some(elapsed_us);
        self
    }

    /// Whose access the answer is redacted to ([`Accepted::answer`]); nobody's
    /// by default.
    pub(crate) fn viewed_by(mut self, viewer: Option<&str>) -> Self {
        self.viewer = viewer.map(str::to_string);
        self
    }

    /// The caller reads no state from the answer: a sweep, or an engine. The
    /// state is still built where there is something to publish.
    pub(crate) fn without_state(mut self) -> Self {
        self.wants_state = false;
        self
    }

    /// The caller reads the game as the change left it, through
    /// [`Accepted::snapshot`]: the in-process link, which answers a bot with
    /// the view its message produced.
    pub(crate) fn with_snapshot(mut self) -> Self {
        self.wants_snapshot = true;
        self
    }
}

/// A change the game accepted.
pub(crate) struct Accepted {
    /// What `apply` answered.
    pub(crate) applied: Applied,
    state: Option<api::GameStateDto>,
    access: ViewerAccess,
    /// The game once the change was saved, where the submission asked.
    pub(crate) snapshot: Option<Arc<GameSession>>,
}

impl Accepted {
    /// The game as the viewer may see it, as it stood once the change was
    /// saved.
    pub(crate) fn answer(self) -> Result<api::GameStateDto, ApiProblem> {
        let Self { state, access, .. } = self;
        Ok(redact_game_state(state_asked_for(state)?, &access))
    }

    /// The whole game, redacted to nobody: for the administrator.
    pub(crate) fn state(self) -> Result<api::GameStateDto, ApiProblem> {
        state_asked_for(self.state)
    }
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

fn state_asked_for(state: Option<api::GameStateDto>) -> Result<api::GameStateDto, ApiProblem> {
    state.ok_or_else(|| {
        tracing::error!("an answer was read from a submission that asked for none");
        ApiProblem::internal()
    })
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
        viewer,
        wants_state,
        wants_snapshot,
    }) = prepare(&game)?
    else {
        return Ok(Run::Skipped);
    };

    let actor = actor_of(&command);
    let before = game.version();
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
            save(state, &mut game, Some(&row)).await?;
        }
        // Nothing changed, so there is nothing to save.
        None => game.set_unsaved(false),
    }

    // The watch channel is sent what the change left, cloned under the lock
    // and only where somebody is watching: a subscriber joins the channel
    // before it reads the game, so one who joins later reads this change.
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
    let mut dto = (wants_state || moved).then(|| game.to_dto());
    let access = resolve_viewer_access(&game, viewer.as_deref());
    drop(game);

    if let Some(dto) = dto.as_mut() {
        // The change has happened and is saved, so a ratings read that fails
        // does not undo it or keep it from being told: the state goes out
        // without the ratings, and the failure is logged.
        if let Err(error) = stats::attach_current_ratings(&state.db, dto).await {
            tracing::error!(game_id = %dto.id, %error, "ratings could not be read for a saved change; it is told without them");
        }
        // A no-op unless the change finished the game, whose save settled the
        // ratings these read.
        if let Err(error) = stats::attach_rating_deltas(&state.db, dto).await {
            tracing::error!(game_id = %dto.id, %error, "rating changes could not be read for a saved change; it is told without them");
        }
        if moved {
            publish(state, &applied, dto);
            if watched && let Some(game) = &snapshot {
                publish_to_watchers(state, &applied, game.clone()).await;
            }
        }
    }
    for seat in bots {
        bots::ensure_bot(state, &game_id, seat);
    }
    Ok(Run::Accepted(Box::new(Accepted {
        applied,
        state: dto,
        access,
        snapshot: if wants_snapshot { snapshot } else { None },
    })))
}

/// Who made the change, for the log's `actor_id`: the account that sent the
/// message, the administrator for an administrator's, nobody for the server's
/// own and for an engine's seat, which has no account until bots have accounts (migration 0009).
fn actor_of(command: &GameCommand) -> Option<String> {
    match command {
        GameCommand::Player { sender, .. } => sender.as_ref().map(|sender| sender.0.clone()),
        GameCommand::System(SystemMessage::AdminForceEnd) => Some(ADMINISTRATOR.to_string()),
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
    }
}

/// Saves a game and its log row under the lock the caller holds, and clears
/// the `unsaved` flag. A failure that remains leaves the game as its stored row
/// has it, and says to try again.
async fn save(
    state: &AppState,
    game: &mut GameGuard,
    row: Option<&GameLogRow>,
) -> Result<(), SubmitError> {
    match save_with_retries(state, game, row).await {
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
    row: Option<&GameLogRow>,
) -> Result<(), sqlx::Error> {
    let mut attempt = 1;
    loop {
        match save_once(state, game, row).await {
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
    row: Option<&GameLogRow>,
) -> Result<(), sqlx::Error> {
    #[cfg(test)]
    if let Some(error) = state.save_failures.lock().expect("lock").pop_front() {
        return Err(error);
    }
    persistence::save_game_logged(&state.db, game, row).await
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
pub(crate) async fn reload(state: &AppState, game: &mut GameGuard) -> Result<(), sqlx::Error> {
    match Box::pin(persistence::load_game(&state.db, &game.id)).await? {
        Some(stored) => {
            **game = stored;
            Ok(())
        }
        None => Err(sqlx::Error::RowNotFound),
    }
}

/// Saves a new game and logs `Created` as its first row, at version 1. The game
/// is not yet in the map, which the caller puts it in once it has sent the
/// seats' invitations; no channel exists to publish to, and nobody is
/// subscribed to a game that was not there.
pub(crate) async fn create(
    state: &AppState,
    game: &GameSession,
    creator_player_id: &str,
) -> Result<(), ApiProblem> {
    let row = GameLogRow {
        version: game.version(),
        kind: "created".to_string(),
        actor_id: Some(creator_player_id.to_string()),
        payload_json: serde_json::to_string(&api::game::GameEventDto::Created)
            .expect("a game event should serialize"),
    };
    save_with_retries(state, game, Some(&row))
        .await
        .map_err(|error| {
            tracing::error!(game_id = %game.id, %error, "a new game could not be saved");
            unavailable()
        })
}
