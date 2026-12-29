//! The Game service (71-03, *The one handler*; #268 *#71 WP A: Core Game Lifecycle*): every change to
//! a game goes through `submit`, which applies it, saves it with a row of the
//! game log, and publishes it, under the game's lock and in that order.
//!
//! Rules: 71-03's *One version, moved in one place* (a change that changes
//! nothing saves, logs and publishes nothing; version rises by one for each
//! change; a change has happened only once it is in the database, D69) and
//! 71-08's *Database* (`game_events`: one row for each applied change, with its
//! version, kind and actor; deleted with its game), with GAME-11 (an
//! administrator's abort names the administrator).

use super::tests::{
    create_test_state, create_two_human_game_waiting, loopback_peer, read_json, register_player,
    send_admin, send_empty_auth, send_json_auth, test_database_url,
};
use super::tests_send::*;
use super::*;
use crate::persistence::{LoggedEvent, list_game_events};
use axum::http::Method;
use axum::response::IntoResponse;
use rules_shared::VariantRules;

pub(super) const ALICE: &str = "alice";
pub(super) const BOB: &str = "bob";

pub(super) fn from(sender: &str, message: GameMessage) -> Submission {
    Submission::new(GameCommand::sent_by(PlayerId(sender.to_string()), message))
}

pub(super) fn system(message: SystemMessage) -> Submission {
    Submission::new(GameCommand::System(message))
}

/// A game of Alice (its creator) and Bob, created through the Game service,
/// waiting to start, and in the map.
pub(super) async fn waiting_game(state: &AppState) -> String {
    // Their accounts, which a seat names: a seat's player is a foreign key.
    for name in [ALICE, BOB] {
        if persistence::get_player_by_id(&state.db, name)
            .await
            .expect("the account is looked up")
            .is_none()
        {
            persistence::create_player(&state.db, name, name, &format!("{name}@example.com"), "x")
                .await
                .expect("the account is made");
        }
    }
    let seats = [ALICE, BOB]
        .iter()
        .map(|name| {
            Seat::claimed(
                Some(PlayerId(name.to_string())),
                name.to_string(),
                api::SeatKind::Human,
                None,
            )
        })
        .collect();
    let game = GameSession::new(
        Uuid::new_v4().to_string(),
        seats,
        Some(ALICE.to_string()),
        7,
        VariantRules::official(),
        3600,
    );
    let id = game.id.clone();
    game_service::create(state, game, ALICE, false)
        .await
        .expect("a new game is saved");
    id
}

pub(super) async fn started_game(state: &AppState) -> String {
    let id = waiting_game(state).await;
    submit(state, &id, from(ALICE, GameMessage::Start))
        .await
        .expect("a waiting game starts");
    id
}

pub(super) async fn log(state: &AppState, game_id: &str) -> Vec<LoggedEvent> {
    list_game_events(&state.db, game_id)
        .await
        .expect("the log is read")
}

pub(super) fn kinds(log: &[LoggedEvent]) -> Vec<&str> {
    log.iter().map(|row| row.kind.as_str()).collect()
}

/// The game exactly as memory holds it, which `read_game` does not give: it
/// reloads a game that is unsaved. For a test that asks whether memory is
/// ahead of the database.
pub(super) async fn in_memory(state: &AppState, game_id: &str) -> GameReadGuard {
    game_service::read_handle_for_test(state.game_handle(game_id).await.expect("the game exists"))
        .await
        .expect("the game is not deleted")
}

pub(super) async fn version_of(state: &AppState, game_id: &str) -> i64 {
    state
        .read_game(game_id)
        .await
        .expect("the game exists")
        .version()
}

/// A subscription to a game's channel, as `ALICE` sees it, with the opening
/// state taken: what [`published`] returns is what was told after it.
pub(super) async fn subscribed(state: &AppState, game_id: &str) -> super::events::GameUpdates {
    let mut updates = super::events::updates_for(state, game_id, &PlayerId(ALICE.to_string()))
        .await
        .expect("the creator may watch the game");
    assert!(updates.next().await.is_some(), "the opening state");
    updates
}

pub(super) fn fail_next_saves(state: &AppState, errors: impl IntoIterator<Item = sqlx::Error>) {
    state.save_failures.lock().unwrap().extend(errors);
}

pub(super) fn busy() -> sqlx::Error {
    sqlx::Error::PoolTimedOut
}

pub(super) fn broken() -> sqlx::Error {
    sqlx::Error::Protocol("the disk is on fire".to_string())
}

// ---- the log ----------------------------------------------------------------

#[tokio::test]
async fn a_new_game_is_at_version_one_and_its_log_starts_with_created_by_its_creator() {
    let state = create_test_state(&test_database_url()).await;
    let id = waiting_game(&state).await;

    assert_eq!(version_of(&state, &id).await, 1);
    let rows = log(&state, &id).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].seq, rows[0].version, rows[0].kind.as_str()),
        (1, 1, "created")
    );
    assert_eq!(rows[0].actor_id.as_deref(), Some(ALICE));
    let payload: serde_json::Value = serde_json::from_str(&rows[0].payload_json).unwrap();
    assert_eq!(payload["kind"], "created");
}

