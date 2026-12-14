//! Per-participant outcome/bingo bookkeeping and the ELO-style rating step,
//! both triggered from `persistence::save_game` the moment a game's status
//! transitions into `Finished`. Kept in its own module rather than growing
//! `persistence.rs` further, since this is genuinely separate logic from
//! row (de)serialization — see `crates/server-game/migrations/0002_player_ratings_and_stats.sql`
//! for the schema this reads and writes.

use sqlx::{Pool, Row, Sqlite, Transaction};

use crate::game_state::GameSession;

/// The move type of the very last move recorded, if any — for a `Finished`
/// game this is whichever action actually finished it: `"place"`/
/// `"pass"`/`"exchange"` for someone going out or hitting the scoreless-
/// turn limit, **or `"rack_adjustment"`**, where that finish changed scores
/// (each change is a record of its own, after the move), `"resign"`/`"force_resign"`/`"timeout"` if the very last
/// active seat exited (the game only continues past an individual exit
/// while 2+ active seats remain — see `GameSession::handle_seat_exit`), or
/// `"admin_force_end"` for the admin cleanup tool. `None` only for a game
/// with no moves at all (e.g. admin-force-ending a `Waiting` game that
/// never started). Used only to detect the `admin_force_end` case today —
/// per-seat exit classification for ranking/rating goes through
/// `seat_exit` instead, since a game can have exit moves scattered
/// throughout its history, not just as the last move.
fn terminal_move_type(session: &GameSession) -> Option<&str> {
    session.moves.last().map(|mv| mv.move_type.as_str())
}

/// A game's outcome for one seat, once it's `Finished`. Mutually exclusive —
/// a finished game assigns exactly one of these to every seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Win,
    Loss,
    Tie,
    Timeout,
    Resigned,
}

impl Outcome {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Outcome::Win => "win",
            Outcome::Loss => "loss",
            Outcome::Tie => "tie",
            Outcome::Timeout => "timeout",
            Outcome::Resigned => "resigned",
        }
    }
}

pub struct ParticipantOutcome {
    pub seat_number: u8,
    /// `None` while the game isn't `Finished` yet.
    pub outcome: Option<Outcome>,
    pub bingo_count: i64,
}

/// How a seat that's no longer active left the game — found by looking up
/// *that seat's own* last resignation/force-resignation/timeout move.
/// `Resigned`/`ForceResigned`/`TimedOut` mirrors move type 1:1, but is its
/// own type rather than reusing `Outcome`: a force-resignation and a
/// voluntary resignation are the identical `Outcome::Resigned` stats
/// bucket, but need to be told apart for ranking purposes (only a
/// voluntary resignation is ranked at all — see `settle_ratings`).
enum SeatExit {
    Resigned { move_number: i64 },
    ForceResigned,
    TimedOut,
}

fn seat_exit(session: &GameSession, seat_number: u8) -> Option<SeatExit> {
    session
        .moves
        .iter()
        .rev()
        .find(|mv| {
            mv.seat_number == seat_number
                && matches!(mv.move_type.as_str(), "resign" | "force_resign" | "timeout")
        })
        .map(|mv| match mv.move_type.as_str() {
            "timeout" => SeatExit::TimedOut,
            "force_resign" => SeatExit::ForceResigned,
            _ => SeatExit::Resigned {
                move_number: mv.move_number,
            },
        })
}

