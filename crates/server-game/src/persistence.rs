use api::{BoardCellDto, GameStatus};
use serde::{Deserialize, Serialize};
use sqlx::{
    AssertSqlSafe, Pool, Row, Sqlite,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::str::FromStr;

use crate::display_name::fold_display_name;
use crate::game_state::{
    ChatContent, ChatMessageRecord, GameSession, GameSnapshot, MoveRecord, now_unix_seconds,
};
use game_wire::SeatId;
use rules_shared::{Alphabet, GameState, Premium, Score, Tile, VariantRules};

#[cfg(test)]
pub(crate) mod game_log_tests;
#[cfg(test)]
mod migration_0009_tests;
#[cfg(test)]
mod migration_0010_tests;
mod snapshot_seats;
use snapshot_seats::{
    LegacyGame, LegacyParticipant, PersistedSeat, SCHEMA_VERSION, seats_from_legacy,
};

/// Mirrors `rules_shared::VariantRules` field-for-field, but as its own type
/// rather than deriving `Serialize`/`Deserialize` directly on the internal
/// one — that type's shape is expected to keep evolving (board size,
/// alphabet width) as more editions/languages are added, and pinning the DB
/// schema straight to it would turn each of those changes into a data
/// migration. This struct is the DB's problem to keep stable; `VariantRules`
/// is free to change shape as long as the conversions below keep up.
///
/// `letter_values`/`tile_distribution` are `Vec<u8>` (not a fixed-size
/// array) specifically so a game persisted before the alphabet widened
/// beyond 26 letters (every game created before the German edition) still
/// deserializes as-is — same reasoning, and the same
/// zero-pad-on-load technique, as `rules_shared::Rack.counts`'s existing
/// `deserialize_letter_array`. `alphabet` is `#[serde(default)]`'d to
/// `Alphabet::latin26()` for the same reason: every game persisted before
/// this field existed was implicitly that alphabet.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedVariantRules {
    name: String,
    language: String,
    letter_values: Vec<u8>,
    tile_distribution: Vec<u8>,
    #[serde(default = "default_latin26_alphabet")]
    alphabet: Alphabet,
    blank_tiles: u8,
    rack_size: u8,
    width: u8,
    height: u8,
    bingo_bonus: Score,
    premiums: Vec<Premium>,
}

fn default_latin26_alphabet() -> Alphabet {
    Alphabet::latin26()
}

impl From<&VariantRules> for PersistedVariantRules {
    fn from(rules: &VariantRules) -> Self {
        Self {
            name: rules.name.clone(),
            language: rules.language.clone(),
            letter_values: rules.letter_values.to_vec(),
            tile_distribution: rules.tile_distribution.to_vec(),
            alphabet: rules.alphabet.clone(),
            blank_tiles: rules.blank_tiles,
            rack_size: rules.rack_size,
            width: rules.width,
            height: rules.height,
            bingo_bonus: rules.bingo_bonus,
            premiums: rules.premiums.to_vec(),
        }
    }
}

impl TryFrom<PersistedVariantRules> for VariantRules {
    type Error = String;

    fn try_from(persisted: PersistedVariantRules) -> Result<Self, Self::Error> {
        let premiums: [Premium; 225] = persisted
            .premiums
            .try_into()
            .map_err(|_| "persisted premiums length did not match the board size".to_string())?;
        if persisted.letter_values.len() > rules_shared::MAX_ALPHABET_SIZE
            || persisted.tile_distribution.len() > rules_shared::MAX_ALPHABET_SIZE
        {
            return Err("persisted letter table longer than MAX_ALPHABET_SIZE".to_string());
        }
        let mut letter_values = [0u8; rules_shared::MAX_ALPHABET_SIZE];
        letter_values[..persisted.letter_values.len()].copy_from_slice(&persisted.letter_values);
        let mut tile_distribution = [0u8; rules_shared::MAX_ALPHABET_SIZE];
        tile_distribution[..persisted.tile_distribution.len()]
            .copy_from_slice(&persisted.tile_distribution);
        Ok(VariantRules {
            name: persisted.name,
            alphabet: persisted.alphabet,
            language: persisted.language,
            letter_values,
            tile_distribution,
            blank_tiles: persisted.blank_tiles,
            rack_size: persisted.rack_size,
            width: persisted.width,
            height: persisted.height,
            bingo_bonus: persisted.bingo_bonus,
            premiums,
        })
    }
}

/// A game snapshot persisted before per-game rules existed has no `rules`
/// field to deserialize — falls back to official, matching the hardcoded
/// behavior every such game was actually created and played under.
fn default_persisted_variant_rules() -> PersistedVariantRules {
    PersistedVariantRules::from(&VariantRules::official())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedGame {
    /// Which shape this snapshot is in; absent from a snapshot written before
    /// it existed, which reads as 0. See [`snapshot_seats`].
    #[serde(default)]
    schema_version: u32,
    id: String,
    status: GameStatus,
    variant: String,
    language: String,
    board_layout: String,
    #[serde(default = "default_persisted_variant_rules")]
    rules: PersistedVariantRules,
    turn_number: i64,
    current_seat: u8,
    winner_seat: Option<u8>,
    #[serde(default)]
    final_bonus_seat: Option<u8>,
    #[serde(default)]
    final_bonus_points: Option<i32>,
    // Missing on any game persisted before this field existed — `None` for
    // those, same as `GameSession.creator_player_id`.
    #[serde(default)]
    creator_player_id: Option<String>,
    #[serde(default)]
    removed_by_creator: bool,
    random_seed: u64,
    board: Vec<BoardCellDto>,
    bag: Vec<Tile>,
    /// The seats of a snapshot with no `schema_version`; empty in a newer one.
    #[serde(default, skip_serializing)]
    participants: Vec<LegacyParticipant>,
    /// The seats of `schema_version` 1.
    #[serde(default)]
    seats: Vec<PersistedSeat>,
    moves: Vec<MoveRecord>,
    // Missing on any game persisted before chat existed — `Vec::new()` for
    // those, same pattern as `creator_player_id`.
    #[serde(default)]
    messages: Vec<ChatMessageRecord>,
    // Required: read as 0, a missing value would count every turn taken as
    // scoreless and end the game early.
    last_scoring_turn: i64,
    #[serde(default = "default_move_time_limit_seconds")]
    move_time_limit_seconds: u64,
    // Defaults to "now" rather than e.g. "0" — an old snapshot predating
    // this field has no real turn-start time to recover, and defaulting to
    // the epoch would make it look instantly overdue the moment it's
    // reloaded, retiring whoever's turn it is before they get a chance.
    #[serde(
        default = "crate::game_state::now_unix_seconds",
        deserialize_with = "crate::game_state::deserialize_i64_flexible"
    )]
    turn_started_at: i64,
    // Missing on any game persisted before these fields existed — `None` for
    // those, and `save_game` then leaves the `games` column as it was.
    #[serde(default)]
    started_at: Option<i64>,
    #[serde(default)]
    ended_at: Option<i64>,
    // Monotonic state version (see `GameSession.version`). `#[serde(default)]`
    // → 0 for a snapshot written before this field existed; it just resumes
    // incrementing from there on the next change.
    #[serde(default)]
    version: i64,
}

fn default_move_time_limit_seconds() -> u64 {
    api::settings::DEFAULT_MOVE_TIME_LIMIT_SECONDS
}

pub async fn connect(database_url: &str) -> Result<Pool<Sqlite>, sqlx::Error> {
    // WAL rather than the default rollback-journal mode: readers (game
    // fetches, the games list, WebSocket state pushes) no longer block
    // behind a writer's transaction, which matters once more than a
    // handful of players are active concurrently. Persists in the database
    // file itself once set — see docs/4.1-configuration.md's "Infrastructure
    // Configuration" section for the pragma verification this replaced.
    // `foreign_keys` is set rather than left to sqlx's default: the schema's
    // cascades (migration 0009) are what delete a game's rows and a deleted
    // account's, so a connection without them would leave rows behind.
    let options = SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;
    migrate(&pool).await?;
    rebuild_display_name_folds(&pool).await?;
    Ok(pool)
}