#[tokio::test]
async fn each_applied_change_appends_one_row_with_its_version_kind_and_sender() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;

    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .expect("the seat on turn passes");
    submit(
        &state,
        &id,
        from(
            BOB,
            GameMessage::ChatPosted {
                body: "hello".to_string(),
            },
        ),
    )
    .await
    .expect("a seated player chats");

    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        ["created", "started", "passed", "chat_posted"]
    );
    // One row for each change, its place in the game's sequence and the
    // version the change made: the version rises by one for each of them.
    assert_eq!(
        rows.iter()
            .map(|row| (row.seq, row.version))
            .collect::<Vec<_>>(),
        [(1, 1), (2, 2), (3, 3), (4, 4)]
    );
    assert_eq!(
        rows.iter()
            .map(|row| row.actor_id.as_deref())
            .collect::<Vec<_>>(),
        [Some(ALICE), Some(ALICE), Some(ALICE), Some(BOB)]
    );
    assert_eq!(version_of(&state, &id).await, 4);

    // The payload is the event the wire carries: a chat names its author's
    // seat by id, and the account.
    let chat: serde_json::Value = serde_json::from_str(&rows[3].payload_json).unwrap();
    assert_eq!(chat["kind"], "chat_posted");
    assert_eq!(chat["player"], BOB);
    assert!(chat["seat"].is_number(), "{chat}");
    let passed: serde_json::Value = serde_json::from_str(&rows[2].payload_json).unwrap();
    assert_eq!(passed["seat"], 0);
}

/// A pre-start event, a chat included, names its seat by its id, which a swap
/// and the start never change (71-03, *One version, moved in one place*; 71-04).
#[tokio::test]
async fn a_pre_start_event_names_its_seat_by_id_and_still_names_the_right_seat_after_a_swap_and_the_start()
 {
    let state = create_test_state(&test_database_url()).await;
    let id = waiting_game(&state).await;
    let (alice, bob) = (SeatId(0), SeatId(1));

    submit(
        &state,
        &id,
        from(
            BOB,
            GameMessage::ChatPosted {
                body: "ready".to_string(),
            },
        ),
    )
    .await
    .expect("a seated player chats before the start");
    // A third seat, added and withdrawn: the start will drop it and renumber.
    submit(
        &state,
        &id,
        Submission::new(
            GameCommand::sent_by(
                PlayerId(ALICE.to_string()),
                GameMessage::SeatAdded {
                    seat: game_wire::NewSeat::Open,
                },
            )
            .resolving(crate::game_state::Resolved {
                display_name: "Open seat".to_string(),
                ..Default::default()
            }),
        ),
    )
    .await
    .expect("a seat is added");
    submit(
        &state,
        &id,
        from(ALICE, GameMessage::SeatWithdrawn { seat: SeatId(2) }),
    )
    .await
    .expect("and withdrawn");
    submit(
        &state,
        &id,
        from(ALICE, GameMessage::SeatsSwapped { a: alice, b: bob }),
    )
    .await
    .expect("the seats are swapped");
    let chat = |body: &str| from(BOB, GameMessage::ChatPosted { body: body.into() });
    submit(&state, &id, chat("after the swap"))
        .await
        .expect("a chat after the swap");
    submit(&state, &id, from(ALICE, GameMessage::Start))
        .await
        .expect("the game starts");
    submit(&state, &id, chat("after the start"))
        .await
        .expect("a chat after the start");

    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        [
            "created",
            "chat_posted",
            "seat_added",
            "seat_withdrawn",
            "seats_swapped",
            "chat_posted",
            "started",
            "chat_posted"
        ]
    );
    let payload = |index: usize| -> serde_json::Value {
        serde_json::from_str(&rows[index].payload_json).unwrap()
    };
    // The chat names Bob's seat, by its id, and it is still Bob's after the swap
    // moved him to number 0 and the start renumbered the rest.
    assert_eq!(payload(1)["seat"], 1);
    assert_eq!(payload(2)["seat"], 2);
    assert_eq!(payload(3)["seat"], 2);
    assert_eq!(
        (payload(4)["a"].clone(), payload(4)["b"].clone()),
        (0.into(), 1.into())
    );
    assert_eq!(
        payload(5)["seat"],
        1,
        "after the swap, the id and not the number 0"
    );
    assert_eq!(payload(7)["seat"], 1, "after the start, the same");
    let game = state.read_game(&id).await.unwrap();
    assert_eq!(game.seat(bob).unwrap().holder(), Some(BOB));
    assert_eq!(game.seat(alice).unwrap().holder(), Some(ALICE));
    assert_eq!(game.seat(bob).unwrap().number, 0, "the swap put Bob first");
    assert_eq!(
        game.seat(SeatId(2)),
        None,
        "the start dropped the spent seat"
    );
}

#[tokio::test]
async fn an_administrators_abort_names_the_administrator_and_the_creators_does_not() {
    let state = create_test_state(&test_database_url()).await;
    let forced = waiting_game(&state).await;
    let aborted_by_creator = waiting_game(&state).await;

    submit(&state, &forced, system(SystemMessage::AdminAbort))
        .await
        .expect("a waiting game is aborted");
    submit(
        &state,
        &aborted_by_creator,
        from(ALICE, GameMessage::CallOff),
    )
    .await
    .expect("the creator calls it off");

    let forced = log(&state, &forced).await;
    assert_eq!(kinds(&forced), ["created", "aborted"]);
    assert_eq!(
        forced[1].actor_id.as_deref(),
        Some(game_service::ADMINISTRATOR),
        "the administrator is told apart from the creator (GAME-11)"
    );
    let by_creator = log(&state, &aborted_by_creator).await;
    assert_eq!(kinds(&by_creator), ["created", "aborted"]);
    assert_eq!(by_creator[1].actor_id.as_deref(), Some(ALICE));
}

