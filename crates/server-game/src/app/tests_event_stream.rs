//! The Event stream (71-06, *How the Event stream uses watch*; #268 *#71 WP A: Core Game Lifecycle*):
//! what `view_for` shows each kind of viewer, and what `updates_for` tells an
//! account of one game: the game as it is, each state after it in version
//! order, the latest state for one that fell behind, and `GameRemoved` at the
//! end. The old broadcast the served ui reads is pinned here too, as it is
//! unchanged until the ui moves onto the new shape.
//!
//! Rules: 71-05's *The interface layer* (a viewer's rack is its own, the chat
//! is a seat holder's, an invitation shows what 71-04's *Who may accept* and
//! INV-6 allow), 71-06's *Watch channels* (a skipped state loses its
//! `because`; a deleted game's channel ends with `GameRemoved`) and 71-03's
//! *One version, moved in one place* (an answer that changes nothing
//! publishes nothing; a change not yet saved is never shown, D69).

use std::time::Duration;

use super::tests::{create_test_state, test_database_url};
use super::tests_game_service::{
    ALICE, BOB, broken, fail_next_saves, from, in_memory, started_game, system, version_of,
    waiting_game,
};
use super::*;
use crate::game_state::{Applied, Invitation, PlayerLookup, SeatState};
use game_wire::{GameUpdate, GameView, SeatRack, SeatState as Shown};
use rules_shared::VariantRules;

const CAROL: &str = "carol";
const DAVE: &str = "dave";
const ERIN: &str = "erin";

fn id(name: &str) -> PlayerId {
    PlayerId(name.to_string())
}

fn seat_of(name: &str) -> Seat {
    Seat::claimed(Some(id(name)), name.to_string(), api::SeatKind::Human, None)
}

fn lookup() -> PlayerLookup {
    let mut lookup = PlayerLookup::default();
    for name in [ALICE, BOB, CAROL, DAVE, ERIN] {
        lookup.insert(game_wire::PlayerRef {
            id: id(name),
            display_name: name.to_string(),
            current_rating: Some(1500.0),
        });
    }
    lookup
}

fn session(seats: Vec<Seat>, creator: &str) -> GameSession {
    GameSession::new(
        "g1".to_string(),
        seats,
        Some(creator.to_string()),
        7,
        VariantRules::official(),
        3600,
    )
}

/// A started game of the given seats, with one chat message from the first
/// seat's holder.
fn started(seats: Vec<Seat>, creator: &str) -> GameSession {
    let mut game = session(seats, creator);
    let first = game.seats()[0].player.clone();
    game.apply(
        GameCommand::sent_by(first.clone(), GameMessage::Start),
        1000,
    )
    .expect("the game starts");
    game.apply(
        GameCommand::sent_by(
            first,
            GameMessage::ChatPosted {
                body: "good luck".to_string(),
            },
        ),
        1001,
    )
    .expect("a seat holder chats");
    game
}

fn racks(view: &GameView) -> Vec<&SeatRack> {
    view.seats
        .iter()
        .map(|seat| match &seat.state {
            Shown::Playing { rack, .. } => rack,
            other => panic!("a seat in play, not {other:?}"),
        })
        .collect()
}

fn visible(rack: &SeatRack) -> bool {
    matches!(rack, SeatRack::Visible(_))
}

// ---- view_for: who sees what --------------------------------------------------