/// Recomputes `players.display_name_folded` for every account with the current
/// [`fold_display_name`], at every start after the SQL migrations (4.2.5
/// *Display names*). **Idempotent rather than run once**: the stored fold is
/// whatever the fold function said when the row was written, so comparing it
/// with the function's answer now is all a change of fold needs, no marker or
/// numbered step has to be remembered, and a row written by an older build is
/// made right at the next start. A start with nothing to change reads the
/// table once and writes nothing.
///
/// **All or nothing, in one transaction.** The new folds are all computed first;
/// if two accounts fold to one value, the start stops with an error naming their
/// ids and nothing has been written. Only then are the changed rows written, in
/// two passes (each to a value no name has, then to its own) so the unique index
/// never sees two rows with one value part-way. Returns how many rows changed.
pub async fn rebuild_display_name_folds(pool: &Pool<Sqlite>) -> Result<usize, sqlx::Error> {
    // `BEGIN IMMEDIATE`, as the app's other read-then-write transactions: it
    // takes the write lock before anything is read, so a deploy's rebuild waits
    // for a writer instead of failing with a busy database mid-transaction.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as("select id, display_name, display_name_folded from players order by id")
            .fetch_all(&mut *tx)
            .await?;
    let folds: Vec<(String, String)> = rows
        .iter()
        .map(|(id, name, _)| (id.clone(), fold_display_name(name)))
        .collect();
    let collisions = fold_collisions(&folds);
    if !collisions.is_empty() {
        let described: Vec<String> = collisions
            .iter()
            .map(|ids| format!("[{}]", ids.join(", ")))
            .collect();
        return Err(sqlx::Error::Protocol(format!(
            "display names collide under the current fold, so the unique index cannot be \
             rebuilt; the rebuild wrote nothing, though the migrations before it stay \
             applied; accounts (IDs) that fold to one name: {}. The remedy is 4.3.6 §5",
            described.join("; ")
        )));
    }
    let changed: Vec<&(String, String)> = folds
        .iter()
        .zip(&rows)
        .filter(|((_, fold), (_, _, stored))| stored.as_deref() != Some(fold.as_str()))
        .map(|(fold, _)| fold)
        .collect();
    for (id, _) in &changed {
        sqlx::query("update players set display_name_folded = ?1 where id = ?2")
            .bind(format!("\u{0}rebuilding {id}"))
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    for (id, fold) in &changed {
        sqlx::query("update players set display_name_folded = ?1 where id = ?2")
            .bind(fold)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(changed.len())
}

/// The groups of account ids (two or more) whose names fold to one value,
/// each group's ids in order, groups in the order of their first id.
pub fn fold_collisions(folds: &[(String, String)]) -> Vec<Vec<String>> {
    let mut groups: std::collections::BTreeMap<&str, Vec<String>> = Default::default();
    for (id, fold) in folds {
        groups.entry(fold).or_default().push(id.clone());
    }
    let mut collisions: Vec<Vec<String>> =
        groups.into_values().filter(|ids| ids.len() > 1).collect();
    collisions.sort();
    collisions
}

/// Embedded at compile time from `crates/server-game/migrations/` (path is
/// relative to this crate's `CARGO_MANIFEST_DIR`) — see that directory's
/// `README.md` for the rules around adding a new migration.
static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

pub async fn migrate(pool: &Pool<Sqlite>) -> Result<(), sqlx::Error> {
    MIGRATOR.run(pool).await?;
    Ok(())
}

/// The highest migration version applied to this database.
///
/// Reported on `/health` so a deploy script can find out what schema the
/// live database is actually at, without SSHing in. `scripts/deploy.sh`
/// compares it against the highest migration the *target commit* carries
/// and refuses to ship an older image that the database has already moved
/// past — that image would fail `validate_applied_migrations` on startup
/// and never boot. See docs/3.3's "Rolling back".
///
/// Read once at startup rather than per request: migrations run during
/// `connect`, nothing applies one afterwards, so this cannot change while
/// the process is alive.
///
/// `None` for a database with no migrations applied at all, which in
/// practice means an empty file that `connect` is about to migrate.
pub async fn applied_schema_version(pool: &Pool<Sqlite>) -> Result<Option<i64>, sqlx::Error> {
    let row = sqlx::query("select max(version) from _sqlx_migrations")
        .fetch_one(pool)
        .await?;
    Ok(row.get(0))
}

/// A game as `games.snapshot_json` stores it: the newest `schema_version`.
pub(crate) fn snapshot_json(session: &GameSession) -> String {
    serde_json::to_string(&PersistedGame {
        schema_version: SCHEMA_VERSION,
        id: session.id.clone(),
        status: session.status,
        variant: session.variant.clone(),
        language: session.language.clone(),
        board_layout: session.board_layout.clone(),
        rules: PersistedVariantRules::from(&session.rules),
        turn_number: session.turn(),
        current_seat: session.current_seat,
        winner_seat: session.winner_seat,
        final_bonus_seat: session.final_bonus_seat,
        final_bonus_points: session.final_bonus_points,
        creator_player_id: session.creator_player_id.clone(),
        removed_by_creator: session.removed_by_creator(),
        random_seed: session.random_seed,
        board: game_wire::board_to_dto(&session.state().board, &session.rules.alphabet),
        bag: session.bag().to_vec(),
        participants: Vec::new(),
        seats: session.seats().iter().map(PersistedSeat::from).collect(),
        moves: session.moves.clone(),
        messages: session.messages.clone(),
        last_scoring_turn: session.last_scoring_turn(),
        move_time_limit_seconds: session.move_time_limit_seconds,
        turn_started_at: session.turn_started_at,
        started_at: session.started_at,
        ended_at: session.ended_at,
        version: session.version(),
    })
    .expect("game session should serialize")
}

/// One row of the game log (`game_events`, 71-08, *Database*), as the Game
/// service builds it: what a change was and who made it. The game's id and the
/// row's place in the game's sequence are the save's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameLogRow {
    /// The game's version once the change was made.
    pub version: i64,
    /// The event's tag, which is `GameEventDto`'s `kind`.
    pub kind: String,
    /// The account that sent the message, the administrator for an
    /// administrator's, `None` for the server's own.
    pub actor_id: Option<String>,
    /// The event as `GameEventDto` serialises it.
    pub payload_json: String,
    /// Whether the change is RET-3's activity, which the save records in
    /// `games.last_activity_at` in the same transaction: `GameEvent::is_activity`.
    pub activity: bool,
}

/// A game's state, saved on its own: for a game that has no change to log.
pub async fn save_game(pool: &Pool<Sqlite>, session: &GameSession) -> Result<(), sqlx::Error> {
    save_game_logged(pool, session, &[]).await
}

/// Saves a game and, in the same transaction, appends the changes that led to
/// this state to its log, so a game and its log never disagree. `log` is empty
/// where nothing is to be recorded, and holds more than one only for a game
/// created started.
pub async fn save_game_logged(
    pool: &Pool<Sqlite>,
    session: &GameSession,
    log: &[GameLogRow],
) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    // **`BEGIN IMMEDIATE`**, which takes the write lock before anything is read.
    // A deferred transaction reads first and writes later, and in WAL mode a
    // write that finds another writer has committed since its read fails at once
    // with `SQLITE_BUSY_SNAPSHOT`, which the busy timeout does not wait out: two
    // saves at the same moment (a person's move and an engine's reply) made one
    // of them fail on a slow machine, answered 503 once its retries ran out.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;

    // Captured before any writes, so the rating step below can tell
    // whether this save is the *first* time this game becomes Finished —
    // the single-fire gate that both makes rating idempotent (re-saving an
    // already-finished game, e.g. via `remove_for_player`, must not re-rate
    // it) and permanently excludes any game that was already 'finished'
    // before this feature shipped (no backfill).
    let prior = sqlx::query("select status, stats_settled_at from games where id = ?1")
        .bind(&session.id)
        .fetch_optional(&mut *tx)
        .await?;
    let prior_status: Option<String> = prior.as_ref().map(|row| row.get(0));
    let prior_stats_settled_at: Option<i64> = prior.as_ref().and_then(|row| row.get(1));

    let snapshot_json = snapshot_json(session);

    sqlx::query(
        "insert into games (
            id, created_at, last_activity_at, started_at, ended_at, status, variant, language,
            board_layout, turn_number, current_seat, winner_seat, random_seed, snapshot_json
        ) values (?1, ?2, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
        on conflict(id) do update set
            started_at = coalesce(excluded.started_at, games.started_at),
            ended_at = coalesce(excluded.ended_at, games.ended_at),
            status = excluded.status,
            variant = excluded.variant,
            language = excluded.language,
            board_layout = excluded.board_layout,
            turn_number = excluded.turn_number,
            current_seat = excluded.current_seat,
            winner_seat = excluded.winner_seat,
            random_seed = excluded.random_seed,
            snapshot_json = excluded.snapshot_json",
    )
    .bind(&session.id)
    .bind(now)
    // The session's own times, not `now`: a save is not the start or the end.
    // The `coalesce` above keeps an older row's value when the session has
    // none (a game that began before the session carried them).
    .bind(session.started_at)
    .bind(session.ended_at)
    .bind(status_name(&session.status))
    .bind(&session.variant)
    .bind(&session.language)
    .bind(&session.board_layout)
    .bind(session.turn())
    .bind(session.current_seat as i64)
    .bind(session.winner_seat.map(i64::from))
    .bind(session.random_seed as i64)
    .bind(snapshot_json)
    .execute(&mut *tx)
    .await?;

    // RET-3's activity, and nothing else: a chat, a hide or a reminder saves
    // the game and leaves this alone, as does a rename. A new
    // game's row has it from the insert above, as `created_at`.
    if log.iter().any(|row| row.activity) {
        sqlx::query("update games set last_activity_at = ?2 where id = ?1")
            .bind(&session.id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
    }

    sqlx::query("delete from game_participants where game_id = ?1")
        .bind(&session.id)
        .execute(&mut *tx)
        .await?;

    // Recomputed on every save, not just the first time a game finishes —
    // it's a pure function of already-immutable-once-Finished session
    // state, so recomputing is always cheap and always reproduces the same
    // values (harmless on a re-save, e.g. `remove_for_player`). `None`
    // outcome/0 bingo_count for a game still in progress.
    let outcomes = crate::stats::compute_participant_outcomes(session);
    for participant in session.seats() {
        let outcome = outcomes
            .iter()
            .find(|o| o.seat_number == participant.number)
            .expect("compute_participant_outcomes covers every participant");
        sqlx::query(
            "insert into game_participants (
                game_id, seat_id, seat_number, player_id, score, joined_at, outcome, bingo_count
            ) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(&session.id)
        // Keyed by the seat's id, which the start never changes, where the
        // number a spent seat's drop shifts would have the row's key move.
        .bind(participant.id.0 as i64)
        .bind(participant.number as i64)
        // Who holds the seat: a seat that is invited, declined or withdrawn
        // names nobody here, as an unclaimed seat always did. A bot's seat
        // names the bot's account.
        .bind(participant.holder())
        .bind(participant.score())
        .bind(now)
        .bind(outcome.outcome.map(crate::stats::Outcome::as_db_str))
        .bind(outcome.bingo_count)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query("delete from game_moves where game_id = ?1")
        .bind(&session.id)
        .execute(&mut *tx)
        .await?;

    for record in &session.moves {
        sqlx::query(
            "insert into game_moves (
                id, game_id, move_number, seat_number, move_type, payload_json, score_delta, created_at
            ) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(format!("{}-move-{}", session.id, record.move_number))
        .bind(&session.id)
        .bind(record.move_number)
        .bind(record.seat_number as i64)
        .bind(&record.move_type)
        .bind(serde_json::to_string(record).expect("move record should serialize"))
        .bind(record.score_delta)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query("delete from game_messages where game_id = ?1")
        .bind(&session.id)
        .execute(&mut *tx)
        .await?;

    // The players' messages alone: an entry the game added itself is in the
    // snapshot, which is what a game is read from.
    for record in &session.messages {
        let ChatContent::Posted {
            player_id, body, ..
        } = &record.content
        else {
            continue;
        };
        sqlx::query(
            "insert into game_messages (
                id, game_id, player_id, body, created_at
            ) values (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(&record.id)
        .bind(&session.id)
        .bind(player_id)
        .bind(body)
        .bind(record.created_at)
        .execute(&mut *tx)
        .await?;
    }

    // The single-fire gate: only the save that actually transitions this
    // game into Finished for the first time ever runs the rating step —
    // never a legacy game that was already 'finished' before this column
    // existed (no backfill), and never a repeat save of an already-rated
    // game.
    if session.status == GameStatus::Finished
        && prior_status.as_deref() != Some("finished")
        && prior_stats_settled_at.is_none()
    {
        crate::stats::settle_ratings(&mut tx, session, session.ended_at.unwrap_or(now)).await?;
        sqlx::query("update games set stats_settled_at = ?2 where id = ?1")
            .bind(&session.id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
    }

    for row in log {
        // `seq` is the log's own per-game sequence, 1 for the first row. The
        // game's lock serialises the saves of one game, and the primary key
        // refuses a second row of the same `seq` where it did not.
        sqlx::query(
            "insert into game_events (
                game_id, seq, version, kind, actor_id, payload_json, created_at
            ) select ?1, coalesce(max(seq), 0) + 1, ?2, ?3, ?4, ?5, ?6
            from game_events where game_id = ?1",
        )
        .bind(&session.id)
        .bind(row.version)
        .bind(&row.kind)
        .bind(&row.actor_id)
        .bind(&row.payload_json)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

/// One stored row of a game's log, read back.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedEvent {
    pub seq: i64,
    pub version: i64,
    pub kind: String,
    pub actor_id: Option<String>,
    pub payload_json: String,
}

/// A game's log in the order it happened.
#[cfg(test)]
pub async fn list_game_events(
    pool: &Pool<Sqlite>,
    game_id: &str,
) -> Result<Vec<LoggedEvent>, sqlx::Error> {
    let rows = sqlx::query(
        "select seq, version, kind, actor_id, payload_json from game_events
        where game_id = ?1 order by seq",
    )
    .bind(game_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| LoggedEvent {
            seq: row.get(0),
            version: row.get(1),
            kind: row.get(2),
            actor_id: row.get(3),
            payload_json: row.get(4),
        })
        .collect())
}

pub async fn load_game(pool: &Pool<Sqlite>, id: &str) -> Result<Option<GameSession>, sqlx::Error> {
    let row = sqlx::query("select snapshot_json from games where id = ?1")
        .bind(id)
        .fetch_optional(pool)
        .await?;

    let Some(row) = row else {
        return Ok(None);
    };
    let json = row.get::<String, _>(0);
    // Only a snapshot from before `schema_version` needs the rows, to say what
    // it did not; a newer one holds each invitation's ID itself.
    let invitations = if snapshot_is_legacy(&json) {
        get_invitations_for_game(pool, id).await?
    } else {
        Vec::new()
    };
    // What each player who said no is called, to tell a row that is a seat's
    // from one left under its number by a seat that was removed.
    let mut names = std::collections::HashMap::new();
    for player in invitations
        .iter()
        .filter(|row| row.status == "rejected")
        .filter_map(|row| row.invited_player_id.as_ref())
    {
        if !names.contains_key(player)
            && let Some(record) = get_player_by_id(pool, player).await?
        {
            names.insert(player.clone(), record.display_name);
        }
    }
    session_from_snapshot_json_with(&json, &invitations, &names).map(Some)
}

fn snapshot_is_legacy(json: &str) -> bool {
    #[derive(Deserialize)]
    struct Versioned {
        #[serde(default)]
        schema_version: u32,
    }
    serde_json::from_str::<Versioned>(json).is_ok_and(|v| v.schema_version == 0)
}

/// Reads a game's `snapshot_json` in whichever shape it was written, by its
/// `schema_version` (see [`snapshot_seats`]). A version this code does not know
/// is an error naming it, not a missing field.
#[cfg(test)]
pub(crate) fn session_from_snapshot_json(json: &str) -> Result<GameSession, sqlx::Error> {
    session_from_snapshot_json_with(json, &[], &std::collections::HashMap::new())
}

/// [`session_from_snapshot_json`], given the game's `game_invitations` rows
/// for a snapshot that predates `schema_version` to read its seats against.
fn session_from_snapshot_json_with(
    json: &str,
    invitations: &[InvitationRecord],
    player_names: &std::collections::HashMap<String, String>,
) -> Result<GameSession, sqlx::Error> {
    #[derive(Deserialize)]
    struct Versioned {
        #[serde(default)]
        schema_version: u32,
    }
    // An error, not a panic: a reload under a game's lock reads this (D69).
    let Versioned { schema_version } =
        serde_json::from_str(json).map_err(|error| sqlx::Error::Decode(error.into()))?;
    if schema_version > SCHEMA_VERSION {
        return Err(sqlx::Error::Decode(
            format!("a game snapshot has schema_version {schema_version}, which this server does not know")
                .into(),
        ));
    }

    let persisted = serde_json::from_str::<PersistedGame>(json)
        .map_err(|error| sqlx::Error::Decode(error.into()))?;
    let seats = match schema_version {
        0 => seats_from_legacy(
            &LegacyGame {
                game_id: &persisted.id,
                status: persisted.status,
                turn: persisted.turn_number,
                moves: &persisted.moves,
                invitations,
                player_names,
            },
            persisted.participants,
        ),
        _ => persisted.seats.into_iter().map(Into::into).collect(),
    };
    let rules =
        VariantRules::try_from(persisted.rules).expect("persisted variant rules should be valid");
    let board = game_wire::board_from_dto(&persisted.board, &rules.alphabet)
        .expect("persisted board should be valid");
    let dictionary = rules_shared::dictionary_by_name(&rules.language)
        .expect("persisted rules should reference a known dictionary");
    let state = GameState::from_board(board, &rules, dictionary);
    Ok(GameSession::from_snapshot(GameSnapshot {
        id: persisted.id,
        status: persisted.status,
        variant: persisted.variant,
        language: persisted.language,
        board_layout: persisted.board_layout,
        turn: persisted.turn_number,
        current_seat: persisted.current_seat,
        winner_seat: persisted.winner_seat,
        final_bonus_seat: persisted.final_bonus_seat,
        final_bonus_points: persisted.final_bonus_points,
        creator_player_id: persisted.creator_player_id,
        removed_by_creator: persisted.removed_by_creator,
        random_seed: persisted.random_seed,
        rules,
        state: Box::new(state),
        bag: persisted.bag,
        seats,
        moves: persisted.moves,
        messages: persisted.messages,
        last_scoring_turn: persisted.last_scoring_turn,
        move_time_limit_seconds: persisted.move_time_limit_seconds,
        turn_started_at: persisted.turn_started_at,
        started_at: persisted.started_at,
        ended_at: persisted.ended_at,
        version: persisted.version,
    }))
}

pub async fn list_game_ids(pool: &Pool<Sqlite>) -> Result<Vec<String>, sqlx::Error> {
    let rows = sqlx::query("select id from games order by created_at desc")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| row.get::<String, _>(0))
        .collect())
}

/// Games that reached a terminal state more than `cutoff` ago — `ended_at`
/// is stamped on the `GameSession` by `end_game` the moment its status
/// becomes `Finished` *or* `Aborted`, and `save_game` writes it to the column
/// this reads.
///
/// Both terminal states, not just `Finished`: an aborted game is every bit
/// as dead as a finished one, and matching on `'finished'` alone (which this
/// did before `Aborted` existed) left abandoned games accumulating in the
/// database forever with nothing to ever collect them.
pub async fn list_terminal_game_ids_older_than(
    pool: &Pool<Sqlite>,
    cutoff: i64,
) -> Result<Vec<String>, sqlx::Error> {
    let rows = sqlx::query(
        "select id from games where status in ('finished', 'aborted') and ended_at < ?1",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| row.get::<String, _>(0))
        .collect())
}

/// The latest move's time per game id: the most recent move's `created_at`,
/// falling back to the game's own `created_at` if no moves have been made
/// yet. What the games list and the admin listing call a game's last activity.
/// It is a different reading from `games.last_activity_at`, which is RET-3's
/// (a seat or a keep on a game not yet started; the retention countdown reads
/// it) and which a move never sets.
pub async fn last_move_by_game(
    pool: &Pool<Sqlite>,
) -> Result<std::collections::HashMap<String, i64>, sqlx::Error> {
    let rows = sqlx::query(
        "select
            g.id,
            coalesce(
                (select max(m.created_at) from game_moves m where m.game_id = g.id),
                g.created_at
            ) as last_activity_at
         from games g",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| (row.get::<String, _>(0), row.get::<i64, _>(1)))
        .collect())
}

/// `created_at` per game id — a separate lookup rather than a field on
/// `GameSession` itself, same reasoning as `last_move_by_game`: nothing
/// in the in-memory session model needs it, only the admin listing does.
pub async fn created_at_by_game(
    pool: &Pool<Sqlite>,
) -> Result<std::collections::HashMap<String, i64>, sqlx::Error> {
    let rows = sqlx::query("select id, created_at from games")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.get::<String, _>(0), row.get::<i64, _>(1)))
        .collect())
}