#[tokio::test]
async fn an_abort_in_play_logs_aborted_for_the_administrator_and_a_server_message_has_no_actor() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;

    submit(&state, &id, system(SystemMessage::ReminderSent { seat: 0 }))
        .await
        .expect("a reminder is recorded");
    let accepted = submit(&state, &id, system(SystemMessage::AdminAbort))
        .await
        .expect("a game in play is aborted");
    assert_eq!(
        accepted.applied.finished, None,
        "an abort settles no ratings"
    );

    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        ["created", "started", "reminder_sent", "aborted"]
    );
    assert_eq!(rows[2].actor_id, None, "a reminder is the server's own");
    assert_eq!(
        rows[3].actor_id.as_deref(),
        Some(game_service::ADMINISTRATOR)
    );
}

#[tokio::test]
async fn a_hide_and_a_reminder_log_a_row_without_moving_the_version_or_publishing() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = subscribed(&state, &id).await;
    let version = version_of(&state, &id).await;

    submit(&state, &id, system(SystemMessage::ReminderSent { seat: 0 }))
        .await
        .expect("a reminder is recorded");
    submit(&state, &id, system(SystemMessage::AdminAbort))
        .await
        .expect("the game is aborted");
    let ended = version_of(&state, &id).await;
    published(&mut events).await;
    submit(&state, &id, from(ALICE, GameMessage::Hide { seat: None }))
        .await
        .expect("a creator with no seat hides a finished game");

    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        [
            "created",
            "started",
            "reminder_sent",
            "aborted",
            "seat_hidden"
        ]
    );
    // The reminder and the hide log the version as it stood, on a `seq` of
    // their own; the database's partial unique index allows exactly that.
    assert_eq!(rows[2].version, version);
    assert_eq!(rows[4].version, ended);
    assert_eq!(rows[4].seq, 5);
    assert_eq!(version_of(&state, &id).await, ended);
    assert!(
        published(&mut events).await.is_empty(),
        "no client is shown a hide"
    );
}

#[tokio::test]
async fn an_answer_that_changes_nothing_saves_logs_and_publishes_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = subscribed(&state, &id).await;
    let (rows, version) = (log(&state, &id).await.len(), version_of(&state, &id).await);

    // A second start, and a keep after the start: successes that apply nothing.
    for message in [GameMessage::Start, GameMessage::KeepRequested] {
        let accepted = submit(&state, &id, from(ALICE, message))
            .await
            .expect("it is a success");
        assert_eq!(accepted.applied.event, None);
        assert_eq!(
            accepted.applied.info,
            Some(api::game::InfoReason::GameAlreadyStarted)
        );
        assert_eq!(accepted.applied.version, version);
    }

    assert_eq!(log(&state, &id).await.len(), rows);
    assert_eq!(version_of(&state, &id).await, version);
    assert!(published(&mut events).await.is_empty());
}

#[tokio::test]
async fn a_refused_message_changes_nothing_and_leaves_no_row_and_no_flag() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = subscribed(&state, &id).await;
    let (rows, version) = (log(&state, &id).await.len(), version_of(&state, &id).await);

    // Bob's seat is not on turn.
    let error = submit(&state, &id, from(BOB, GameMessage::Pass { seat: 1 }))
        .await
        .err()
        .expect("it is refused");
    assert!(matches!(
        error,
        SubmitError::Refused(ApplyError::NotYourTurn { seat: 1 })
    ));

    assert_eq!(log(&state, &id).await.len(), rows);
    let game = state.read_game(&id).await.unwrap();
    assert_eq!(game.version(), version);
    assert!(!game.is_unsaved());
    drop(game);
    assert!(published(&mut events).await.is_empty());
}

#[tokio::test]
async fn a_change_is_published_once_it_is_saved_with_the_event_that_made_it() {
    let state = create_test_state(&test_database_url()).await;
    let id = waiting_game(&state).await;
    let mut events = subscribed(&state, &id).await;

    let mut told = Vec::new();
    submit(&state, &id, from(ALICE, GameMessage::Start))
        .await
        .unwrap();
    told.extend(published(&mut events).await);
    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .unwrap();
    told.extend(published(&mut events).await);
    submit(&state, &id, system(SystemMessage::AdminAbort))
        .await
        .unwrap();
    told.extend(published(&mut events).await);

    let states: Vec<_> = told
        .iter()
        .map(|update| match update {
            game_wire::GameUpdate::Game { view, because } => (view.version, view.status, because),
            other => panic!("only states are told of a change: {other:?}"),
        })
        .collect();
    assert_eq!(states.len(), 3, "{told:?}");
    assert!(matches!(
        states[0].2,
        Some(api::game::GameEventDto::Started)
    ));
    assert!(matches!(
        states[1].2,
        Some(api::game::GameEventDto::Passed { .. })
    ));
    assert!(matches!(
        states[2].2,
        Some(api::game::GameEventDto::Aborted)
    ));
    assert_eq!(states[2].1, game_wire::GameStatus::Aborted);
    let versions: Vec<i64> = states.iter().map(|state| state.0).collect();
    assert_eq!(versions, [2, 3, 4], "each carries the version it made");
}

