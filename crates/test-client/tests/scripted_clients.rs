//! WP A's component tests of the server through its external transport
//! (71-test-wp-a.md): client A acts, client B observes. Each test is a script
//! on `test-client`'s own drivers, against a server of its own or the one
//! `TLE_TEST_SERVER_URL` names.

mod common;

use api::game::{ChangeCategory, GameEventDto};
use common::*;
use game_wire::{ChatContent, GameStatus, Invitation, NewSeat, SeatId, SeatRack, SeatState};
use test_client::NewGame;

const BOB_SEAT: SeatId = SeatId(1);
const CAROL_SEAT: SeatId = SeatId(2);

/// A scripted second client sees every change the first makes, invitations
/// included, within one update (71-test-wp-a).
#[tokio::test]
async fn a_second_client_sees_every_change_the_first_makes_within_one_update() {
    let server = TestServer::start().await;
    let (mut alice, mut bob) = (server.client("alice").await, server.client("bob").await);
    let carol = server.client("carol").await;

    // The creation is Bob's invitation: Bob finds the game on his list, and
    // as the addressee may watch it.
    let created = alice
        .create_game(
            &NewGame::new()
                .own("Alice")
                .named(bob.display_name())
                .seed(7),
        )
        .await
        .expect("the game is created");
    let id = created.game_id.clone();
    assert!(
        bob.games()
            .await
            .unwrap()
            .iter()
            .any(|g| g.id == id.0 && g.invitation_seat == Some(1)),
        "the invitation is on Bob's list"
    );
    alice.watch(&id).await.expect("the creator watches");
    bob.watch(&id).await.expect("the addressee watches");
    opening(&mut alice).await;
    let first = opening(&mut bob).await;
    assert!(matches!(
        &first.seat(BOB_SEAT).unwrap().state,
        SeatState::Invited(Invitation::ByName { addressee }) if addressee.0 == bob.player_id()
    ));

    // An invitation sent: Bob, already watching, sees the new seat at once.
    let added = alice
        .add_seat(
            &id,
            NewSeat::ByName {
                display_name: carol.display_name().to_string(),
            },
        )
        .await
        .expect("a seat is added");
    let version = added.view.version;
    let view = sees(&mut bob, version, |e| {
        matches!(e, GameEventDto::SeatAdded { seat: 2 })
    })
    .await;
    assert!(matches!(
        view.seat(CAROL_SEAT).unwrap().state,
        SeatState::Invited(_)
    ));
    sees(&mut alice, version, |e| {
        matches!(e, GameEventDto::SeatAdded { seat: 2 })
    })
    .await;

    // The addressee accepts; the creator withdraws the seat nobody took.
    let accepted = bob.accept(&id, BOB_SEAT).await.expect("accepted");
    let view = sees(&mut alice, accepted.view.version, |e| {
        matches!(e, GameEventDto::InvitationAccepted { seat: 1 })
    })
    .await;
    assert_eq!(view.seat(BOB_SEAT).unwrap().state, SeatState::Claimed);
    sees(&mut bob, accepted.view.version, |e| {
        matches!(e, GameEventDto::InvitationAccepted { .. })
    })
    .await;

    let withdrawn = alice.withdraw(&id, CAROL_SEAT).await.expect("withdrawn");
    let view = sees(&mut bob, withdrawn.view.version, |e| {
        matches!(e, GameEventDto::SeatWithdrawn { seat: 2 })
    })
    .await;
    assert_eq!(view.seat(CAROL_SEAT).unwrap().state, SeatState::Withdrawn);
    sees(&mut alice, withdrawn.view.version, |_| true).await;

    // A chat is a change too, and a periphery one.
    let said = bob.chat(&id, "good luck").await.expect("chat");
    let view = sees(&mut alice, said.view.version, |e| {
        e.category() == ChangeCategory::Periphery
    })
    .await;
    assert_eq!(
        view.messages.last().map(|m| m.content.clone()),
        Some(ChatContent::Posted {
            player: game_wire::PlayerId(bob.player_id().to_string()),
            body: "good luck".to_string()
        })
    );
    sees(&mut bob, said.view.version, |_| true).await;

    let swapped = alice.swap(&id, SeatId(0), BOB_SEAT).await.expect("swapped");
    sees(&mut bob, swapped.view.version, |e| {
        matches!(e, GameEventDto::SeatsSwapped { a: 0, b: 1 })
    })
    .await;
    sees(&mut alice, swapped.view.version, |_| true).await;

    // The start deals: each client sees its own rack and only the count of the
    // other's. After the swap Bob moves first.
    let started = alice.start(&id).await.expect("started");
    let seen_by_bob = sees(&mut bob, started.view.version, |e| {
        matches!(e, GameEventDto::Started)
    })
    .await;
    let seen_by_alice = sees(&mut alice, started.view.version, |_| true).await;
    assert_eq!(seen_by_bob.status, GameStatus::Active);
    let rack = |view: &game_wire::GameView, player: &str| {
        view.seats
            .iter()
            .find(|seat| seat.player.as_ref().is_some_and(|p| p.0 == player))
            .map(|seat| match &seat.state {
                SeatState::Playing { rack, .. } => rack.clone(),
                other => panic!("a seat in play, not {other:?}"),
            })
            .unwrap()
    };
    assert!(matches!(
        rack(&seen_by_bob, bob.player_id()),
        SeatRack::Visible(_)
    ));
    assert!(matches!(
        rack(&seen_by_bob, alice.player_id()),
        SeatRack::Hidden(7)
    ));
    assert!(matches!(
        rack(&seen_by_alice, alice.player_id()),
        SeatRack::Visible(_)
    ));
    assert_eq!(seen_by_bob.current_seat, 0);
    assert_eq!(seen_by_bob.number_of(BOB_SEAT), Some(0));

    // Turns: each pass reaches the other player within one update.
    let passed = bob.pass(&id, 0).await.expect("Bob is on turn");
    sees(&mut alice, passed.view.version, |e| {
        matches!(e, GameEventDto::Passed { seat: 0, .. })
    })
    .await;
    sees(&mut bob, passed.view.version, |_| true).await;
    let passed = alice.pass(&id, 1).await.expect("then Alice");
    sees(&mut bob, passed.view.version, |e| {
        matches!(e, GameEventDto::Passed { seat: 1, .. })
    })
    .await;
    sees(&mut alice, passed.view.version, |_| true).await;

    let aborted = alice.abort(&id).await.expect("aborted");
    let view = sees(&mut bob, aborted.view.version, |e| {
        matches!(e, GameEventDto::Aborted)
    })
    .await;
    assert_eq!(view.status, GameStatus::Aborted);
    assert!(
        matches!(
            alice.nothing_for(QUIET).await,
            Err(test_client::NotQuiet::Update(_))
        ),
        "Alice's own abort reaches her stream"
    );
}