// ========== Admin Functions ==========

/// Every account, newest first, joined to its rating row. A `left join`
/// rather than an inner one: `player_ratings` only has a row once a subject
/// has finished a rated game, and an operator listing that quietly omitted
/// every account that hasn't played yet would be worse than useless — those
/// are exactly the rows worth looking at. An unrated account comes back with
/// `rating: None` and `games_rated: 0`.
///
/// Returns the DTO directly rather than a `PlayerRecord`: this is the only
/// caller, the shape is a join across two tables that no record type
/// mirrors, and `PlayerRecord` carries a `password_hash` this has no reason
/// to read.
pub async fn list_player_summaries(
    pool: &Pool<Sqlite>,
) -> Result<Vec<api::AdminPlayerSummaryDto>, sqlx::Error> {
    let rows = sqlx::query(
        "select p.id, p.display_name, coalesce(p.email, ''), p.created_at, p.last_seen_at,
                r.rating, coalesce(
                    (select sum(games_rated) from player_ratings where player_id = p.id), 0)
         from players p
         left join player_ratings r
             on r.player_id = p.id
            and r.edition = (select edition from player_ratings
                             where player_id = p.id
                             order by updated_at desc, edition limit 1)
         order by p.created_at desc",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| api::AdminPlayerSummaryDto {
            id: r.get(0),
            display_name: r.get(1),
            email: r.get(2),
            created_at: r.get(3),
            last_seen_at: r.get(4),
            rating: r.get(5),
            games_rated: r.get(6),
        })
        .collect())
}