/// Pure and safe to call unconditionally on every save, `Finished` or not —
/// once a game is `Finished` its participants/moves never change again, so
/// recomputing this on a later re-save (e.g. `remove_for_player`) always
/// reproduces the exact same values.
pub fn compute_participant_outcomes(session: &GameSession) -> Vec<ParticipantOutcome> {
    let mut bingo_counts = std::collections::HashMap::new();
    for mv in &session.moves {
        if mv.move_type == "place" && mv.positions.len() == 7 {
            *bingo_counts.entry(mv.seat_number).or_insert(0i64) += 1;
        }
    }
    let bingo_count_for = |seat: u8| *bingo_counts.get(&seat).unwrap_or(&0);

    if session.status != api::GameStatus::Finished {
        return session
            .seats()
            .iter()
            .map(|p| ParticipantOutcome {
                seat_number: p.number,
                outcome: None,
                bingo_count: bingo_count_for(p.number),
            })
            .collect();
    }

    // A game can now continue through several individual exits before it
    // actually finishes (see `GameSession::handle_seat_exit`), so there
    // can be any number of resigned/timed-out/force-resigned seats, not
    // just one — win/loss/tie is decided purely among the seats that were
    // still active when the game ended.
    let max_score = session
        .seats()
        .iter()
        .filter(|p| !p.has_left())
        .map(|p| p.score())
        .max();

    session
        .seats()
        .iter()
        .map(|p| {
            let outcome = if p.has_left() {
                match seat_exit(session, p.number) {
                    Some(SeatExit::TimedOut) => Outcome::Timeout,
                    // A force-resignation and a voluntary resignation are
                    // the same stats bucket — only their ranking/rating
                    // treatment differs (see `settle_ratings`).
                    Some(SeatExit::ForceResigned) | Some(SeatExit::Resigned { .. }) | None => {
                        Outcome::Resigned
                    }
                }
            } else {
                match max_score {
                    Some(max) if p.score() == max => {
                        let sharers = session
                            .seats()
                            .iter()
                            .filter(|q| !q.has_left() && q.score() == max)
                            .count();
                        if sharers > 1 {
                            Outcome::Tie
                        } else {
                            Outcome::Win
                        }
                    }
                    _ => Outcome::Loss,
                }
            };
            ParticipantOutcome {
                seat_number: p.number,
                outcome: Some(outcome),
                bingo_count: bingo_count_for(p.number),
            }
        })
        .collect()
}

const RATING_K: f64 = 32.0;
const DEFAULT_RATING: f64 = 1500.0;
const RATING_FLOOR: f64 = 100.0;

