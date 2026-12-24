//! How a game's stream ends, and what the link makes of a server that is not
//! there (71-05, *The interface layer*; docs/1.10's close codes).

mod common;

use common::*;
use game_wire::{GameLink, GameMessage, GameUpdate, SeatId, SubmitError};
use test_client::{Client, Endpoint, ExternalLink, NewGame, SignInError, StreamEnd, WaitError};

const BOB_SEAT: SeatId = SeatId(1);
const CAROL_SEAT: SeatId = SeatId(2);

/// A viewer who loses their place in a game has its stream ended with close
/// 4403, whether the creator withdrew their seat or they declined it
/// (71-test-wp-a; the server's frames follow the seats as the game stands).
#[tokio::test]
async fn a_viewer_who_loses_their_place_has_their_stream_ended_with_4403() {
    let server = TestServer::start().await;
    let mut alice = server.client("alice").await;
    let (mut bob, mut carol) = (server.client("bob").await, server.client("carol").await);
    let id = alice
        .create_game(
            &NewGame::new()
                .own("Alice")
                .named(bob.display_name())
                .named(carol.display_name())
                .seed(3),
        )
        .await
        .unwrap()
        .game_id;
    for client in [&mut alice, &mut bob, &mut carol] {
        client.watch(&id).await.expect("an addressee watches");
        opening(client).await;
    }

    // The creator withdraws Carol's seat: she has no place in the game now.
    let withdrawn = alice.withdraw(&id, CAROL_SEAT).await.unwrap();
    assert_eq!(
        carol.next_update(PATIENCE).await,
        Err(WaitError::Closed),
        "Carol is told of nothing: her stream ends"
    );
    assert_eq!(carol.end_of(&id), Some(StreamEnd::NotInGame));
    // Everybody who kept their place goes on being told.
    sees(&mut alice, withdrawn.view.version, |_| true).await;
    sees(&mut bob, withdrawn.view.version, |_| true).await;

    // Bob declines his own invitation: the same end, for the same reason.
    let declined = bob.decline(&id, BOB_SEAT).await.unwrap();
    assert_eq!(bob.next_update(PATIENCE).await, Err(WaitError::Closed));
    assert_eq!(bob.end_of(&id), Some(StreamEnd::NotInGame));
    sees(&mut alice, declined.view.version, |_| true).await;
    assert_eq!(alice.end_of(&id), None, "the creator's stream goes on");

    // And a new subscription is refused as the read of the game is.
    let mut bob_again = bob.new_link();
    assert!(matches!(
        bob_again.subscribe(&id).await,
        Err(test_client::SubscribeError::Refused(body)) if body.status == 403
    ));
}

/// A deleted game's stream ends: `GameRemoved`, then close 4404 (71-test-wp-a).
#[tokio::test]
async fn a_deleted_games_stream_ends_with_game_removed_and_4404() {
    let server = TestServer::start().await;
    if !server.admin_reachable() {
        eprintln!("skipped: the admin routes answer the loopback only");
        return;
    }
    let mut alice = server.client("alice").await;
    let mut bob = server.client("bob").await;
    let id = alice
        .create_game(
            &NewGame::new()
                .own("Alice")
                .named(bob.display_name())
                .seed(4),
        )
        .await
        .unwrap()
        .game_id;
    alice.watch(&id).await.unwrap();
    bob.watch(&id).await.unwrap();
    opening(&mut alice).await;
    opening(&mut bob).await;

    server.admin_delete(&id.0).await;

    for client in [&mut alice, &mut bob] {
        let told = client
            .next_update(PATIENCE)
            .await
            .expect("told it was deleted");
        assert_eq!(told, GameUpdate::GameRemoved(id.clone()));
        assert_eq!(client.next_update(PATIENCE).await, Err(WaitError::Closed));
        assert_eq!(client.end_of(&id), Some(StreamEnd::Removed));
    }
    // Nothing is left to read, and a message to it is as for a game that is
    // not there.
    assert!(alice.game(&id).await.is_err());
    match alice.chat(&id, "anyone?").await {
        Err(SubmitError::Refused(body)) => assert_eq!(body.status, 404),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A server that stops ends each stream with 1001, *going away*, which the link
/// reads as the end of that game's stream, not as a fault (71-test-wp-a).
#[tokio::test]
async fn a_stopping_server_ends_each_stream_with_1001() {
    let server = TestServer::start().await;
    let Some(state) = server.state.clone() else {
        eprintln!("skipped: only the in-process server can be told to stop");
        return;
    };
    let mut alice = server.client("alice").await;
    let id = alice
        .create_game(&NewGame::new().own("Alice").open().seed(5))
        .await
        .unwrap()
        .game_id;
    alice.watch(&id).await.unwrap();
    opening(&mut alice).await;

    state.begin_shutdown().await;

    assert_eq!(alice.next_update(PATIENCE).await, Err(WaitError::Closed));
    assert_eq!(alice.end_of(&id), Some(StreamEnd::GoingAway));
}

/// A server nobody answers for is the link error 71-05 names, `Unreachable`,
/// for a sign-in, a submission and a subscription alike.
#[tokio::test]
async fn an_unreachable_server_is_unreachable() {
    let mut server = TestServer::start().await;
    if server.state.is_none() {
        eprintln!("skipped: only the in-process server can be stopped");
        return;
    }
    let alice = server.client("alice").await;
    let id = alice
        .create_game(&NewGame::new().own("Alice").open().seed(6))
        .await
        .unwrap()
        .game_id;
    let mut link: ExternalLink = alice.new_link();
    let endpoint: Endpoint = server.endpoint.clone();

    server.stop_listening().await;

    assert_eq!(
        link.submit(id.clone(), GameMessage::Abort).await,
        Err(SubmitError::Unreachable)
    );
    assert_eq!(
        link.subscribe(&id).await,
        Err(test_client::SubscribeError::Unreachable)
    );
    assert!(matches!(
        Client::sign_in(&endpoint, "nobody", "nothing").await,
        Err(SignInError::Unreachable)
    ));
    assert_eq!(link.on_event().await, Err(game_wire::LinkError::Closed));
}