/// Sets a person's password hash. A row with no email is a bot's account, which
/// has no password: it is left as it is, and `false` is returned as for no row.
pub async fn update_player_password(
    pool: &Pool<Sqlite>,
    player_id: &str,
    password_hash: &str,
) -> Result<bool, sqlx::Error> {
    write_password_hash(pool, player_id, password_hash).await
}

/// The one statement that changes an account's password hash, on its own or in
/// a transaction, so that no caller can give a bot's account one.
async fn write_password_hash(
    executor: impl sqlx::SqliteExecutor<'_>,
    player_id: &str,
    password_hash: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "update players set password_hash = ?1, updated_at = ?2
             where id = ?3 and email is not null",
    )
    .bind(password_hash)
    .bind(now_unix_seconds())
    .bind(player_id)
    .execute(executor)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Updates display name and/or email — unlike `update_player_password`,
/// doesn't invalidate other sessions (see `UpdatePlayerDetailsRequest`'s doc
/// comment on why these don't need the same "start fresh" treatment). Only
/// the fields that are `Some` change; a `None` leaves that column as-is.
pub async fn update_player_details(
    pool: &Pool<Sqlite>,
    player_id: &str,
    display_name: Option<&str>,
    email: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let now = now_unix_seconds();
    // Keep the folded column in step with any display-name change (it's what
    // login/uniqueness match on — see `fold_display_name`). Folded in Rust and
    // passed as its own bind, since SQLite can't compute the Unicode fold.
    let folded = display_name.map(fold_display_name);
    let result = sqlx::query(
        "update players
         set display_name = coalesce(?1, display_name),
             display_name_folded = coalesce(?2, display_name_folded),
             email = coalesce(?3, email),
             updated_at = ?4
         where id = ?5",
    )
    .bind(display_name)
    .bind(folded)
    .bind(email)
    .bind(now)
    .bind(player_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Sets a player's password and deletes every session they have, in one
/// transaction — the admin reset (ACC-6). Either both happen or neither, so a
/// failure leaves the account as it was and the operator re-runs the reset.
/// `false` when no player has this id or the account is a bot's, with nothing
/// changed.
pub async fn reset_player_password_and_end_sessions(
    pool: &Pool<Sqlite>,
    player_id: &str,
    password_hash: &str,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    if !write_password_hash(&mut *tx, player_id, password_hash).await? {
        return Ok(false);
    }
    sqlx::query("delete from sessions where player_id = ?1")
        .bind(player_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// Signs out every session for this player — after a password change, the
/// emailed reset and the admin CLI's `users sign-out`, so a leaked or stolen
/// session token stops working the moment the account holder or an operator
/// reacts to it.
pub async fn invalidate_sessions_for_player(
    pool: &Pool<Sqlite>,
    player_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("delete from sessions where player_id = ?1")
        .bind(player_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Deletes a player. **The schema does the rest** (migration 0009): their
/// sessions, outstanding password-reset tokens, invitations sent and received,
/// rating record and rating history go with the account (`on delete cascade`),
/// and a seat of theirs in a game is unclaimed (`on delete set null`) rather than
/// deleted, as an anonymous, never-claimed seat already behaves.
///
/// The rating rows go because they belong to the account: left behind, `GET
/// /players/{id}/stats` would keep serving a deleted account's rating and
/// history indefinitely. The reset tokens go for the same reason: a live
/// emailed link must not outlive the account it was issued for.
pub async fn delete_player(pool: &Pool<Sqlite>, player_id: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("delete from players where id = ?1")
        .bind(player_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Deletes a game and everything that belongs to it: its seats, moves, chat,
/// invitations and log go by the foreign keys (`on delete cascade`, migration
/// 0009). Doesn't touch player accounts. This is the database side only: delete
/// a game through `app::delete_game`, which takes the game's lock, retires it
/// from the in-memory `AppState.games` map and sends the deleted notice.
///
/// **`rating_history` survives.** A player's rating history belongs to the
/// player rather than to the games that produced it (docs/4.1.0-rules.md,
/// ACC-3 and RET-2), and it is what makes deleting games acceptable at all:
/// every game is deleted eventually, so history that went with them would mean
/// nobody had one. Each point's `game_id` becomes null (`on delete set null`),
/// which `RatingPointDto` tells a client as no game (#66), where a surviving ID
/// would name a game nobody can open.
///
/// What this deliberately does *not* do is unwind the rating itself:
/// `player_ratings.rating` keeps the value this game moved it to. Recomputing
/// every subsequent game's ELO to excise one result is far more than a delete
/// should do.
pub async fn delete_game(pool: &Pool<Sqlite>, game_id: &str) -> Result<bool, sqlx::Error> {
    // One statement: the foreign keys delete the game's moves, messages, seats,
    // invitations and log, and set `rating_history.game_id` to null.
    let result = sqlx::query("delete from games where id = ?1")
        .bind(game_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn upsert_engine_profiles(
    pool: &Pool<Sqlite>,
    profiles: &[api::EngineProfileDto],
) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    for profile in profiles {
        let capabilities_json = serde_json::json!({
            "supports_timed_play": profile.supports_timed_play,
            "supports_analysis": profile.supports_analysis,
            "supports_ranking": profile.supports_ranking,
        })
        .to_string();

        sqlx::query(
            "insert into engine_profiles (
                id, name, version, author, description, capabilities_json, created_at, updated_at
            ) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            on conflict(id) do update set
                name = excluded.name,
                version = excluded.version,
                author = excluded.author,
                description = excluded.description,
                capabilities_json = excluded.capabilities_json,
                updated_at = excluded.updated_at",
        )
        .bind(&profile.id)
        .bind(&profile.name)
        .bind(&profile.version)
        .bind(&profile.author)
        .bind(&profile.description)
        .bind(capabilities_json)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await?;
    }

    Ok(())
}

// ========== Authentication Functions ==========

/// What an account can sign in with: a person has an address and a password
/// hash, a bot has neither (71-09, *A bot account's `players` row*). The rule is
/// Rust's, not a check in the database: a row that breaks it cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credentials {
    Human {
        email: String,
        password_hash: String,
    },
    Bot,
}

#[derive(Debug, Clone)]
pub struct PlayerRecord {
    pub id: String,
    pub display_name: String,
    pub credentials: Credentials,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_seen_at: Option<i64>,
}

impl PlayerRecord {
    /// The address of a person's account; a bot has none.
    pub fn email(&self) -> Option<&str> {
        match &self.credentials {
            Credentials::Human { email, .. } => Some(email),
            Credentials::Bot => None,
        }
    }

    /// The hash of a person's password; a bot has none, so no password signs in
    /// to its account.
    pub fn password_hash(&self) -> Option<&str> {
        match &self.credentials {
            Credentials::Human { password_hash, .. } => Some(password_hash),
            Credentials::Bot => None,
        }
    }

    pub fn is_bot(&self) -> bool {
        self.credentials == Credentials::Bot
    }
}

/// The suffix that makes a display name a bot's: a space and `(bot)`.
const BOT_NAME_SUFFIX: &str = " (bot)";

/// What a name is compared as when the rule asks whether it ends in `(bot)`:
/// `g(x) = remove_whitespace(lower(skeleton(NFKC(x))))`. NFKC turns full-width
/// letters and brackets and no-break spaces into their plain forms; the UTS #39
/// confusable skeleton reads a Greek omicron as an `o` (and maps `0` to `O`, so
/// a `b0t` reads as `bot` after the lower-casing), and drops the invisible
/// characters it ignores; every whitespace character is then removed, so that no
/// spacing hides the suffix.
fn bot_name_skeleton(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let nfkc = name.nfkc().collect::<String>();
    unicode_security::confusable_detection::skeleton(&nfkc)
        .collect::<String>()
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// Whether a display name is a bot's or looks like one: `g(lower(name))` or
/// `g(upper(name))` ([`bot_name_skeleton`] is `g`) ends with `g("(bot)")`. Both
/// cases are asked because a capital reads as a different letter than its small
/// one (Greek capital `ΒΟΤ` is `BOT`; the small letters are not). So
/// `Alice (bot)`, `Alice(bot)`, `Alice (BOT)  `, `Alice (bοt)` (Greek omicron),
/// `Alice (ΒΟΤ)`, `Alice (b0t)`, `Alice（bot）` (full-width) and
/// `Alice\u{a0}(bot)` all are, and `Bottom`, `Alice (bots)`, `Robot` and
/// `Alice (bot) x` are not (71-09; the design authority, 2026-12-14). No player
/// can register or rename to one, so a bot's name never clashes with a person's
/// and a name that only looks like a bot's cannot defeat the rule. **The one
/// place the rule is written**: registration, rename, the bot list's stem and
/// the pre-deploy read all ask it. The reading of an account row does not: it
/// goes by credentials ([`player_from_row`]).
pub fn is_bot_display_name(name: &str) -> bool {
    let suffix = bot_name_skeleton("(bot)");
    bot_name_skeleton(&name.to_lowercase()).ends_with(&suffix)
        || bot_name_skeleton(&name.to_uppercase()).ends_with(&suffix)
}

/// What precedes a bot's ` (bot)` in its display name (the engine's id for the
/// account the migration makes), for a name that is a bot's by
/// [`is_bot_display_name`] and is written as a bot's account is: a space, then
/// `(bot)` in any case, then trailing spaces. The spaces before the suffix are
/// dropped. `None` for any other name, a look-alike (`Alice(bot)`,
/// `Alice (bοt)`) included: that is refused as a name, and is no engine's.
pub fn bot_name_stem(name: &str) -> Option<&str> {
    if !is_bot_display_name(name) {
        return None;
    }
    let trimmed = name.trim_end_matches(' ');
    let cut = trimmed.len().checked_sub("(bot)".len())?;
    if !trimmed.is_char_boundary(cut) || !trimmed[cut..].eq_ignore_ascii_case("(bot)") {
        return None;
    }
    let stem = &trimmed[..cut];
    stem.ends_with(' ').then(|| stem.trim_end_matches(' '))
}

/// How the read of the bot names opens a database: read-only, and never
/// creating it, whatever the URL asks (`?mode=rwc` included).
fn read_only_options(database_url: &str) -> Result<SqliteConnectOptions, sqlx::Error> {
    Ok(SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(false)
        .read_only(true))
}

/// What the read of production before the 1.0.0 deploy finds (`server
/// --list-bot-names`; 4.4.2's 0009 row and 4.2.5 *Display names*).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DisplayNameReport {
    /// Every account whose display name is a bot's or looks like one, as
    /// `(id, display_name, has_credentials)`, oldest first. `has_credentials` is
    /// true for a person (an address and a password hash) and false for a bot.
    /// A name a person registered before the rule was widened is found here, and
    /// renaming such a person is the owner's decision.
    pub bot_names: Vec<(String, String, bool)>,
    /// Groups of two or more accounts whose names fold to one value under the
    /// current fold: the start-up rebuild of `display_name_folded` would stop on
    /// each (R10). Ids only.
    pub collisions: Vec<Vec<String>>,
    /// A person's account whose stored name breaks the rules a name is now set
    /// by (invisible characters, length, characters, reserved), as `(id,
    /// display_name, what it breaks)`. **Informational**: stored names are
    /// grandfathered and the person signs in as before. A bot's account is not
    /// listed: the server names it, not a person.
    pub rule_breaking: Vec<(String, String, String)>,
}

/// Reads the accounts' display names for the 1.0.0 deploy's pre-flight.
/// **A read only**: the database is opened read-only, is not migrated and is not
/// created, so nothing in it changes.
pub async fn read_display_name_report(
    database_url: &str,
) -> Result<DisplayNameReport, sqlx::Error> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(read_only_options(database_url)?)
        .await?;
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "select id, display_name, email is not null and password_hash is not null
         from players order by created_at, id",
    )
    .fetch_all(&pool)
    .await?;
    pool.close().await;
    let folds: Vec<(String, String)> = rows
        .iter()
        .map(|(id, name, _)| (id.clone(), fold_display_name(name)))
        .collect();
    let rule_breaking = rows
        .iter()
        .filter(|(_, _, person)| *person)
        .filter_map(|(id, name, _)| {
            let mapped = crate::display_name::map_display_name(name);
            let broken = if mapped != *name {
                Some(
                    "changes under mapping (invisible characters, typographic marks or spacing)"
                        .to_string(),
                )
            } else {
                crate::display_name::validate_display_name(&mapped)
                    .err()
                    .map(|refusal| refusal.to_string())
            };
            broken.map(|rule| (id.clone(), name.clone(), rule))
        })
        .collect();
    Ok(DisplayNameReport {
        collisions: fold_collisions(&folds),
        rule_breaking,
        bot_names: rows
            .into_iter()
            .filter(|(_, name, _)| is_bot_display_name(name))
            .collect(),
    })
}

/// The display name of the account a listed engine's bot plays under:
/// `<engine> (bot)`.
pub fn bot_display_name(engine: &str) -> String {
    format!("{engine}{BOT_NAME_SUFFIX}")
}

// Only ever interpolated into SQL as a constant, which is the audit each
// `AssertSqlSafe(format!(...))` of it relies on: every value is bound.
const PLAYER_COLUMNS: &str =
    "id, display_name, email, password_hash, created_at, updated_at, last_seen_at";

/// Reads a `players` row selected with [`PLAYER_COLUMNS`]. **A row is classed by
/// its credentials, never by its name**: no address and no password hash is a
/// bot; both is a person; anything else is an error. So a person who registered
/// under a name the rule now refuses (`Zed(bot)`) loads and signs in as before.
fn player_from_row(row: sqlx::sqlite::SqliteRow) -> Result<PlayerRecord, sqlx::Error> {
    let id: String = row.get(0);
    let display_name: String = row.get(1);
    let email: Option<String> = row.get(2);
    let password_hash: Option<String> = row.get(3);
    let credentials = match (email, password_hash) {
        (None, None) => Credentials::Bot,
        (Some(email), Some(password_hash)) => Credentials::Human {
            email,
            password_hash,
        },
        _ => {
            return Err(sqlx::Error::Decode(
                format!("the account {id} has an address or a password hash but not both").into(),
            ));
        }
    };
    Ok(PlayerRecord {
        id,
        display_name,
        credentials,
        created_at: row.get(4),
        updated_at: row.get(5),
        last_seen_at: row.get(6),
    })
}

pub async fn create_player(
    pool: &Pool<Sqlite>,
    id: &str,
    display_name: &str,
    email: &str,
    password_hash: &str,
) -> Result<PlayerRecord, sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query(
        "insert into players (id, display_name, display_name_folded, email, password_hash, created_at, updated_at)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(id)
    .bind(display_name)
    .bind(fold_display_name(display_name))
    .bind(email)
    .bind(password_hash)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;

    Ok(PlayerRecord {
        id: id.to_string(),
        display_name: display_name.to_string(),
        credentials: Credentials::Human {
            email: email.to_string(),
            password_hash: password_hash.to_string(),
        },
        created_at: now,
        updated_at: now,
        last_seen_at: None,
    })
}

/// Makes the account of a bot: `display_name` is `<engine> (bot)`, and the row
/// has no address and no password hash. Registration cannot make one; the
/// migration makes those of the engines that had ratings, and the server makes
/// the rest of a default bot list at start-up.
pub async fn create_bot_player(
    pool: &Pool<Sqlite>,
    id: &str,
    display_name: &str,
) -> Result<PlayerRecord, sqlx::Error> {
    debug_assert!(is_bot_display_name(display_name));
    let now = now_unix_seconds();
    sqlx::query(
        "insert into players (id, display_name, display_name_folded, created_at, updated_at)
         values (?1, ?2, ?3, ?4, ?4)",
    )
    .bind(id)
    .bind(display_name)
    .bind(fold_display_name(display_name))
    .bind(now)
    .execute(pool)
    .await?;
    Ok(PlayerRecord {
        id: id.to_string(),
        display_name: display_name.to_string(),
        credentials: Credentials::Bot,
        created_at: now,
        updated_at: now,
        last_seen_at: None,
    })
}

/// Case-**insensitive** lookup by display name, Unicode-aware (see
/// [`fold_display_name`], which maps the entered name first), so a player logs
/// in as "alice"/"ALICE"/"José"/"josé" interchangeably. The name is stored and
/// shown as mapped, case preserved — only the *match* is folded. Backs login,
/// the registration "already taken" check, and the update-details check, so all
/// three fold identically; the
/// `idx_players_display_name_folded` unique index (migration 0006) is the
/// matching DB-level guarantee against a case-variant slipping in via a race.
pub async fn get_player_by_name(
    pool: &Pool<Sqlite>,
    display_name: &str,
) -> Result<Option<PlayerRecord>, sqlx::Error> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "select {PLAYER_COLUMNS} from players where display_name_folded = ?1"
    )))
    .bind(fold_display_name(display_name))
    .fetch_optional(pool)
    .await?;

    row.map(player_from_row).transpose()
}

/// Exact match on the stored email, unlike `get_player_by_name`, which compares
/// folds — email normalization (trimming, lowercasing) is the caller's job.
///
/// `players.email` deliberately has no `unique` constraint (unlike
/// `display_name`) — one person legitimately running several identities
/// under the same email (the project owner's own multi-account testing
/// setup, at minimum) is an accepted use case, not a bug. The tradeoff this
/// creates: if duplicates exist, `fetch_optional` returns whichever row the
/// query planner visits first, so a `/auth/forgot-password` request can
/// only ever reach one of that email's accounts, arbitrarily, never "all
/// accounts with this email" or "let the requester choose." Acceptable for
/// now — this app has no real user base depending on account recovery — but
/// worth revisiting (e.g. reset-all-matching-accounts, or a picker) if that
/// ever changes.
pub async fn get_player_by_email(
    pool: &Pool<Sqlite>,
    email: &str,
) -> Result<Option<PlayerRecord>, sqlx::Error> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "select {PLAYER_COLUMNS} from players where email = ?1"
    )))
    .bind(email)
    .fetch_optional(pool)
    .await?;

    row.map(player_from_row).transpose()
}