#[test]
fn a_seat_holder_sees_their_own_rack_and_only_how_many_tiles_the_others_hold() {
    let game = started(vec![seat_of(ALICE), seat_of(BOB)], ALICE);

    let alice = game.view_for(Some(&id(ALICE)), &lookup()).unwrap();
    assert_eq!(
        racks(&alice).iter().map(|r| visible(r)).collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(racks(&alice)[1], &SeatRack::Hidden(7), "how many is public");

    let bob = game.view_for(Some(&id(BOB)), &lookup()).unwrap();
    assert_eq!(
        racks(&bob).iter().map(|r| visible(r)).collect::<Vec<_>>(),
        [false, true]
    );
    // The tiles shown are the seat's own.
    assert_eq!(racks(&alice)[0], &SeatRack::Visible(game.seats()[0].rack()));
}

#[test]
fn a_player_who_holds_two_seats_sees_both_racks_and_nobody_else_does() {
    let game = started(vec![seat_of(ALICE), seat_of(BOB), seat_of(ALICE)], ALICE);

    let alice = game.view_for(Some(&id(ALICE)), &lookup()).unwrap();
    assert_eq!(
        racks(&alice).iter().map(|r| visible(r)).collect::<Vec<_>>(),
        [true, false, true]
    );
    let bob = game.view_for(Some(&id(BOB)), &lookup()).unwrap();
    assert_eq!(
        racks(&bob).iter().map(|r| visible(r)).collect::<Vec<_>>(),
        [false, true, false]
    );
}

#[test]
fn the_creator_without_a_seat_and_an_outsider_see_no_rack_and_no_chat() {
    let game = started(vec![seat_of(ALICE), seat_of(BOB)], CAROL);

    for viewer in [Some(id(CAROL)), Some(id(ERIN)), None] {
        let view = game.view_for(viewer.as_ref(), &lookup()).unwrap();
        assert!(
            racks(&view).iter().all(|rack| !visible(rack)),
            "no rack for {viewer:?}"
        );
        assert!(view.messages.is_empty(), "no chat for {viewer:?}");
        // The board, the moves and the seats are shown.
        assert_eq!(view.seats.len(), 2);
        assert_eq!(view.game_id.0, "g1");
    }
    // A seat holder reads the chat.
    let alice = game.view_for(Some(&id(ALICE)), &lookup()).unwrap();
    assert_eq!(alice.messages.len(), 1);
    assert_eq!(alice.messages[0].body, "good luck");
    assert_eq!(alice.creator, id(CAROL));
}

#[test]
fn a_view_has_no_bag_only_its_count_and_follows_the_game() {
    let game = started(vec![seat_of(ALICE), seat_of(BOB)], ALICE);
    let view = game.view_for(Some(&id(ALICE)), &lookup()).unwrap();
    assert_eq!(view.bag_count as usize, game.bag().len());
    assert_eq!(view.version, game.version());
    assert_eq!(view.turn, game.turn());
    assert_eq!(view.status, game_wire::GameStatus::Active);
}

fn waiting_with_invitations() -> GameSession {
    let mut game = session(
        vec![
            seat_of(ALICE),
            Seat::invited(Invitation::ByName { player: id(CAROL) }, CAROL.to_string()),
            Seat::invited(
                Invitation::ByEmail {
                    email: "dave@example.com".to_string(),
                },
                "Dave".to_string(),
            ),
            Seat::invited(Invitation::Open, "Anybody".to_string()),
        ],
        ALICE,
    );
    // Dave followed the link, or verified the address: the seat names him.
    match &mut game.seats_mut()[2].state {
        SeatState::Invited { addressee, .. } => *addressee = Some(id(DAVE)),
        other => panic!("an invited seat, not {other:?}"),
    }
    game
}

fn invitation(view: &GameView, index: usize) -> &game_wire::Invitation {
    match &view.seats[index].state {
        Shown::Invited(invitation) => invitation,
        other => panic!("an invited seat, not {other:?}"),
    }
}

#[test]
fn an_invitation_shows_each_viewer_only_what_the_rules_allow() {
    let game = waiting_with_invitations();
    let by_name = game_wire::Invitation::ByName {
        addressee: id(CAROL),
    };

    // The creator reads the address they typed, and not who it resolved to.
    let creator = game.view_for(Some(&id(ALICE)), &lookup()).unwrap();
    assert_eq!(invitation(&creator, 1), &by_name);
    assert_eq!(
        invitation(&creator, 2),
        &game_wire::Invitation::Email {
            addressee: None,
            address: Some("dave@example.com".to_string()),
        }
    );
    assert_eq!(invitation(&creator, 3), &game_wire::Invitation::Open);

    // The addressee reads who the seat is for, and not the address.
    let dave = game.view_for(Some(&id(DAVE)), &lookup()).unwrap();
    assert_eq!(
        invitation(&dave, 2),
        &game_wire::Invitation::Email {
            addressee: Some(id(DAVE)),
            address: None,
        }
    );

    // Anybody else reads neither, and a seat by name is for everybody to see.
    for viewer in [Some(id(CAROL)), Some(id(ERIN)), None] {
        let other = game.view_for(viewer.as_ref(), &lookup()).unwrap();
        assert_eq!(invitation(&other, 1), &by_name);
        assert_eq!(
            invitation(&other, 2),
            &game_wire::Invitation::Email {
                addressee: None,
                address: None,
            },
            "nothing of the email seat for {viewer:?}"
        );
    }
}

/// INV-6: until accepted, the creator sees the address and never the account
/// behind it, and a decline or a withdrawal does not change that: the seat keeps
/// the addressee for the game's own sake and shows it to that account alone.
#[test]
fn a_spent_email_seat_shows_its_addressee_to_that_account_alone() {
    let by = |game: &mut GameSession, sender: &str, message: GameMessage| {
        game.apply(GameCommand::sent_by(Some(id(sender)), message), 1000)
            .expect("the change is accepted");
    };
    let named_in = |view: &GameView| view.players.iter().any(|player| player.id == id(DAVE));
    for how in ["declined", "withdrawn"] {
        let mut game = waiting_with_invitations();
        let seat = game.seats()[2].id;
        if how == "declined" {
            by(&mut game, DAVE, GameMessage::InvitationDeclined { seat });
        } else {
            by(&mut game, ALICE, GameMessage::SeatWithdrawn { seat });
        }
        for viewer in [Some(ALICE), Some(CAROL), Some(ERIN), None] {
            let view = game
                .view_for(viewer.map(id).as_ref(), &lookup())
                .expect("a known variant");
            assert_eq!(
                view.seats[2].player, None,
                "{how}: no account on the seat for {viewer:?}"
            );
            assert!(
                !named_in(&view),
                "{how}: the view names no addressee for {viewer:?}"
            );
        }
        // A seat by name is for everybody to see, whatever became of it.
        let view = game.view_for(Some(&id(ALICE)), &lookup()).unwrap();
        assert_eq!(view.seats[1].player, Some(id(CAROL)));
    }
    // The addressee sees their own account on the seat they declined.
    let mut game = waiting_with_invitations();
    let seat = game.seats()[2].id;
    by(&mut game, DAVE, GameMessage::InvitationDeclined { seat });
    let dave = game.view_for(Some(&id(DAVE)), &lookup()).unwrap();
    assert_eq!(dave.seats[2].player, Some(id(DAVE)));
}

#[test]
fn a_view_names_only_the_accounts_it_shows_and_never_an_invitations_id() {
    let game = waiting_with_invitations();
    let invitation_ids: Vec<String> = game
        .seats()
        .iter()
        .filter_map(|seat| seat.pending_invitation().map(|id| id.0.clone()))
        .collect();
    assert_eq!(invitation_ids.len(), 3);

    let names = |viewer: &str| -> Vec<String> {
        let view = game.view_for(Some(&id(viewer)), &lookup()).unwrap();
        let mut names: Vec<String> = view.players.iter().map(|p| p.id.0.clone()).collect();
        names.sort();
        names
    };
    // Dave is named to Dave and to nobody else: he is only an addressee.
    assert_eq!(names(ALICE), [ALICE, CAROL]);
    assert_eq!(names(ERIN), [ALICE, CAROL]);
    assert_eq!(names(DAVE), [ALICE, CAROL, DAVE]);

    // On the wire too: no viewer's frame holds an invitation's ID, or the
    // address to anybody but the creator.
    for viewer in [ALICE, CAROL, DAVE, ERIN] {
        let view = game.view_for(Some(&id(viewer)), &lookup()).unwrap();
        let json = serde_json::to_string(&game_wire::game_to_dto(&view)).unwrap();
        for invitation_id in &invitation_ids {
            assert!(!json.contains(invitation_id), "{viewer} was shown an ID");
        }
        assert_eq!(
            json.contains("dave@example.com"),
            viewer == ALICE,
            "the address is the creator's alone ({viewer})"
        );
    }
}

#[test]
fn a_view_that_round_trips_the_wire_is_the_same_view() {
    let game = started(vec![seat_of(ALICE), seat_of(BOB)], ALICE);
    let view = game.view_for(Some(&id(BOB)), &lookup()).unwrap();
    let back = game_wire::game_from_dto(&game_wire::game_to_dto(&view)).unwrap();
    assert_eq!(back, view);
}

// ---- updates_for: the stream --------------------------------------------------

/// The next update, which must already be waiting.
async fn next(updates: &mut GameUpdates) -> GameUpdate {
    tokio::time::timeout(Duration::from_secs(5), updates.next())
        .await
        .expect("an update arrives")
        .expect("the stream is open")
}

/// Whether nothing more is waiting.
async fn quiet(updates: &mut GameUpdates) -> bool {
    tokio::time::timeout(Duration::from_millis(50), updates.next())
        .await
        .is_err()
}

fn game_of(update: GameUpdate) -> (GameView, Option<api::game::GameEventDto>) {
    match update {
        GameUpdate::Game { view, because } => (view, because),
        other => panic!("a game's state, not {other:?}"),
    }
}

async fn watching(state: &AppState, game_id: &str, who: &str) -> GameUpdates {
    updates_for(state, game_id, &id(who))
        .await
        .expect("the account may watch")
}

#[tokio::test]
async fn a_subscription_starts_with_the_current_view_which_has_no_because() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let version = version_of(&state, &game_id).await;

    let mut updates = watching(&state, &game_id, ALICE).await;
    let (view, because) = game_of(next(&mut updates).await);

    assert_eq!((view.version, because), (version, None));
    // The view is the viewer's: their rack, and their name from the lookup.
    assert!(visible(racks(&view)[0]) && !visible(racks(&view)[1]));
    assert_eq!(view.player(&id(ALICE)).unwrap().display_name, ALICE);
    assert!(quiet(&mut updates).await);
}

