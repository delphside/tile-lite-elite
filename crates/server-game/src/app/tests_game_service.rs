//! The Game service (71-03, *The one handler*; #268 *#71 WP A: Core Game Lifecycle*): every change to
//! a game goes through `submit`, which applies it, saves it with a row of the
//! game log, and publishes it, under the game's lock and in that order.
//!
//! Rules: 71-03's *One version, moved in one place* (a change that changes
//! nothing saves, logs and publishes nothing; version rises by one for each
//! change; a change has happened only once it is in the database, D69) and
//! 71-08's *Database* (`game_events`: one row for each applied change, with its
//! version, kind and actor; deleted with its game), with GAME-11 (an
//! administrator's force-end names the administrator).

use super::tests::{
    create_test_state, create_two_human_game_waiting, loopback_peer, read_json, send_admin,
    send_empty_auth, send_json_auth, test_database_url,
};
use super::*;
use crate::game_state::{Invitation, SeatState};
use crate::persistence::{LoggedEvent, list_game_events};
use axum::http::Method;
use axum::response::IntoResponse;
use rules_shared::VariantRules;

pub(super) const ALICE: &str = "alice";
pub(super) const BOB: &str = "bob";

pub(super) fn from(sender: &str, message: GameMessage) -> Submission {
    Submission::new(GameCommand::sent_by(
        Some(PlayerId(sender.to_string())),
        message,
    ))
}

pub(super) fn system(message: SystemMessage) -> Submission {
    Submission::new(GameCommand::System(message))
}

/// A game of Alice (its creator) and Bob, created through the Game service,
/// waiting to start, and in the map.
pub(super) async fn waiting_game(state: &AppState) -> String {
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
    game_service::create(state, &game, ALICE)
        .await
        .expect("a new game is saved");
    let id = game.id.clone();
    state.insert_game(game).await;
    id
}

pub(super) async fn started_game(state: &AppState) -> String {
    let id = waiting_game(state).await;
    submit(state, &id, from(ALICE, GameMessage::Start))
        .await
        .expect("a waiting game starts");
    id
}

async fn log(state: &AppState, game_id: &str) -> Vec<LoggedEvent> {
    list_game_events(&state.db, game_id)
        .await
        .expect("the log is read")
}

fn kinds(log: &[LoggedEvent]) -> Vec<&str> {
    log.iter().map(|row| row.kind.as_str()).collect()
}

/// The game exactly as memory holds it, which `read_game` does not give: it
/// reloads a game that is unsaved. For a test that asks whether memory is
/// ahead of the database.
pub(super) async fn in_memory(state: &AppState, game_id: &str) -> GameReadGuard {
    read_handle(state.game_handle(game_id).await.expect("the game exists"))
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

fn published(events: &mut broadcast::Receiver<GameEventDto>) -> Vec<GameEventDto> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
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

#[tokio::test]
async fn an_administrators_force_end_before_the_start_aborts_and_names_the_administrator() {
    let state = create_test_state(&test_database_url()).await;
    let forced = waiting_game(&state).await;
    let aborted_by_creator = waiting_game(&state).await;

    submit(&state, &forced, system(SystemMessage::AdminForceEnd))
        .await
        .expect("a waiting game is force-ended");
    submit(&state, &aborted_by_creator, from(ALICE, GameMessage::Abort))
        .await
        .expect("the creator aborts");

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
async fn a_force_end_after_the_start_logs_finished_for_the_administrator_and_a_server_message_has_no_actor()
 {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;

    submit(&state, &id, system(SystemMessage::ReminderSent { seat: 0 }))
        .await
        .expect("a reminder is recorded");
    let accepted = submit(&state, &id, system(SystemMessage::AdminForceEnd))
        .await
        .expect("a game in play is force-ended");
    assert_eq!(
        accepted.applied.finished,
        Some(crate::game_state::Finish::ForceEnded)
    );

    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        ["created", "started", "reminder_sent", "finished"]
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
    let mut events = state.events.subscribe();
    let version = version_of(&state, &id).await;

    submit(&state, &id, system(SystemMessage::ReminderSent { seat: 0 }))
        .await
        .expect("a reminder is recorded");
    submit(&state, &id, system(SystemMessage::AdminForceEnd))
        .await
        .expect("the game ends");
    let ended = version_of(&state, &id).await;
    published(&mut events);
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
            "finished",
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
        published(&mut events).is_empty(),
        "no client is shown a hide"
    );
}

#[tokio::test]
async fn an_answer_that_changes_nothing_saves_logs_and_publishes_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = state.events.subscribe();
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
    assert!(published(&mut events).is_empty());
}