/// Prefix match for the "invite by name" autocomplete — a live-typing UX needs
/// something a caller can actually browse toward, unlike `get_player_by_name`'s
/// exact match. The prefix is mapped and folded as every name is
/// ([`fold_display_name`]) and matched against `display_name_folded`, so a
/// name that can be created can be found (#336). Only returns display names
/// (not full records): nothing else about a player belongs in a
/// search-suggestions payload. `limit` keeps a broad/short query (e.g. a single
/// letter) from returning the whole players table.
pub async fn search_players_by_name_prefix(
    pool: &Pool<Sqlite>,
    prefix: &str,
    limit: i64,
) -> Result<Vec<String>, sqlx::Error> {
    let folded = fold_display_name(prefix);
    let pattern = format!(
        "{}%",
        folded
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let rows = sqlx::query(
        "select display_name from players
         where display_name_folded like ?1 escape '\\'
         order by display_name
         limit ?2",
    )
    .bind(pattern)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

pub async fn get_player_by_id(
    pool: &Pool<Sqlite>,
    id: &str,
) -> Result<Option<PlayerRecord>, sqlx::Error> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "select {PLAYER_COLUMNS} from players where id = ?1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?;

    row.map(player_from_row).transpose()
}

#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub id: String,
    pub player_id: String,
    pub token_hash: Option<String>,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: Option<i64>,
    /// Captured from `RegisterPlayerRequest`/`LoginPlayerRequest` at
    /// creation time — stored explicitly (not just inferred from
    /// `expires_at` being `None`) so it's a readable record of intent
    /// rather than something reconstructed from another field's absence.
    pub stay_logged_in: bool,
}