#[tokio::test]
async fn each_change_is_told_in_version_order_with_the_event_that_made_it() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let mut updates = watching(&state, &game_id, BOB).await;
    let (first, _) = game_of(next(&mut updates).await);

    submit_pass(&state, &game_id).await;
    let (second, because) = game_of(next(&mut updates).await);
    assert_eq!(second.version, first.version + 1);
    assert!(matches!(
        because,
        Some(api::game::GameEventDto::Passed { seat: 0, .. })
    ));
    submit_pass(&state, &game_id).await;
    let (third, because) = game_of(next(&mut updates).await);
    assert_eq!(third.version, second.version + 1);
    assert!(matches!(
        because,
        Some(api::game::GameEventDto::Passed { seat: 1, .. })
    ));
    assert!(quiet(&mut updates).await);
}

/// Whoever is on turn passes, so a test can make any number of changes.
async fn submit_pass(state: &AppState, game_id: &str) {
    let seat = state.read_game(game_id).await.unwrap().current_seat;
    let who = if seat == 0 { ALICE } else { BOB };
    submit(state, game_id, from(who, GameMessage::Pass { seat }))
        .await
        .expect("a pass is accepted");
}

#[tokio::test]
async fn a_subscriber_that_fell_behind_is_told_the_latest_state_and_not_each_one_it_missed() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let mut updates = watching(&state, &game_id, ALICE).await;
    let (first, _) = game_of(next(&mut updates).await);

    // Three changes, none read.
    for _ in 0..3 {
        submit_pass(&state, &game_id).await;
    }
    let latest = version_of(&state, &game_id).await;
    assert_eq!(latest, first.version + 3);

    let (view, because) = game_of(next(&mut updates).await);
    assert_eq!(view.version, latest, "the latest, not the oldest it missed");
    assert_eq!(because, None, "a skipped state loses its because");
    assert_eq!(
        view.moves.len(),
        3,
        "the move list is the state, so nothing is lost"
    );
    assert!(
        quiet(&mut updates).await,
        "and it is not told the ones it skipped"
    );
}