// ---- a deleted game ---------------------------------------------------------

#[tokio::test]
async fn deleting_a_game_deletes_its_log_and_a_message_after_it_saves_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let other = started_game(&state).await;
    assert_eq!(log(&state, &id).await.len(), 2);
    // A task that found the game before it was deleted.
    let handle = state.game_handle(&id).await.unwrap();

    assert!(delete_game(&state, &id).await.unwrap());

    assert!(
        log(&state, &id).await.is_empty(),
        "the log goes with its game"
    );
    assert_eq!(
        log(&state, &other).await.len(),
        2,
        "another game's log stays"
    );
    // Answered as for a game that does not exist, by the map and by the handle.
    let error = submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .err()
        .expect("there is no such game");
    assert_eq!(
        ApiProblem::from(error).reason_for_test(),
        Reason::GameNotFound
    );
    let late = submit_if_handle(&state, handle, |_| {
        Ok(Some(from(ALICE, GameMessage::Pass { seat: 0 })))
    })
    .await
    .expect("a deleted game is not a failure");
    assert!(late.is_none());
    assert!(log(&state, &id).await.is_empty(), "nothing was saved");
    assert!(
        persistence::load_game(&state.db, &id)
            .await
            .unwrap()
            .is_none(),
        "and no game row came back"
    );
}

// ---- a failed save (D69) ------------------------------------------------------

#[tokio::test]
async fn a_save_that_fails_for_good_is_not_retried_and_answers_503_with_the_game_reloaded() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = subscribed(&state, &id).await;
    let (rows, version) = (log(&state, &id).await.len(), version_of(&state, &id).await);
    fail_next_saves(&state, [broken(), broken()]);

    let error = submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .err()
        .expect("the save fails");

    let SubmitError::Problem(problem) = error else {
        panic!("a failed save is not a refusal by the game");
    };
    assert_eq!(problem.status_for_test(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        error::within_request(async { problem.into_response() })
            .await
            .headers()
            .contains_key("retry-after"),
        "the player is told when to try again"
    );
    assert_eq!(
        state.save_failures.lock().unwrap().len(),
        1,
        "a failure that is not transient is tried once"
    );
    // The change did not happen: the game is as it was stored, flag clear.
    // Read as memory holds it: the reload after a failed save is the Game
    // service's, and a reader that reloads for itself would hide its absence.
    let game = in_memory(&state, &id).await;
    assert_eq!(game.version(), version);
    assert_eq!(game.current_seat, 0, "the pass was not applied");
    assert!(!game.is_unsaved());
    drop(game);
    assert_eq!(log(&state, &id).await.len(), rows);
    assert!(published(&mut events).await.is_empty());

    // And it can be sent again.
    state.save_failures.lock().unwrap().clear();
    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .expect("the same message is accepted once the database is back");
    assert_eq!(version_of(&state, &id).await, version + 1);
    let rows = log(&state, &id).await;
    assert_eq!(rows.last().unwrap().seq, rows.len() as i64, "no gap in seq");
    assert_eq!(published(&mut events).await.len(), 1);
}

#[tokio::test]
async fn a_transient_failure_is_retried_in_place_and_the_change_happens_once() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = subscribed(&state, &id).await;
    let version = version_of(&state, &id).await;
    fail_next_saves(&state, [busy(), busy()]);

    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .expect("the third try saves");

    assert!(state.save_failures.lock().unwrap().is_empty());
    assert_eq!(version_of(&state, &id).await, version + 1);
    let rows = log(&state, &id).await;
    assert_eq!(kinds(&rows), ["created", "started", "passed"]);
    assert_eq!(published(&mut events).await.len(), 1);
}

#[tokio::test]
async fn a_transient_failure_that_remains_gives_up_after_the_attempts_and_reloads() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = subscribed(&state, &id).await;
    let version = version_of(&state, &id).await;
    fail_next_saves(&state, (0..game_service::SAVE_ATTEMPTS + 1).map(|_| busy()));

    let error = submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .err()
        .expect("every try failed");

    assert_eq!(
        ApiProblem::from(error).status_for_test(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        state.save_failures.lock().unwrap().len(),
        1,
        "one more failure than the attempts is left over"
    );
    assert_eq!(version_of(&state, &id).await, version);
    assert_eq!(log(&state, &id).await.len(), 2);
    assert!(published(&mut events).await.is_empty());
}