/// An event for one game reaches no socket of another game (71-test-wp-a).
#[tokio::test]
async fn an_event_for_one_game_reaches_no_socket_of_another_game() {
    let server = TestServer::start().await;
    let mut alice = server.client("alice").await;
    let (mut bob, mut carol) = (server.client("bob").await, server.client("carol").await);

    // Alice made two games, one with Bob and one with Carol, and watches both
    // (two sockets); Bob watches the first, Carol the second.
    let one = alice
        .create_game(&NewGame::new().own("A").named(bob.display_name()).seed(1))
        .await
        .unwrap()
        .game_id;
    let two = alice
        .create_game(&NewGame::new().own("A").named(carol.display_name()).seed(2))
        .await
        .unwrap()
        .game_id;
    alice.watch(&one).await.unwrap();
    alice.watch(&two).await.unwrap();
    bob.watch(&one).await.unwrap();
    carol.watch(&two).await.unwrap();
    opening(&mut alice).await;
    opening(&mut alice).await;
    opening(&mut bob).await;
    opening(&mut carol).await;

    // Three changes in the second game.
    alice.chat(&two, "hello Carol").await.unwrap();
    alice.add_seat(&two, NewSeat::Open).await.unwrap();
    let last = carol.accept(&two, SeatId(1)).await.unwrap().view.version;

    // Carol, and Alice's second socket, are told up to the last of them, each
    // update of the second game.
    for watcher in [&mut carol, &mut alice] {
        loop {
            let (view, _) = game_of(
                watcher
                    .next_update(PATIENCE)
                    .await
                    .expect("told of game two"),
            );
            assert_eq!(
                view.game_id,
                two,
                "{} was told of another game",
                watcher.display_name()
            );
            if view.version == last {
                break;
            }
        }
    }
    // None of them reached the first game's sockets: Bob's, and Alice's other.
    bob.nothing_for(QUIET)
        .await
        .expect("nothing of game two on game one's socket");
    alice
        .nothing_for(QUIET)
        .await
        .expect("nothing of game two on Alice's game-one socket");

    // The control: a change in the first game reaches its sockets, as that
    // game's, and the second game's sockets are told nothing of it.
    let change = alice.chat(&one, "hello Bob").await.unwrap().view.version;
    let view = sees(&mut bob, change, |_| true).await;
    assert_eq!(view.game_id, one);
    let (view, _) = game_of(alice.next_update(PATIENCE).await.unwrap());
    assert_eq!((view.game_id, view.version), (one, change));
    carol
        .nothing_for(QUIET)
        .await
        .expect("nothing of game one on game two's socket");
}

/// A rename reaches every game the player is in, and a second client watching
/// one is told within one update, naming the new name (71-test-wp-a, box 33).
#[tokio::test]
async fn a_second_client_sees_a_players_new_name_within_one_update() {
    let server = TestServer::start().await;
    let (mut alice, mut bob) = (server.client("alice").await, server.client("bob").await);
    let created = alice
        .create_game(&NewGame::new().own("A").named(bob.display_name()).seed(3))
        .await
        .expect("the game is created");
    let id = created.game_id.clone();
    alice.watch(&id).await.unwrap();
    bob.watch(&id).await.unwrap();
    let before = opening(&mut alice).await;
    opening(&mut bob).await;
    let alices_id = alice.player_id().to_string();
    let old_name = alice.display_name().to_string();
    assert!(
        before
            .players
            .iter()
            .any(|p| p.id.0 == alices_id && p.display_name == old_name)
    );

    let new_name = format!("{old_name}-renamed");
    alice.rename(&new_name).await.expect("the rename is made");

    let version = created.version + 1;
    let view = sees(&mut bob, version, |event| {
        matches!(event, GameEventDto::UserDetailsUpdated { player } if *player == alices_id)
    })
    .await;
    assert_eq!(
        view.players
            .iter()
            .find(|p| p.id.0 == alices_id)
            .map(|p| p.display_name.as_str()),
        Some(new_name.as_str()),
        "the watcher sees the new name"
    );
    sees(&mut alice, version, |event| {
        event.category() == ChangeCategory::Game
    })
    .await;
}