#[tokio::test]
async fn a_state_older_than_the_one_published_never_replaces_it() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    // The game as it was one change ago, as a slower publisher still holds it.
    let older = Arc::new(GameSession::clone(
        &state.read_game(&game_id).await.unwrap(),
    ));
    let mut updates = watching(&state, &game_id, ALICE).await;
    next(&mut updates).await;
    submit_pass(&state, &game_id).await;
    let (current, _) = game_of(next(&mut updates).await);

    let applied = Applied {
        version: older.version(),
        event: None,
        finished: None,
        info: None,
    };
    publish_to_watchers(&state, &applied, older).await;

    assert!(quiet(&mut updates).await);
    assert_eq!(current.version, version_of(&state, &game_id).await);
    // And the channel still holds the newer state, for a receiver that joins
    // a moment later.
    let feed = state.subscribe_feed(&game_id).unwrap();
    let held = match &*feed.borrow() {
        Feed::State(published) => published.version,
        _ => panic!("the channel holds a state"),
    };
    assert_eq!(held, current.version);
}

#[tokio::test]
async fn an_answer_that_changes_nothing_sends_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let mut updates = watching(&state, &game_id, ALICE).await;
    next(&mut updates).await;

    // A second start and a keep after it, which apply nothing; a reminder and
    // a hide, which move no version.
    submit(&state, &game_id, from(ALICE, GameMessage::Start))
        .await
        .expect("a success");
    submit(&state, &game_id, from(ALICE, GameMessage::KeepRequested))
        .await
        .expect("a success");
    submit(
        &state,
        &game_id,
        system(SystemMessage::ReminderSent { seat: 0 }),
    )
    .await
    .expect("a reminder");

    assert!(quiet(&mut updates).await);
}