/// Absolute maximum session lifetime. Even a continuously-active session
/// must re-authenticate once it passes this — `expires_at` is set to
/// `created_at + this` at creation and never extended. Uniform for every
/// session: `stay_logged_in` no longer affects server-side expiry, it's
/// purely a client concern (whether the token is persisted across a browser
/// restart). See `app::auth::session_expiry`.
pub const SESSION_MAX_LIFETIME_SECS: i64 = 10 * 24 * 60 * 60;

/// Idle window: a session unused (no authenticated request) for longer than
/// this is treated as logged out, whichever comes first with the absolute
/// cap above. Sliding — `last_seen_at` is bumped on activity (throttled by
/// `LAST_SEEN_BUMP_THROTTLE_SECS`). Enforced in `app::common::player_id_for_token`
/// (rejects the token) and in `delete_expired_sessions` (prunes the row).
pub const SESSION_IDLE_WINDOW_SECS: i64 = 48 * 60 * 60;

/// Only rewrite `last_seen_at` when it's staler than this, so an actively
/// used session doesn't cause a DB write on every single request (the idle
/// window is days, so minute-scale precision is plenty).
pub const LAST_SEEN_BUMP_THROTTLE_SECS: i64 = 15 * 60;

pub async fn create_session(
    pool: &Pool<Sqlite>,
    id: &str,
    player_id: &str,
    token_hash: &str,
    stay_logged_in: bool,
    expires_at: Option<i64>,
) -> Result<SessionRecord, sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query(
        "insert into sessions (id, player_id, token_hash, created_at, last_seen_at, expires_at, stay_logged_in)
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(id)
    .bind(player_id)
    .bind(token_hash)
    .bind(now)
    .bind(now)
    .bind(expires_at)
    .bind(stay_logged_in)
    .execute(pool)
    .await?;

    // Creating a session *is* the person showing up, so seed their
    // player-level last-seen here as well as on later activity. Without this
    // the throttled bump in `player_id_for_token` never fires for a new
    // session (its idle time starts at zero), so someone who logged in and
    // played for ten minutes would still read as never seen.
    //
    // Best-effort on purpose: the session above is already committed, so
    // returning Err here would report a failed login to the caller while a
    // perfectly valid session exists. A stale activity timestamp is the
    // better failure.
    let _ = update_player_last_seen(pool, player_id).await;

    Ok(SessionRecord {
        id: id.to_string(),
        player_id: player_id.to_string(),
        token_hash: Some(token_hash.to_string()),
        created_at: now,
        last_seen_at: now,
        expires_at,
        stay_logged_in,
    })
}

pub async fn get_session_by_token_hash(
    pool: &Pool<Sqlite>,
    token_hash: &str,
) -> Result<Option<SessionRecord>, sqlx::Error> {
    let row = sqlx::query(
        "select id, player_id, token_hash, created_at, last_seen_at, expires_at, stay_logged_in
         from sessions where token_hash = ?1",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| SessionRecord {
        id: r.get(0),
        player_id: r.get(1),
        token_hash: r.get(2),
        created_at: r.get(3),
        last_seen_at: r.get(4),
        expires_at: r.get(5),
        stay_logged_in: r.get(6),
    }))
}

pub async fn get_session_by_id(
    pool: &Pool<Sqlite>,
    id: &str,
) -> Result<Option<SessionRecord>, sqlx::Error> {
    let row = sqlx::query(
        "select id, player_id, token_hash, created_at, last_seen_at, expires_at, stay_logged_in
         from sessions where id = ?1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| SessionRecord {
        id: r.get(0),
        player_id: r.get(1),
        token_hash: r.get(2),
        created_at: r.get(3),
        last_seen_at: r.get(4),
        expires_at: r.get(5),
        stay_logged_in: r.get(6),
    }))
}

/// Lazy cleanup, same pattern as `expire_old_finished_games`/the
/// move-time-limit retirement — checked whenever something relevant is
/// touched (see the `list_games` call site), not a background scheduler.
/// Prunes a session once it hits *either* limit: past its absolute
/// `expires_at`, or idle (no `last_seen_at` bump) for longer than
/// `SESSION_IDLE_WINDOW_SECS`. The idle clause is what finally bounds
/// `stay_logged_in` rows, which used to have `expires_at is null` and so
/// lived forever. (`expires_at`/`last_seen_at` are unix-second strings, all
/// the same width in this era, so string `<` matches numeric `<`.)
/// Is anybody signed in as this account right now?
///
/// "Live" is the exact inverse of what `delete_expired_sessions` below removes,
/// and deliberately written to mirror it line for line: a session is live while
/// it has not passed its absolute expiry *and* has been seen inside the idle
/// window. If those two rules ever diverge, an account could be refused
/// deletion for a session the sweep has already decided is dead.
/// One day's record of what the database holds. See migration 0007.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseSizeRow {
    pub recorded_on: String,
    pub recorded_at: i64,
    pub players: i64,
    pub sessions: i64,
    pub games: i64,
    pub invitations: i64,
    pub chat_messages: i64,
    pub database_bytes: i64,
    pub games_in_memory: i64,
}