#[tokio::test]
async fn a_game_that_cannot_be_reloaded_stays_unsaved_and_answers_503_until_a_reload_succeeds() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let version = version_of(&state, &id).await;
    let stored: String = sqlx::query_scalar("select snapshot_json from games where id = ?1")
        .bind(&id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    // The save fails, and the stored row cannot be read back either.
    fail_next_saves(&state, [broken()]);
    sqlx::query("update games set snapshot_json = 'not a game' where id = ?1")
        .bind(&id)
        .execute(&state.db)
        .await
        .unwrap();

    let first = submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .err()
        .expect("the save fails");
    assert_eq!(
        ApiProblem::from(first).status_for_test(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(
        in_memory(&state, &id).await.is_unsaved(),
        "memory is ahead of the database and says so"
    );

    // Every message is answered 503 while the reload fails, and none applies.
    let second = submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .err()
        .expect("the game is unavailable");
    assert_eq!(
        ApiProblem::from(second).status_for_test(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    // The row is readable again: the next message reloads first, then applies.
    sqlx::query("update games set snapshot_json = ?2 where id = ?1")
        .bind(&id)
        .bind(&stored)
        .execute(&state.db)
        .await
        .unwrap();
    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .expect("a reload succeeded, then the message applied");
    let game = state.read_game(&id).await.unwrap();
    assert!(!game.is_unsaved());
    assert_eq!(game.version(), version + 1);
}

// ---- one path ---------------------------------------------------------------

/// The source of a handler with its test code left out: a `#[cfg(test)] mod`
/// is cut whole (by its braces, not those inside a string or character
/// literal), an out-of-line `#[cfg(test)] mod x;` is its two lines, and any
/// other `#[cfg(test)]` item is read, so a file's code after its first test
/// item is still scanned. `//` comments and `/* */` block comments (nested, and
/// over several lines) are left out, and spaces. It does not read raw strings
/// (`r#"..."#`), and it counts braces line by line, so a brace or comment mark
/// inside a raw string, or a brace inside a string over several lines, would
/// mislead it.
fn code_without_test_modules(source: &str) -> String {
    let source = without_comments(source);
    let mut code = String::new();
    let mut depth = 0usize;
    let mut opened = false;
    let mut in_test_mod = false;
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if !in_test_mod
            && trimmed == "#[cfg(test)]"
            && lines.peek().is_some_and(|next| {
                let next = next.trim_start();
                next.starts_with("mod ") || next.starts_with("pub mod ")
            })
        {
            if lines
                .peek()
                .is_some_and(|next| next.trim_end().ends_with(';'))
            {
                lines.next();
            } else {
                in_test_mod = true;
                depth = 0;
                opened = false;
            }
            continue;
        }
        if in_test_mod {
            let (open, close) = braces_in_code(line);
            depth += open;
            opened |= open > 0;
            depth = depth.saturating_sub(close);
            if opened && depth == 0 {
                in_test_mod = false;
            }
            continue;
        }
        code.extend(line.chars().filter(|c| !c.is_whitespace()));
    }
    code
}

/// The source with its `//` and `/* */` comments removed (the newlines kept, so
/// lines stay lines), leaving string and character literals as they are.
fn without_comments(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let next = chars.get(i + 1).copied();
        match chars[i] {
            '/' if next == Some('/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '/' if next == Some('*') => {
                let mut depth = 0;
                while i < chars.len() {
                    if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                        depth += 1;
                        i += 2;
                    } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        if chars[i] == '\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                }
                continue;
            }
            '"' => {
                out.push('"');
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    let step = if chars[i] == '\\' { 2 } else { 1 };
                    out.extend(chars[i..(i + step).min(chars.len())].iter());
                    i += step;
                }
            }
            '\'' => {
                // A character literal is `'x'` or `'\..'`; anything else is a lifetime.
                let end = if next == Some('\\') {
                    chars[i + 2..]
                        .iter()
                        .position(|&c| c == '\'')
                        .map(|n| i + 2 + n)
                } else if chars.get(i + 2) == Some(&'\'') {
                    Some(i + 2)
                } else {
                    None
                };
                if let Some(end) = end {
                    out.extend(chars[i..end].iter());
                    i = end;
                }
            }
            _ => {}
        }
        if i < chars.len() {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

/// The braces of a line that are code: not inside a string or character
/// literal, nor after `//`.
fn braces_in_code(line: &str) -> (usize, usize) {
    let chars: Vec<char> = line.chars().collect();
    let (mut open, mut close) = (0, 0);
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '/' if chars.get(i + 1) == Some(&'/') => break,
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    i += if chars[i] == '\\' { 2 } else { 1 };
                }
            }
            '\'' => {
                // A character literal is `'x'` or `'\..'`; anything else is a lifetime.
                if chars.get(i + 1) == Some(&'\\') {
                    i += 2;
                    while i < chars.len() && chars[i] != '\'' {
                        i += 1;
                    }
                } else if chars.get(i + 2) == Some(&'\'') {
                    i += 2;
                }
            }
            '{' => open += 1,
            '}' => close += 1,
            _ => {}
        }
        i += 1;
    }
    (open, close)
}

#[test]
fn the_scan_cuts_a_test_module_and_reads_the_code_after_it() {
    let source = r#"
fn before() { keep_before(); }
#[cfg(test)]
mod tests;
#[cfg(test)]
fn test_only_item() { keep_item(); }
#[cfg(test)]
mod tests {
    // a comment with a { brace
    /* a block comment with a { brace
       over two lines */
    fn t() { let s = "{"; let c = '{'; let q = '\''; cut_me(); }
}
fn after() { /* a } brace */ keep_after(); /* cut_comment(); */ }
/* a /* nested */ cut_nested(); */ fn after_nested() { keep_nested(); }
// cut_line_comment();
"#;
    let code = code_without_test_modules(source);
    assert!(code.contains("keep_before()"));
    assert!(code.contains("keep_item()"), "a test-only item is read");
    assert!(
        code.contains("keep_after()"),
        "the code after the module is read"
    );
    assert!(!code.contains("cut_me"), "the test module is cut");
    assert!(
        !code.contains("cut_comment") && !code.contains("cut_line_comment"),
        "comments are left out"
    );
    assert!(
        !code.contains("cut_nested"),
        "a nested block comment is cut whole"
    );
    assert!(
        code.contains("keep_nested()"),
        "the code after a nested comment is read"
    );
    assert!(!code.contains("modtests"), "the out-of-line module is cut");
}