#[tokio::test]
async fn a_change_that_could_not_be_saved_is_never_told_and_the_next_one_is() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let mut updates = watching(&state, &game_id, ALICE).await;
    let (first, _) = game_of(next(&mut updates).await);

    fail_next_saves(&state, [broken()]);
    let seat = state.read_game(&game_id).await.unwrap().current_seat;
    let who = if seat == 0 { ALICE } else { BOB };
    assert!(
        submit(&state, &game_id, from(who, GameMessage::Pass { seat }))
            .await
            .is_err()
    );
    assert!(quiet(&mut updates).await, "the change did not happen");

    submit_pass(&state, &game_id).await;
    let (next_view, because) = game_of(next(&mut updates).await);
    assert_eq!(next_view.version, first.version + 1);
    assert!(because.is_some());
}

#[tokio::test]
async fn a_game_that_cannot_be_reloaded_is_not_shown_to_a_new_subscriber_until_it_can() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let version = version_of(&state, &game_id).await;
    let stored: String = sqlx::query_scalar("select snapshot_json from games where id = ?1")
        .bind(&game_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    fail_next_saves(&state, [broken()]);
    sqlx::query("update games set snapshot_json = 'not a game' where id = ?1")
        .bind(&game_id)
        .execute(&state.db)
        .await
        .unwrap();
    let seat = state.read_game(&game_id).await.unwrap().current_seat;
    let who = if seat == 0 { ALICE } else { BOB };
    submit(&state, &game_id, from(who, GameMessage::Pass { seat }))
        .await
        .err()
        .expect("the save fails");
    assert!(in_memory(&state, &game_id).await.is_unsaved());

    // D69: not the in-memory game, which is ahead of the database: 503.
    let refused = updates_for(&state, &game_id, &id(ALICE))
        .await
        .err()
        .unwrap();
    assert_eq!(refused.status_for_test(), StatusCode::SERVICE_UNAVAILABLE);

    sqlx::query("update games set snapshot_json = ?2 where id = ?1")
        .bind(&game_id)
        .bind(&stored)
        .execute(&state.db)
        .await
        .unwrap();
    let mut updates = watching(&state, &game_id, ALICE).await;
    let (view, _) = game_of(next(&mut updates).await);
    assert_eq!(
        view.version, version,
        "the stored game, without the failed change"
    );
}

#[tokio::test]
async fn a_deleted_game_ends_its_stream_with_game_removed() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let mut alice = watching(&state, &game_id, ALICE).await;
    let mut bob = watching(&state, &game_id, BOB).await;
    next(&mut alice).await;
    next(&mut bob).await;

    assert!(delete_game(&state, &game_id).await.unwrap());

    for updates in [&mut alice, &mut bob] {
        assert_eq!(
            next(updates).await,
            GameUpdate::GameRemoved(game_wire::GameId(game_id.clone()))
        );
        assert!(updates.next().await.is_none(), "nothing follows it");
    }
    // The game has no channel to join any more.
    let gone = updates_for(&state, &game_id, &id(ALICE))
        .await
        .err()
        .unwrap();
    assert_eq!(gone.status_for_test(), StatusCode::NOT_FOUND);
    assert!(!state.game_is_watched(&game_id));
}

/// What the game's channel holds now, without joining it.
fn held(state: &AppState, game_id: &str) -> bool {
    let feeds = state.feeds.lock().unwrap();
    matches!(&*feeds.get(game_id).unwrap().borrow(), Feed::State(_))
}

#[tokio::test]
async fn the_last_subscriber_to_leave_takes_the_published_game_with_it() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let mut alice = watching(&state, &game_id, ALICE).await;
    let mut bob = watching(&state, &game_id, BOB).await;
    next(&mut alice).await;
    next(&mut bob).await;
    submit_pass(&state, &game_id).await;
    assert!(
        held(&state, &game_id),
        "a change is held for its subscribers"
    );

    drop(alice);
    assert!(held(&state, &game_id), "Bob still listens");
    drop(bob);
    assert!(
        !held(&state, &game_id),
        "nobody listens, so no clone is kept"
    );

    // A later subscriber starts from the game itself and is told what follows.
    let mut carol_less = watching(&state, &game_id, ALICE).await;
    let (view, _) = game_of(next(&mut carol_less).await);
    assert_eq!(view.version, version_of(&state, &game_id).await);
}