/// Records today's row, unless today already has one.
///
/// `insert or ignore` against the day's primary key, so "once a day" is settled
/// by the schema rather than by a check-then-write that two concurrent callers
/// could both pass. Returns whether a row was actually written, which is what
/// lets the caller log the first write of the day and stay quiet afterwards.
pub async fn record_database_size(
    pool: &Pool<Sqlite>,
    games_in_memory: i64,
) -> Result<bool, sqlx::Error> {
    let now = now_unix_seconds();
    // Each table is a literal, so its count is a `&'static str` that sqlx 0.9
    // accepts as SQL without an `AssertSqlSafe`.
    let players: i64 = sqlx::query_scalar("select count(*) from players")
        .fetch_one(pool)
        .await?;
    let sessions: i64 = sqlx::query_scalar("select count(*) from sessions")
        .fetch_one(pool)
        .await?;
    let games: i64 = sqlx::query_scalar("select count(*) from games")
        .fetch_one(pool)
        .await?;
    let invitations: i64 = sqlx::query_scalar("select count(*) from game_invitations")
        .fetch_one(pool)
        .await?;
    // `game_messages` — the chat table's name predates the feature being called
    // chat anywhere else. Named for what it holds in the row below.
    let chat_messages: i64 = sqlx::query_scalar("select count(*) from game_messages")
        .fetch_one(pool)
        .await?;

    // The file as SQLite sees it, free pages included — which is the honest
    // number, since a delete releases pages for reuse without returning them.
    let page_count: i64 = sqlx::query_scalar("pragma page_count")
        .fetch_one(pool)
        .await?;
    let page_size: i64 = sqlx::query_scalar("pragma page_size")
        .fetch_one(pool)
        .await?;

    let result = sqlx::query(
        "insert or ignore into database_size_history
           (recorded_on, recorded_at, players, sessions, games, invitations,
            chat_messages, database_bytes, games_in_memory)
         values (date(?1, 'unixepoch'), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .bind(now)
    .bind(players)
    .bind(sessions)
    .bind(games)
    .bind(invitations)
    .bind(chat_messages)
    .bind(page_count * page_size)
    .bind(games_in_memory)
    .execute(pool)
    .await?;

    Ok(result.rows_affected() > 0)
}

/// The most recent days first, for the admin CLI.
pub async fn list_database_size_history(
    pool: &Pool<Sqlite>,
    limit: i64,
) -> Result<Vec<DatabaseSizeRow>, sqlx::Error> {
    let rows = sqlx::query(
        "select recorded_on, recorded_at, players, sessions, games, invitations,
                chat_messages, database_bytes, games_in_memory
         from database_size_history
         order by recorded_on desc
         limit ?1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| DatabaseSizeRow {
            recorded_on: r.get(0),
            recorded_at: r.get(1),
            players: r.get(2),
            sessions: r.get(3),
            games: r.get(4),
            invitations: r.get(5),
            chat_messages: r.get(6),
            database_bytes: r.get(7),
            games_in_memory: r.get(8),
        })
        .collect())
}

pub async fn has_live_session(pool: &Pool<Sqlite>, player_id: &str) -> Result<bool, sqlx::Error> {
    let now = now_unix_seconds();
    let idle_cutoff = now - SESSION_IDLE_WINDOW_SECS;
    let row = sqlx::query(
        "select 1 from sessions
         where player_id = ?1
           and (expires_at is null or expires_at >= ?2)
           and last_seen_at >= ?3
         limit 1",
    )
    .bind(player_id)
    .bind(now)
    .bind(idle_cutoff)
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some())
}

pub async fn delete_expired_sessions(pool: &Pool<Sqlite>) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    let idle_cutoff = now - SESSION_IDLE_WINDOW_SECS;
    sqlx::query(
        "delete from sessions
         where (expires_at is not null and expires_at < ?1)
            or last_seen_at < ?2",
    )
    .bind(now)
    .bind(idle_cutoff)
    .execute(pool)
    .await?;
    Ok(())
}

/// Deletes the session behind a bearer token — the explicit log-out path.
/// A no-op if the token hash isn't present (already gone / never existed),
/// so the caller never has to distinguish "deleted" from "wasn't there".
pub async fn delete_session_by_token_hash(
    pool: &Pool<Sqlite>,
    token_hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("delete from sessions where token_hash = ?1")
        .bind(token_hash)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update_session_last_seen(pool: &Pool<Sqlite>, id: &str) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query("update sessions set last_seen_at = ?1 where id = ?2")
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The player-level counterpart to `update_session_last_seen`: "when was this
/// person last active", independent of which device they were on.
///
/// Kept as its own column rather than derived from `sessions` because
/// sessions are per-device and get deleted on logout and by expiry cleanup,
/// taking their `last_seen_at` with them — so a max() over sessions reports
/// nothing at all for exactly the dormant accounts an operator most wants to
/// see. Deliberately does not touch `updated_at`, which means "the profile
/// was edited", not "the account was used".
///
/// Written on session creation (login/register) and then, for a live session,
/// under the same `LAST_SEEN_BUMP_THROTTLE_SECS` throttle as the session bump
/// — so this costs no extra write per request, and is accurate to within the
/// throttle window.
pub async fn update_player_last_seen(
    pool: &Pool<Sqlite>,
    player_id: &str,
) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query("update players set last_seen_at = ?1 where id = ?2")
        .bind(now)
        .bind(player_id)
        .execute(pool)
        .await?;
    Ok(())
}

// ========== Password Reset Functions ==========

#[derive(Debug, Clone)]
pub struct PasswordResetTokenRecord {
    pub id: String,
    pub player_id: String,
    pub token_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub consumed_at: Option<i64>,
}

pub async fn create_password_reset_token(
    pool: &Pool<Sqlite>,
    id: &str,
    player_id: &str,
    token_hash: &str,
    expires_at: i64,
) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query(
        "insert into password_reset_tokens (id, player_id, token_hash, created_at, expires_at)
         values (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(id)
    .bind(player_id)
    .bind(token_hash)
    .bind(now)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_password_reset_token_by_hash(
    pool: &Pool<Sqlite>,
    token_hash: &str,
) -> Result<Option<PasswordResetTokenRecord>, sqlx::Error> {
    let row = sqlx::query(
        "select id, player_id, token_hash, created_at, expires_at, consumed_at
         from password_reset_tokens where token_hash = ?1",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| PasswordResetTokenRecord {
        id: r.get(0),
        player_id: r.get(1),
        token_hash: r.get(2),
        created_at: r.get(3),
        expires_at: r.get(4),
        consumed_at: r.get(5),
    }))
}

pub async fn consume_password_reset_token(
    pool: &Pool<Sqlite>,
    id: &str,
) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query("update password_reset_tokens set consumed_at = ?1 where id = ?2")
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Called before issuing a fresh token so an account never has more than
/// one outstanding reset link at a time — otherwise an older, still-valid
/// link sitting in an inbox would stay just as usable as the newest one.
/// Deletes rather than marks-consumed: an unconsumed-but-superseded token
/// isn't "used", it's just moot, and deleting keeps the table from growing
/// unboundedly for accounts that request a reset repeatedly.
pub async fn invalidate_password_reset_tokens_for_player(
    pool: &Pool<Sqlite>,
    player_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("delete from password_reset_tokens where player_id = ?1 and consumed_at is null")
        .bind(player_id)
        .execute(pool)
        .await?;
    Ok(())
}

// ========== Game Invitation Functions ==========

#[derive(Debug, Clone)]
pub struct InvitationRecord {
    pub id: String,
    pub game_id: String,
    /// `None` means an open/stranger invitation, or an email invitation not
    /// yet accepted, or declined by its link (see `invited_email`). An open
    /// one is visible to any logged-in player, and the first to accept takes
    /// the seat.
    pub invited_player_id: Option<String>,
    pub inviting_player_id: String,
    /// The seat's **id**, in the column that was the seat's number: a seat's
    /// number moves when the roster is reordered and at the start, its id never
    /// does (71-04, *Start is the last moment renumbering is free*). A row
    /// written before the seat had an id holds the number the seat had then,
    /// which is the id the same seat is given when its game is loaded
    /// ([`seats_from_legacy`]), so no row needs rewriting.
    pub seat_id: SeatId,
    pub status: String,
    pub created_at: i64,
    pub responded_at: Option<i64>,
    /// Set only for a `SeatClaim::Email` invitation — the address the join
    /// link was sent to. Distinguishes it from a plain open/stranger
    /// invitation (both have `invited_player_id: None` until accepted), most
    /// importantly in `get_open_invitations`, which excludes these: an
    /// email invite is only reachable via its mailed link, not general
    /// browsing.
    pub invited_email: Option<String>,
}