/// Every route, sweep and job that plays a game goes through the Game service,
/// so the log has every change and every change is published once. This reads
/// the handlers' source, which is unusual and deliberate: a second path would
/// work, and be missing from the log. The one writer of the game is
/// `apply_measured`, called from `game_service` alone; a save is
/// `save_game_logged`, called from there too; the one place a game is locked
/// for writing or read without the reload D69 owes is the service's. The
/// game's lock is out of reach by type (the service's `lock_handle`,
/// `read_handle` and `lock_to_delete` are private to it, `GameHandle` keeps
/// the lock itself, and `GameGuard` and `GameReadGuard` give only the game, not
/// the lock under them), so this test reads for the calls the type cannot
/// refuse. **The files are every one in `src/app`, listed when the test
/// runs**, so a new handler is scanned without being added here; the
/// service's own file and the old transport's, which is the one place the
/// broadcast is sent from, are the exceptions.
#[test]
fn no_handler_applies_saves_or_broadcasts_a_game_but_through_the_game_service() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app");
    let mut scanned = 0;
    for entry in std::fs::read_dir(&dir).expect("src/app is readable") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.extension().is_none_or(|ext| ext != "rs")
            || name.starts_with("tests")
            || name == "game_service.rs"
        {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("a source file is readable");
        // Code, with the test modules and the comments left out, and spaces
        // too, so a call split over lines is found.
        let code = code_without_test_modules(&source);
        for forbidden in [
            ".apply(",
            ".apply_measured(",
            ".apply_engine_outcome(",
            "save_game(",
            "save_game_logged(",
            ".events.send(",
        ] {
            // The old transport sends the broadcast the service tells it to.
            if forbidden == ".events.send(" && name == "events.rs" {
                continue;
            }
            assert!(
                !code.contains(forbidden),
                "{name} calls `{forbidden}`: a change to a game goes through `game_service::submit`, and a read through `read_saved_game`"
            );
        }
        scanned += 1;
    }
    assert!(scanned >= 15, "the handlers' files were found ({scanned})");
}

/// `POST /games` answers the saved game (docs/4.2.4's saved-read rule): the
/// version in the answer is the version in the database.
#[tokio::test]
async fn the_answer_to_creating_a_game_is_the_saved_game() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = register_player(app.clone(), "Alice").await;
    let created: api::game::GameStateDto = read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            "/games",
            Some(&alice.session_token),
            &api::CreateGameRequest {
                seats: vec![
                    api::CreateSeatRequest {
                        kind: api::SeatKind::Human,
                        display_name: "Alice".to_string(),
                        engine_id: None,
                        claim: Some(api::SeatClaim::Creator),
                    },
                    api::CreateSeatRequest {
                        kind: api::SeatKind::Human,
                        display_name: "Open seat".to_string(),
                        engine_id: None,
                        claim: Some(api::SeatClaim::Open),
                    },
                ],
                seed: Some(7),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
                start: false,
            },
        )
        .await,
    )
    .await;
    let stored = persistence::load_game(&state.db, &created.id)
        .await
        .expect("the game loads")
        .expect("the game is stored");
    assert_eq!(
        created.version,
        stored.version(),
        "the answer carries the stored version"
    );
}