/// Runs the ELO-style rating update for a game that just transitioned to
/// `Finished`, inside `tx` (part of the same transaction as the rest of the
/// save, so a crash mid-way can't leave the game Finished with no rating
/// applied and no way to retry). Deliberately conservative about when it
/// writes anything:
///
/// - Skips entirely (no writes, no `games_rated` change) when the game's
///   terminal move was an admin force-end — the one ending with no
///   per-seat signal at all (see `SystemMessage::AdminForceEnd`), so
///   there's nothing to attribute a rating change to.
/// - A seat whose own exit was a force-resignation or a timeout is left
///   out of ranking entirely — not "last", simply not rated by this game
///   at all, same treatment as an unresolvable seat (no `player_id`, e.g. an
///   unclaimed seat on an admin-force-ended `Waiting` game).
/// - Skips entirely if fewer than 2 rankable seats remain.
///
/// The remaining seats rank in two tiers: still-active "finishers" (by
/// score) always outrank voluntary resigners (by resignation recency —
/// the seat that resigned *later* ranks better among resigners), matching
/// a full multi-player example worked through with the user: seats
/// A and B resign in that order, C is force-resigned, D times out, E and
/// F finish with scores 100/200 → F, then E, then B, then A are ranked
/// (highest to lowest); C and D aren't ranked or rated at all. A 2-seat
/// game is the degenerate case of the same rule (one seat exiting always
/// leaves at most one other active, ending the game immediately) — the
/// player who resigns while ahead on points still ranks below the other,
/// which is why voluntary resignation is ranked rather than excluded.
///
/// An account occupying more than one seat in the same game (e.g. two seats
/// both held by the same bot in a "Bot Showdown") is handled by
/// summing that account's per-seat deltas into one net update, *not* by
/// skipping the game — two seats for the identical subject always net to
/// an exact zero contribution from their own mutual pairing (for any pair
/// `(i, j)`, `delta_j = K·((1−S_i) − (1−E_i)) = −delta_i`, regardless of
/// their rank), so this naturally handles pure self-play (nets to zero)
/// and a mixed game (e.g. a human seated against two bot seats, whose
/// combined effect lands as one net update to the bot's row) without any
/// special-casing.
///
/// **A rating is an account's, in the game's edition** (`games.variant`): a
/// bot's account is rated like any other, and a game is rated in the edition it
/// was played in (71-08, *Database*).
pub async fn settle_ratings(
    tx: &mut Transaction<'_, Sqlite>,
    session: &GameSession,
    ended_at: i64,
) -> Result<(), sqlx::Error> {
    if terminal_move_type(session) == Some("admin_force_end") {
        return Ok(());
    }

    // (account, rank_key) per rankable seat. `rank_key`'s
    // first element is the tier — 1 (finisher) always outranks 0
    // (resigner) regardless of the second element, since tuples compare
    // lexicographically — and the second element is the finisher's score,
    // or the resigner's own resignation move number (later = better among
    // resigners). A force-resigned/timed-out seat, or one with no account, is
    // skipped entirely: not ranked, not in the pairwise comparison at all.
    let edition = session.variant.as_str();
    let mut seats: Vec<(String, (u8, i64))> = Vec::new();
    for p in session.seats() {
        let Some(account) = p.holder() else {
            continue;
        };
        let rank_key = if p.has_left() {
            match seat_exit(session, p.number) {
                Some(SeatExit::Resigned { move_number }) => (0u8, move_number),
                // Excluded from ranking entirely, per the user's rule.
                Some(SeatExit::ForceResigned) | Some(SeatExit::TimedOut) => continue,
                // A resigned seat with no matching exit move on record —
                // shouldn't happen in practice, but there's nothing to
                // rank it by, so exclude rather than guess.
                None => continue,
            }
        } else {
            (1u8, p.score() as i64)
        };
        seats.push((account.to_string(), rank_key));
    }
    if seats.len() < 2 {
        return Ok(());
    }

    let mut ratings_before = Vec::with_capacity(seats.len());
    for (id, _) in &seats {
        let row =
            sqlx::query("select rating from player_ratings where player_id = ?1 and edition = ?2")
                .bind(id.as_str())
                .bind(edition)
                .fetch_optional(&mut **tx)
                .await?;
        ratings_before.push(row.map(|r| r.get::<f64, _>(0)).unwrap_or(DEFAULT_RATING));
    }

    let n = seats.len();
    let mut deltas = vec![0.0f64; n];
    for i in 0..n {
        for j in 0..n {
            if i == j {
                continue;
            }
            let s_i = match seats[i].1.cmp(&seats[j].1) {
                std::cmp::Ordering::Greater => 1.0,
                std::cmp::Ordering::Less => 0.0,
                std::cmp::Ordering::Equal => 0.5,
            };
            let e_i = 1.0 / (1.0 + 10f64.powf((ratings_before[j] - ratings_before[i]) / 400.0));
            deltas[i] += (RATING_K / (n as f64 - 1.0)) * (s_i - e_i);
        }
    }

    // Group by account — an account occupying multiple seats gets its
    // deltas (and its pre-game rating, identical across those seats since
    // it's the same DB row) summed into one net update.
    let mut by_account: std::collections::BTreeMap<String, (f64, f64)> =
        std::collections::BTreeMap::new();
    for (i, (id, _)) in seats.iter().enumerate() {
        let entry = by_account
            .entry(id.clone())
            .or_insert((ratings_before[i], 0.0));
        entry.1 += deltas[i];
    }

    for (id, (rating_before, total_delta)) in by_account {
        let rating_after = (rating_before + total_delta).max(RATING_FLOOR);
        sqlx::query(
            "insert into player_ratings (player_id, edition, rating, games_rated, updated_at)
             values (?1, ?2, ?3, 1, ?4)
             on conflict(player_id, edition) do update set
                rating = excluded.rating,
                games_rated = player_ratings.games_rated + 1,
                updated_at = excluded.updated_at",
        )
        .bind(&id)
        .bind(edition)
        .bind(rating_after)
        .bind(ended_at)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "insert into rating_history (id, player_id, edition, game_id, rating_before, rating_after, created_at)
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&id)
        .bind(edition)
        .bind(&session.id)
        .bind(rating_before)
        .bind(rating_after)
        .bind(ended_at)
        .execute(&mut **tx)
        .await?;
    }

    Ok(())
}

/// The account a rating subject is: a player's own, or a bot's, which is the
/// account named `<engine> (bot)` (71-09). `None` for an engine with no account
/// yet, which reads as never rated.
async fn account_of_subject(
    pool: &Pool<Sqlite>,
    subject_kind: &str,
    subject_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    if subject_kind == "player" {
        return Ok(Some(subject_id.to_string()));
    }
    // Found by its name, and a bot's by its credentials: a person who happens
    // to bear the name is no engine's account.
    Ok(crate::persistence::get_player_by_name(
        pool,
        &crate::persistence::bot_display_name(subject_id),
    )
    .await?
    .filter(crate::persistence::PlayerRecord::is_bot)
    .map(|account| account.id))
}