#[tokio::test]
async fn a_refused_message_changes_nothing_and_leaves_no_row_and_no_flag() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = state.events.subscribe();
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
    assert!(published(&mut events).is_empty());
}

#[tokio::test]
async fn a_change_is_published_once_it_is_saved_as_the_event_the_old_broadcasts_were() {
    let state = create_test_state(&test_database_url()).await;
    let id = waiting_game(&state).await;
    let mut events = state.events.subscribe();

    submit(&state, &id, from(ALICE, GameMessage::Start))
        .await
        .unwrap();
    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .unwrap();
    submit(&state, &id, system(SystemMessage::AdminForceEnd))
        .await
        .unwrap();

    let sent = published(&mut events);
    assert!(
        matches!(sent[0], GameEventDto::GameStarted { .. }),
        "{sent:?}"
    );
    assert!(
        matches!(sent[1], GameEventDto::StateUpdated { .. }),
        "{sent:?}"
    );
    assert!(
        matches!(sent[2], GameEventDto::GameFinished { .. }),
        "{sent:?}"
    );
    assert_eq!(sent.len(), 3);
    let versions: Vec<i64> = sent
        .iter()
        .map(|event| match event {
            GameEventDto::GameStarted { game }
            | GameEventDto::StateUpdated { game }
            | GameEventDto::GameFinished { game } => game.version,
        })
        .collect();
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
    let mut events = state.events.subscribe();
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
    assert!(published(&mut events).is_empty());

    // And it can be sent again.
    state.save_failures.lock().unwrap().clear();
    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .expect("the same message is accepted once the database is back");
    assert_eq!(version_of(&state, &id).await, version + 1);
    let rows = log(&state, &id).await;
    assert_eq!(rows.last().unwrap().seq, rows.len() as i64, "no gap in seq");
    assert_eq!(published(&mut events).len(), 1);
}

#[tokio::test]
async fn a_transient_failure_is_retried_in_place_and_the_change_happens_once() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = state.events.subscribe();
    let version = version_of(&state, &id).await;
    fail_next_saves(&state, [busy(), busy()]);

    submit(&state, &id, from(ALICE, GameMessage::Pass { seat: 0 }))
        .await
        .expect("the third try saves");

    assert!(state.save_failures.lock().unwrap().is_empty());
    assert_eq!(version_of(&state, &id).await, version + 1);
    let rows = log(&state, &id).await;
    assert_eq!(kinds(&rows), ["created", "started", "passed"]);
    assert_eq!(published(&mut events).len(), 1);
}

#[tokio::test]
async fn a_transient_failure_that_remains_gives_up_after_the_attempts_and_reloads() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut events = state.events.subscribe();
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
    assert!(published(&mut events).is_empty());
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