/// Each message that changes a game, sent over HTTP, leaves its row in the log
/// with the account that made the change: the route really reaches the
/// service, which the source scan above only says it could. (The old routes'
/// adapters are pinned the same way in `tests_old_routes.rs`.)
#[tokio::test]
async fn every_message_that_changes_a_game_leaves_a_row_naming_who_made_the_change() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let waiting = create_two_human_game_waiting(app.clone()).await;
    let (alice, bob) = (&waiting.alice, &waiting.bob);
    let id = waiting.game.id.clone();
    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        ["created", "invitation_accepted"],
        "the create route, and the accept route"
    );
    assert_eq!(rows[0].actor_id.as_deref(), Some(alice.player_id.as_str()));
    assert_eq!(rows[1].actor_id.as_deref(), Some(bob.player_id.as_str()));

    let start = send_start(app.clone(), &alice.session_token, &id).await;
    assert_eq!(start.status(), StatusCode::OK);
    // A second start changes nothing and adds no row.
    let again = accepted(send_start(app.clone(), &alice.session_token, &id).await).await;
    assert_eq!(
        again.reason,
        Some(api::game::InfoReason::GameAlreadyStarted)
    );

    let pass = send_pass(app.clone(), &alice.session_token, &id, 0).await;
    assert_eq!(pass.status(), StatusCode::OK);
    let chat = send_chat(app.clone(), &bob.session_token, &id, "hi").await;
    assert_eq!(chat.status(), StatusCode::OK);

    let forced = send_admin(
        app.clone(),
        Method::POST,
        &format!("/admin/games/{id}/force-end"),
        loopback_peer(),
        None::<&()>,
    )
    .await;
    assert_eq!(forced.status(), StatusCode::OK);
    let hidden = send_hide(app.clone(), &alice.session_token, &id, Some(0)).await;
    assert_eq!(hidden.status(), StatusCode::OK);

    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        [
            "created",
            "invitation_accepted",
            "started",
            "passed",
            "chat_posted",
            "aborted",
            "seat_hidden"
        ]
    );
    let actors: Vec<Option<&str>> = rows.iter().map(|row| row.actor_id.as_deref()).collect();
    assert_eq!(
        actors,
        [
            Some(alice.player_id.as_str()),
            Some(bob.player_id.as_str()),
            Some(alice.player_id.as_str()),
            Some(alice.player_id.as_str()),
            Some(bob.player_id.as_str()),
            Some(game_service::ADMINISTRATOR),
            Some(alice.player_id.as_str()),
        ]
    );
    let seqs: Vec<i64> = rows.iter().map(|row| row.seq).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5, 6, 7]);

    // And the game, read back over the wire, is at the version of its last
    // change that moved one: the hide moved none.
    let game: api::game::GameStateDto = read_json(
        send_empty_auth(
            app,
            Method::GET,
            &format!("/games/{id}"),
            Some(&alice.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(game.version, rows[5].version);
    assert_eq!(rows[6].version, rows[5].version);
}

/// An engine's turn is a change like any other: logged, with no account to
/// name, and published.
#[tokio::test]
async fn an_engines_turns_are_logged_as_its_bots_account_and_published_one_at_a_time() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let created: api::game::GameStateDto = read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            "/games",
            Some(&alice.session_token),
            &CreateGameRequest {
                seats: vec![
                    api::CreateSeatRequest {
                        kind: api::SeatKind::Engine,
                        display_name: "One".to_string(),
                        engine_id: Some("greedy-v1".to_string()),
                        claim: None,
                    },
                    api::CreateSeatRequest {
                        kind: api::SeatKind::Engine,
                        display_name: "Two".to_string(),
                        engine_id: Some("greedy-v1".to_string()),
                        claim: None,
                    },
                ],
                seed: Some(77),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
                start: false,
            },
        )
        .await,
    )
    .await;
    let mut events = watch(&state, &created.id, &alice).await;

    let started = send_start(app, &alice.session_token, &created.id).await;
    assert_eq!(started.status(), StatusCode::OK);
    // The bots play the game out after the request has answered.
    super::tests::wait_for_game(&state, &created.id, "the engines have finished", |game| {
        game.status == api::GameStatus::Finished
    })
    .await;

    let rows = log(&state, &created.id).await;
    assert_eq!(rows[0].kind, "created");
    assert_eq!(rows[1].kind, "started");
    assert_eq!(rows[1].actor_id.as_deref(), Some(alice.player_id.as_str()));
    let turns = &rows[2..];
    assert!(turns.len() >= 2, "the engines played the game out");
    let bot = greedy_account(&state);
    assert!(
        turns
            .iter()
            .all(|row| row.actor_id.as_deref() == Some(bot.as_str()) && row.kind != "created"),
        "an engine seat's changes are its bot's account's: {turns:?}"
    );
    // One version for each row that moved it, in order.
    let versions: Vec<i64> = rows.iter().map(|row| row.version).collect();
    assert_eq!(versions, (1..=rows.len() as i64).collect::<Vec<_>>());
    // The last change is published once its lock is let go, a moment after it
    // is saved, so wait for it: the channel holds the newest state, which is
    // the one that finished the game.
    let last = rows.len() as i64;
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match events.next().await {
                Some(game_wire::GameUpdate::Game { view, .. }) if view.version == last => break,
                Some(_) => {}
                None => panic!("the stream ended"),
            }
        }
    })
    .await
    .expect("the last change is published");
}

/// What a route that reads the seat it added needs without a second read of the
/// game: a read that finds the game stuck would answer 503 for a change that
/// happened. The snapshot is the game as the change left it, saved.
#[tokio::test]
async fn a_submission_can_ask_for_the_game_as_the_change_left_it() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;

    let accepted = submit(
        &state,
        &game_id,
        from(ALICE, GameMessage::Pass { seat: 0 }).with_snapshot(),
    )
    .await
    .unwrap_or_else(|_| panic!("a pass is accepted"));

    let snapshot = accepted.snapshot.expect("the snapshot was asked for");
    assert_eq!(snapshot.version(), accepted.applied.version);
    assert_eq!(snapshot.moves.len(), 1, "it holds the change");

    // Not asked for, not made.
    let plain = submit(&state, &game_id, from(BOB, GameMessage::Pass { seat: 1 }))
        .await
        .unwrap_or_else(|_| panic!("a pass is accepted"));
    assert!(plain.snapshot.is_none());
}

// ---- a reader never sees a change that was not saved ---------------------------