#[tokio::test]
async fn a_stream_ends_when_its_account_loses_its_place_in_the_game() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = waiting_game(&state).await;
    let mut alice = watching(&state, &game_id, ALICE).await;
    let mut bob = watching(&state, &game_id, BOB).await;
    next(&mut alice).await;
    next(&mut bob).await;

    // Bob gives up his own seat: he holds none, and did not create the game.
    let seat = in_memory(&state, &game_id)
        .await
        .seats()
        .iter()
        .find(|seat| seat.holder() == Some(BOB))
        .unwrap()
        .id;
    submit(
        &state,
        &game_id,
        from(BOB, GameMessage::SeatWithdrawn { seat }),
    )
    .await
    .expect("a seat holder withdraws their own seat");

    // Alice is told of the change; Bob's stream ends with nothing more, and the
    // new state, which has no place for him, is not shown to him.
    next(&mut alice).await;
    assert!(
        tokio::time::timeout(Duration::from_secs(5), bob.next())
            .await
            .expect("the stream ends rather than waits")
            .is_none()
    );
}

#[tokio::test]
async fn a_game_is_told_only_to_its_own_subscribers() {
    let state = create_test_state(&test_database_url()).await;
    let one = started_game(&state).await;
    let other = started_game(&state).await;
    let mut watching_one = watching(&state, &one, ALICE).await;
    next(&mut watching_one).await;

    submit_pass(&state, &other).await;

    assert!(quiet(&mut watching_one).await);
}

#[tokio::test]
async fn an_account_with_no_place_in_the_game_is_refused_and_an_unknown_game_is_not_found() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;

    let outsider = updates_for(&state, &game_id, &id(ERIN))
        .await
        .err()
        .unwrap();
    assert_eq!(outsider.status_for_test(), StatusCode::FORBIDDEN);
    let unknown = updates_for(&state, "no-such-game", &id(ALICE))
        .await
        .err()
        .unwrap();
    assert_eq!(unknown.status_for_test(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_update_converts_to_the_state_frame_with_its_game_and_because() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = waiting_game(&state).await;
    let mut updates = watching(&state, &game_id, BOB).await;
    let update = next(&mut updates).await;

    let frame = serde_json::to_value(game_wire::update_to_dto(&update)).unwrap();
    assert_eq!(frame["kind"], "state");
    assert_eq!(frame["game"]["id"], game_id);
    assert_eq!(frame["because"], serde_json::Value::Null);
}

// ---- the old broadcast, unchanged until the ui moves -------------------------

#[tokio::test]
async fn the_old_broadcast_still_carries_the_whole_game_in_the_old_frame() {
    let state = create_test_state(&test_database_url()).await;
    let game_id = started_game(&state).await;
    let mut events = state.events.subscribe();
    let mut updates = watching(&state, &game_id, ALICE).await;
    next(&mut updates).await;

    submit_pass(&state, &game_id).await;

    // One old event for the one change, whatever the watch carries.
    let event = events.try_recv().expect("the change is broadcast");
    assert!(events.try_recv().is_err());
    let text = serde_json::to_string(&redact_event(
        event,
        &ViewerAccess::Participant { seat_number: 0 },
    ))
    .unwrap();
    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(frame["type"], "state_updated");
    // The bytes the served ui reads: the tag first, then the game with its
    // fields in order. What follows varies with the clock and the dealt racks.
    let version = frame["game"]["version"].clone();
    assert!(
        text.starts_with(&format!(
            r#"{{"type":"state_updated","game":{{"id":"{game_id}","version":{version},"status":"active","creator_player_id":"{ALICE}","variant":"official","language":"#
        )),
        "{text}"
    );
    let game = &frame["game"];
    assert_eq!(game["id"], game_id);
    for key in [
        "version",
        "participants",
        "racks",
        "moves",
        "messages",
        "turn_number",
        "bag_count",
    ] {
        assert!(game.get(key).is_some(), "the old frame has `{key}`");
    }
    assert!(game.get("seats").is_none(), "and none of the new shape's");
    // Redacted to seat 0: the other seat's rack is empty.
    assert_eq!(game["racks"][1]["counts"], serde_json::json!([]));
    assert!(
        game["racks"][0]["counts"]
            .as_array()
            .is_some_and(|c| !c.is_empty())
    );
    next(&mut updates).await;
}