/// A subject's current rating plus aggregate outcome/bingo counters, never
/// erroring for a subject that's never been rated — it just comes back as
/// rating 1500 with every counter at 0. `subject_kind` is `"player"` or
/// `"engine"`; an engine's subject is its bot's account, found by name
/// ([`account_of_subject`]).
///
/// A rating is one for each edition, and this shows the one the account was last
/// rated in, named in `edition`, with the games rated across every edition. 1500
/// and an empty edition where it has none.
pub async fn get_subject_stats(
    pool: &Pool<Sqlite>,
    subject_kind: &str,
    subject_id: &str,
) -> Result<api::PlayerStatsDto, sqlx::Error> {
    let account = account_of_subject(pool, subject_kind, subject_id)
        .await?
        // An id no account has: it matches no row below.
        .unwrap_or_default();

    let outcome_rows = sqlx::query(
        "select outcome, count(*) from game_participants
         where player_id = ?1 and outcome is not null group by outcome",
    )
    .bind(&account)
    .fetch_all(pool)
    .await?;

    let mut wins = 0i64;
    let mut losses = 0i64;
    let mut ties = 0i64;
    let mut timeouts = 0i64;
    let mut resignations = 0i64;
    for row in outcome_rows {
        let outcome: String = row.get(0);
        let count: i64 = row.get(1);
        match outcome.as_str() {
            "win" => wins = count,
            "loss" => losses = count,
            "tie" => ties = count,
            "timeout" => timeouts = count,
            "resigned" => resignations = count,
            _ => {}
        }
    }

    let bingo_count: i64 = sqlx::query(
        "select coalesce(sum(bingo_count), 0) from game_participants where player_id = ?1",
    )
    .bind(&account)
    .fetch_one(pool)
    .await?
    .get(0);

    let last_rated: Option<(f64, String)> = sqlx::query_as(
        "select rating, edition from player_ratings where player_id = ?1
         order by updated_at desc, edition limit 1",
    )
    .bind(&account)
    .fetch_optional(pool)
    .await?;
    let (rating, edition) = last_rated.unwrap_or((DEFAULT_RATING, String::new()));
    let games_rated: i64 = sqlx::query_scalar(
        "select coalesce(sum(games_rated), 0) from player_ratings where player_id = ?1",
    )
    .bind(&account)
    .fetch_one(pool)
    .await?;

    Ok(api::PlayerStatsDto {
        subject_kind: if subject_kind == "player" {
            api::RatingSubjectKind::Player
        } else {
            api::RatingSubjectKind::Engine
        },
        subject_id: subject_id.to_string(),
        edition,
        rating,
        games_rated,
        wins,
        losses,
        ties,
        timeouts,
        resignations,
        bingo_count,
    })
}

/// A subject's rating after every rated game it's played, in every edition,
/// oldest first — the series a rating-over-time graph plots directly. A point
/// whose game has been deleted has no game (#66).
pub async fn get_rating_history(
    pool: &Pool<Sqlite>,
    subject_kind: &str,
    subject_id: &str,
) -> Result<Vec<api::RatingPointDto>, sqlx::Error> {
    let account = account_of_subject(pool, subject_kind, subject_id)
        .await?
        .unwrap_or_default();
    let rows = sqlx::query(
        "select game_id, rating_after, created_at, edition from rating_history
         where player_id = ?1 order by created_at, rowid",
    )
    .bind(account)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| api::RatingPointDto {
            game_id: row.get(0),
            edition: row.get(3),
            rating_after: row.get(1),
            created_at: row.get(2),
        })
        .collect())
}

/// A player's rating right now in `edition`: 1500 for one never rated there.
/// What a game's view shows of each account it mentions (`GameView::players`),
/// in the edition the game is played in.
pub async fn current_player_rating(
    pool: &Pool<Sqlite>,
    player_id: &str,
    edition: &str,
) -> Result<f64, sqlx::Error> {
    let row =
        sqlx::query("select rating from player_ratings where player_id = ?1 and edition = ?2")
            .bind(player_id)
            .bind(edition)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|r| r.get::<f64, _>(0)).unwrap_or(DEFAULT_RATING))
}