fn invitation_from_row(row: sqlx::sqlite::SqliteRow) -> InvitationRecord {
    InvitationRecord {
        id: row.get(0),
        game_id: row.get(1),
        invited_player_id: row.get(2),
        inviting_player_id: row.get(3),
        seat_id: SeatId(row.get::<i64, _>(4) as u32),
        status: row.get(5),
        created_at: row.get(6),
        responded_at: row.get(7),
        invited_email: row.get(8),
    }
}

// Only ever interpolated into SQL as a constant, which is the audit each
// `AssertSqlSafe(format!(...))` below relies on: no query here formats in a
// value from outside, and every value is bound.
const INVITATION_COLUMNS: &str = "id, game_id, invited_player_id, inviting_player_id, seat_id, status, created_at, responded_at, invited_email";

pub async fn create_invitation(
    pool: &Pool<Sqlite>,
    id: &str,
    game_id: &str,
    invited_player_id: Option<&str>,
    inviting_player_id: &str,
    seat_id: SeatId,
    invited_email: Option<&str>,
) -> Result<InvitationRecord, sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query(
        "insert into game_invitations (id, game_id, invited_player_id, inviting_player_id, seat_id, status, created_at, invited_email)
         values (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7)",
    )
    .bind(id)
    .bind(game_id)
    .bind(invited_player_id)
    .bind(inviting_player_id)
    .bind(seat_id.0 as i64)
    .bind(now)
    .bind(invited_email)
    .execute(pool)
    .await?;

    Ok(InvitationRecord {
        id: id.to_string(),
        game_id: game_id.to_string(),
        invited_player_id: invited_player_id.map(str::to_string),
        inviting_player_id: inviting_player_id.to_string(),
        seat_id,
        status: "pending".to_string(),
        created_at: now,
        responded_at: None,
        invited_email: invited_email.map(str::to_string),
    })
}

pub async fn get_invitations_for_player(
    pool: &Pool<Sqlite>,
    player_id: &str,
) -> Result<Vec<InvitationRecord>, sqlx::Error> {
    let rows = sqlx::query(AssertSqlSafe(format!(
        "select {INVITATION_COLUMNS} from game_invitations where invited_player_id = ?1"
    )))
    .bind(player_id)
    .fetch_all(pool)
    .await?;

    Ok(rows.into_iter().map(invitation_from_row).collect())
}

/// Every game whose rows still mention this player, other than through the
/// creator or a seat — which the caller checks against the loaded sessions
/// (docs/4.1.0-rules.md, DEL-2).
///
/// Deliberately broad. Deleting an account is a data-cleanup command, so
/// anything at all tying it to a game that still exists is reason enough to
/// wait — the games go on their own, and the cost of waiting is nothing
/// against the cost of a game left referring to somebody who is gone.
///
/// - **Invitations, at any status.** A declined one still names the account,
///   and the seat it was for keeps that name on the roster (DEL-3). An
///   accepted one has become a seat, which the caller sees anyway.
/// - **Invitations sent.** The inviter is the creator today, so this is
///   covered twice over — but it is covered here in its own right rather than
///   by coincidence.
/// - **Chat.** A message carries the writer's id and their display name, so a
///   game that still holds one still shows them.
/// - **The game's log.** A row whose `actor_id` is the account, or a chat
///   event whose payload holds its id (DEL-2). A person's change carries the
///   sender's account as its actor, and the sender is already the game's
///   creator, a seat's holder or an invitee, which the other sources find, so
///   this finds nothing more today. It stays because the owner wants an account
///   the log names never deleted, whatever changes the log is given to hold.
pub async fn game_ids_mentioning_player(
    pool: &Pool<Sqlite>,
    player_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let rows = sqlx::query_scalar::<_, String>(
        "select distinct game_id from game_invitations
         where invited_player_id = ?1 or inviting_player_id = ?1
         union
         select distinct game_id from game_messages where player_id = ?1
         union
         select distinct game_id from game_events
         where actor_id = ?1
            or (kind = 'chat_posted' and instr(payload_json, ?1) > 0)",
    )
    .bind(player_id)
    .fetch_all(pool)
    .await?;

    Ok(rows)
}

/// Every invitation (any status) ever created for a game — used to compute
/// each unclaimed seat's `api::SeatInvitationStatus` from its most recent
/// row. Unlike `get_invitations_for_player`/`get_open_invitations`, this
/// isn't filtered to `"pending"` — a rejected or cancelled row is exactly
/// as relevant to "what's this seat's history" as a pending one.
pub async fn get_invitations_for_game(
    pool: &Pool<Sqlite>,
    game_id: &str,
) -> Result<Vec<InvitationRecord>, sqlx::Error> {
    let rows = sqlx::query(AssertSqlSafe(format!(
        "select {INVITATION_COLUMNS} from game_invitations where game_id = ?1"
    )))
    .bind(game_id)
    .fetch_all(pool)
    .await?;

    Ok(rows.into_iter().map(invitation_from_row).collect())
}

/// Pending open/stranger invitations — visible to every logged-in player,
/// not just one specific invitee. Excludes email invitations (also
/// `invited_player_id is null` until accepted): those are only reachable via
/// their mailed link, not general browsing — see `InvitationRecord.
/// invited_email`'s doc comment.
pub async fn get_open_invitations(
    pool: &Pool<Sqlite>,
) -> Result<Vec<InvitationRecord>, sqlx::Error> {
    let rows = sqlx::query(AssertSqlSafe(format!(
        "select {INVITATION_COLUMNS} from game_invitations
         where invited_player_id is null and invited_email is null and status = 'pending'"
    )))
    .fetch_all(pool)
    .await?;

    Ok(rows.into_iter().map(invitation_from_row).collect())
}

/// Looks up a single invitation by id regardless of status — used by the
/// public preview endpoint an email join-link lands on, before the visitor
/// has necessarily registered or logged in.
pub async fn get_invitation_by_id(
    pool: &Pool<Sqlite>,
    invitation_id: &str,
) -> Result<Option<InvitationRecord>, sqlx::Error> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "select {INVITATION_COLUMNS} from game_invitations where id = ?1"
    )))
    .bind(invitation_id)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(invitation_from_row))
}

/// The still-pending invitation (if any) already outstanding for this seat —
/// used to stop a seat from being double-invited while one invite is still
/// awaiting a response.
pub async fn get_pending_invitation_for_seat(
    pool: &Pool<Sqlite>,
    game_id: &str,
    seat_id: SeatId,
) -> Result<Option<InvitationRecord>, sqlx::Error> {
    let row = sqlx::query(AssertSqlSafe(format!(
        "select {INVITATION_COLUMNS} from game_invitations
         where game_id = ?1 and seat_id = ?2 and status = 'pending'"
    )))
    .bind(game_id)
    .bind(seat_id.0 as i64)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(invitation_from_row))
}

pub async fn update_invitation_status(
    pool: &Pool<Sqlite>,
    id: &str,
    status: &str,
) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query("update game_invitations set status = ?1, responded_at = ?2 where id = ?3")
        .bind(status)
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Cancels every invitation of a game that is still pending: an abort gives up
/// every seat (GAME-1), so nobody can answer one of them. Returns how many
/// rows it changed.
pub async fn cancel_pending_invitations(
    pool: &Pool<Sqlite>,
    game_id: &str,
) -> Result<u64, sqlx::Error> {
    let now = now_unix_seconds();
    let result = sqlx::query(
        "update game_invitations set status = 'cancelled', responded_at = ?1
         where game_id = ?2 and status = 'pending'",
    )
    .bind(now)
    .bind(game_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Records the answer to an invitation: its status, when, and who the
/// invitation turned out to be for. The race for a seat is decided in
/// `apply`, under the game's lock, so this only writes what happened.
/// `invited_player_id` is set where it was empty (an open or an emailed
/// invitation, once somebody takes it) and never changed once set.
pub async fn record_invitation_answer(
    pool: &Pool<Sqlite>,
    id: &str,
    status: &str,
    answered_by: Option<&str>,
) -> Result<(), sqlx::Error> {
    let now = now_unix_seconds();
    sqlx::query(
        "update game_invitations
         set status = ?1, responded_at = ?2, invited_player_id = coalesce(invited_player_id, ?3)
         where id = ?4",
    )
    .bind(status)
    .bind(now)
    .bind(answered_by)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

fn status_name(status: &GameStatus) -> &'static str {
    match status {
        GameStatus::Waiting => "waiting",
        GameStatus::Active => "active",
        GameStatus::Finished => "finished",
        GameStatus::Aborted => "aborted",
    }
}

#[cfg(test)]
mod read_only_options_tests {
    use super::read_only_options;

    /// The read opens a database as read-only and not to be created, whatever the
    /// URL asks. Each setting is also what the other relies on in sqlx 0.8: a
    /// read-only open never creates a file, so removing `create_if_missing(false)`
    /// alone changes no behaviour a test can see, and is caught here instead.
    #[test]
    fn the_read_opens_read_only_and_never_creates() {
        let options = read_only_options("sqlite:///x/y.sqlite3?mode=rwc").unwrap();
        let shown = format!("{options:?}");
        assert!(shown.contains("read_only: true"), "{shown}");
        assert!(shown.contains("create_if_missing: false"), "{shown}");
    }
}