/// Every route, sweep and job that plays a game goes through the Game service,
/// so the log has every change and every change is published once. This reads
/// the handlers' source, which is unusual and deliberate: a second path would
/// work, and be missing from the log. The one writer of the game is
/// `apply_measured`, called from `game_service` alone; a save is
/// `save_game_logged`, called from there too; the one place a game is locked
/// for writing or read without the reload D69 owes is the service's
/// (`lock_handle`, `read_handle`). **The files are every one in `src/app`,
/// listed when the test runs**, so a new handler is scanned without being added
/// here; the service's own file and the old transport's, which is the one place
/// the broadcast is sent from, are the exceptions.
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
        // Code, with the tests of the file and its comments left out, and
        // spaces too, so a call split over lines is found.
        let code: String = source
            .split("#[cfg(test)]")
            .next()
            .unwrap()
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.chars().filter(|c| !c.is_whitespace()))
            .collect();
        for forbidden in [
            ".apply(",
            ".apply_measured(",
            ".apply_engine_outcome(",
            "save_game(",
            "save_game_logged(",
            "lock_handle(",
            "read_handle(",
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

/// Each route that changes a game, driven over HTTP, leaves its row in the log
/// with the account that made the change: the adapters really reach the
/// service, which the source scan above only says they could.
#[tokio::test]
async fn every_route_that_changes_a_game_leaves_a_row_naming_who_made_the_change() {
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

    let start = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/start"),
        Some(&alice.session_token),
        &StartGameRequest::default(),
    )
    .await;
    assert_eq!(start.status(), StatusCode::OK);
    // A second start changes nothing and adds no row.
    let again = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/start"),
        Some(&alice.session_token),
        &StartGameRequest::default(),
    )
    .await;
    assert_eq!(again.status(), StatusCode::OK);

    let pass = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/actions"),
        Some(&alice.session_token),
        &GameActionRequest {
            seat_number: 0,
            action: PlayerActionDto::Pass,
        },
    )
    .await;
    assert_eq!(pass.status(), StatusCode::OK);
    let chat = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/chat"),
        Some(&bob.session_token),
        &PostChatMessageRequest {
            body: "hi".to_string(),
        },
    )
    .await;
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
    let hidden = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/remove"),
        Some(&alice.session_token),
    )
    .await;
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
            "finished",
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
    let game: api::GameStateDto = read_json(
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
async fn an_engines_turns_are_logged_with_no_actor_and_published_one_at_a_time() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let created: api::GameStateDto = read_json(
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
            },
        )
        .await,
    )
    .await;
    let mut events = state.events.subscribe();

    let started = send_json_auth(
        app,
        Method::POST,
        &format!("/games/{}/start", created.id),
        Some(&alice.session_token),
        &StartGameRequest::default(),
    )
    .await;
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
    assert!(
        turns
            .iter()
            .all(|row| row.actor_id.is_none() && row.kind != "created"),
        "an engine seat has no account: {turns:?}"
    );
    // One version for each row that moved it, in order, and one broadcast
    // for each of them.
    let versions: Vec<i64> = rows.iter().map(|row| row.version).collect();
    assert_eq!(versions, (1..=rows.len() as i64).collect::<Vec<_>>());
    // The last change is published once its lock is let go, a moment after it
    // is saved, so wait for it.
    let mut broadcasts = 0;
    tokio::time::timeout(Duration::from_secs(60), async {
        while broadcasts < rows.len() - 1 {
            broadcasts += published(&mut events).len();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("every change is broadcast");
    assert_eq!(broadcasts, rows.len() - 1);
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

// ---- a legacy seat nothing was sent for -------------------------------------

/// A waiting game as an old database holds one: Alice's seat, and a second the
/// creator staged and never sent, so it has no row in `game_invitations` and
/// carries the ID derived for such a seat.
async fn staged_game(state: &AppState, alice: &str, invitation: Invitation) -> String {
    let mut game = GameSession::new(
        Uuid::new_v4().to_string(),
        vec![
            Seat::claimed(
                Some(PlayerId(alice.to_string())),
                "Alice".to_string(),
                api::SeatKind::Human,
                None,
            ),
            Seat::invited(invitation, "Staged".to_string()),
        ],
        Some(alice.to_string()),
        7,
        VariantRules::official(),
        3600,
    );
    let derived = crate::game_state::unsent_invitation_id(&game.id, game.seats()[1].id);
    if let SeatState::Invited { id, .. } = &mut game.seats_mut()[1].state {
        *id = derived;
    }
    game_service::create(state, &game, alice).await.unwrap();
    let id = game.id.clone();
    state.insert_game(game).await;
    id
}

async fn invite(
    app: &Router,
    token: &str,
    game_id: &str,
    name: Option<&str>,
) -> axum::http::Response<axum::body::Body> {
    send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{game_id}/invite"),
        Some(token),
        &InvitePlayerRequest {
            invited_display_name: name.map(str::to_string),
            invited_email: None,
            seat_number: 1,
        },
    )
    .await
}

async fn accept(
    app: &Router,
    token: &str,
    invitation_id: &str,
) -> axum::http::Response<axum::body::Body> {
    send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/invitations/{invitation_id}/accept"),
        Some(token),
    )
    .await
}

async fn status_of_seat_one(app: &Router, token: &str, game_id: &str) -> api::GameStateDto {
    read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            &format!("/games/{game_id}"),
            Some(token),
        )
        .await,
    )
    .await
}