/// A game of two people over HTTP, stuck: a save failed and the stored row
/// cannot be read back, so memory holds a change the database does not (D69).
/// Returns the app, the game and the row to put back.
async fn stuck_game(state: &AppState) -> (Router, super::tests::TwoHumanGame, String) {
    let app = build_router(state.clone());
    let game = super::tests::create_two_human_game(app.clone()).await;
    let id = game.game.id.clone();
    let stored: String = sqlx::query_scalar("select snapshot_json from games where id = ?1")
        .bind(&id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    fail_next_saves(state, [broken()]);
    sqlx::query("update games set snapshot_json = 'not a game' where id = ?1")
        .bind(&id)
        .execute(&state.db)
        .await
        .unwrap();
    let (on_turn, seat) = if game.game.current_seat == 0 {
        (&game.alice, 0)
    } else {
        (&game.bob, 1)
    };
    submit(
        state,
        &id,
        from(&on_turn.player_id, GameMessage::Pass { seat }),
    )
    .await
    .err()
    .expect("the save fails");
    assert!(in_memory(state, &id).await.is_unsaved());
    (app, game, stored)
}

#[tokio::test]
async fn every_reader_of_a_game_that_is_stuck_unsaved_gets_503_or_leaves_it_out_never_the_unsaved_game()
 {
    let state = create_test_state(&test_database_url()).await;
    let (app, game, stored) = stuck_game(&state).await;
    let (id, alice) = (game.game.id.clone(), &game.alice);
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;

    // A single game: 503, by every door.
    let one = send_empty_auth(
        app.clone(),
        Method::GET,
        &format!("/games/{id}"),
        Some(&alice.session_token),
    )
    .await;
    assert_eq!(one.status(), unavailable);
    assert_eq!(
        state
            .read_saved_game(&id)
            .await
            .err()
            .unwrap()
            .status_for_test(),
        unavailable
    );
    assert_eq!(
        updates_for(&state, &id, &PlayerId(alice.player_id.clone()))
            .await
            .err()
            .unwrap()
            .status_for_test(),
        unavailable
    );

    // Lists leave it out, for the player and for the administrator.
    let listed: Vec<api::game::GameSummaryDto> = read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            "/games",
            Some(&alice.session_token),
        )
        .await,
    )
    .await;
    assert!(listed.iter().all(|summary| summary.id != id));
    let admin_list = send_admin::<()>(
        app.clone(),
        Method::GET,
        "/admin/games",
        loopback_peer(),
        None,
    )
    .await;
    assert_eq!(admin_list.status(), StatusCode::OK);
    let admin_listed: Vec<api::AdminGameSummaryDto> = read_json(admin_list).await;
    assert!(admin_listed.iter().all(|summary| summary.id != id));

    // The account check does not skip it: the account may be in it.
    let deleted = send_admin::<()>(
        app.clone(),
        Method::DELETE,
        &format!("/admin/users/{}", alice.player_id),
        loopback_peer(),
        None,
    )
    .await;
    assert_eq!(deleted.status(), unavailable);

    // Once the row can be read, every reader is served the stored game, which
    // never had the failed change.
    sqlx::query("update games set snapshot_json = ?2 where id = ?1")
        .bind(&id)
        .bind(&stored)
        .execute(&state.db)
        .await
        .unwrap();
    let again: api::game::GameStateDto = read_json(
        send_empty_auth(
            app,
            Method::GET,
            &format!("/games/{id}"),
            Some(&alice.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(again.version, game.game.version);
    assert!(!in_memory(&state, &id).await.is_unsaved());
}

/// The reload after a failed save is the service's own: it is there before any
/// reader asks, so the next reader needs none. (Removing it leaves a game that
/// is `unsaved` for whoever reads next.)
#[tokio::test]
async fn the_service_reloads_the_game_itself_after_a_save_that_fails_for_good() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let version = version_of(&state, &id).await;
    fail_next_saves(&state, [broken()]);

    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .err()
        .expect("the save fails");

    let game = in_memory(&state, &id).await;
    assert!(!game.is_unsaved(), "the flag is cleared by the reload");
    assert_eq!(game.version(), version, "and the game is the stored one");
    assert_eq!(game.current_seat, 0, "without the failed pass");
}

/// A game a failed save left unsaved is reloaded before the administrator's
/// deletion reads its status, as every other path does: memory is ahead of the
/// database, and the stored game is in play.
#[tokio::test]
async fn deleting_reads_the_stored_status_of_a_game_left_unsaved() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    {
        let mut game = state.lock_game(&id).await.expect("the game is held");
        game.status = api::GameStatus::Finished;
        game.set_unsaved(true);
    }

    let deletion = delete_game_unless(&state, &id, true)
        .await
        .expect("the deletion is answered");

    assert_eq!(deletion, Deletion::InPlay);
    assert!(state.read_game(&id).await.is_some(), "the game is kept");
}

/// A held game left unsaved whose row is gone has no stored status to read: the
/// in-play check is skipped, and the deletion answers no such game rather than
/// refusing it as in play on the strength of memory.
#[tokio::test]
async fn deleting_a_game_left_unsaved_with_no_stored_row_answers_no_such_game() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    assert!(
        persistence::delete_game(&state.db, &id)
            .await
            .expect("the row is removed")
    );
    {
        let mut game = state.lock_game(&id).await.expect("the game is held");
        game.set_unsaved(true);
    }

    let deletion = delete_game_unless(&state, &id, true)
        .await
        .expect("the deletion is answered");

    assert_eq!(deletion, Deletion::NoSuchGame);
}