#[tokio::test]
async fn a_staged_seat_shows_not_sent_and_inviting_sends_an_invitation_the_seat_owns() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let dave = super::tests::register_player(app.clone(), "Dave").await;
    let id = staged_game(&state, &alice.player_id, Invitation::Open).await;
    let shown = status_of_seat_one(&app, &alice.session_token, &id).await;
    assert_eq!(
        shown.participants[1].invitation_status,
        Some(api::SeatInvitationStatus::NotSent),
        "nothing was sent, and the client can offer to"
    );

    let sent = invite(&app, &alice.session_token, &id, None).await;
    assert_eq!(sent.status(), StatusCode::OK);
    let sent: api::GameInvitationDto = read_json(sent).await;

    assert!(
        !sent.id.contains("-seat-"),
        "a link's ID is random, never derived: {}",
        sent.id
    );
    let shown = status_of_seat_one(&app, &alice.session_token, &id).await;
    assert_eq!(
        shown.participants[1].invitation_status,
        Some(api::SeatInvitationStatus::Pending)
    );
    let rows = persistence::get_invitations_for_game(&state.db, &id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, sent.id);
    {
        let game = state.read_game(&id).await.unwrap();
        assert_eq!(
            game.seats()[1].pending_invitation().map(|i| i.0.as_str()),
            Some(sent.id.as_str()),
            "the seat's invitation is the one sent"
        );
    }
    // Sent twice is refused, and the seat is taken through the one sent.
    assert_eq!(
        invite(&app, &alice.session_token, &id, None).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        accept(&app, &dave.session_token, &sent.id).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        log(&state, &id).await.last().unwrap().kind,
        "invitation_accepted"
    );
    assert!(
        log(&state, &id)
            .await
            .iter()
            .any(|row| row.kind == "invitation_sent")
    );
}

#[tokio::test]
async fn inviting_somebody_the_seat_is_not_for_is_refused_and_writes_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let bob = super::tests::register_player(app.clone(), "Bob").await;
    super::tests::register_player(app.clone(), "Carol").await;
    let open = staged_game(&state, &alice.player_id, Invitation::Open).await;
    let for_bob = staged_game(
        &state,
        &alice.player_id,
        Invitation::ByName {
            player: PlayerId(bob.player_id.clone()),
        },
    )
    .await;

    // An open seat is not Carol's, and Bob's is not Carol's.
    for id in [&open, &for_bob] {
        let refused = invite(&app, &alice.session_token, id, Some("Carol")).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert!(
            persistence::get_invitations_for_game(&state.db, id)
                .await
                .unwrap()
                .is_empty(),
            "no row was written"
        );
        let shown = status_of_seat_one(&app, &alice.session_token, id).await;
        assert_eq!(
            shown.participants[1].invitation_status,
            Some(api::SeatInvitationStatus::NotSent)
        );
    }
}

#[tokio::test]
async fn an_account_the_invitation_was_not_sent_to_cannot_accept_it() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let bob = super::tests::register_player(app.clone(), "Bob").await;
    let carol = super::tests::register_player(app.clone(), "Carol").await;
    let id = staged_game(
        &state,
        &alice.player_id,
        Invitation::ByName {
            player: PlayerId(bob.player_id.clone()),
        },
    )
    .await;
    let sent: api::GameInvitationDto =
        read_json(invite(&app, &alice.session_token, &id, Some("Bob")).await).await;

    assert!(
        accept(&app, &carol.session_token, &sent.id)
            .await
            .status()
            .is_client_error()
    );
    {
        let game = state.read_game(&id).await.unwrap();
        assert!(
            game.seats()[1].pending_invitation().is_some(),
            "still waiting"
        );
        assert_eq!(game.seats()[1].holder(), None);
    }
    assert_eq!(
        accept(&app, &bob.session_token, &sent.id).await.status(),
        StatusCode::OK
    );
}

/// A row of `game_invitations` records an invitation; the seat is what decides
/// whose it is. A row the seat is not waiting on takes nothing, whatever its
/// status and whichever seat it names.
#[tokio::test]
async fn a_row_the_seat_is_not_waiting_on_takes_no_seat() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let dave = super::tests::register_player(app.clone(), "Dave").await;
    let id = staged_game(&state, &alice.player_id, Invitation::Open).await;
    let seat = SeatId(game_seat_one(&state, &id).await);

    for (row, status) in [
        ("stale-cancelled", "cancelled"),
        ("stale-rejected", "rejected"),
        ("stale-accepted", "accepted"),
        // Pending, but not the invitation the seat is waiting on.
        ("stale-pending", "pending"),
    ] {
        persistence::create_invitation(&state.db, row, &id, None, &alice.player_id, seat, None)
            .await
            .unwrap();
        if status != "pending" {
            persistence::update_invitation_status(&state.db, row, status)
                .await
                .unwrap();
        }
        assert!(
            accept(&app, &dave.session_token, row)
                .await
                .status()
                .is_client_error(),
            "{row} takes no seat"
        );
    }
    let game = state.read_game(&id).await.unwrap();
    assert_eq!(game.seats()[1].holder(), None);
    assert!(game.seats()[1].pending_invitation().is_some());
}

async fn game_seat_one(state: &AppState, id: &str) -> u32 {
    state.read_game(id).await.unwrap().seats()[1].id.0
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
    let listed: Vec<api::GameSummaryDto> = read_json(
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
    let again: api::GameStateDto = read_json(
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
