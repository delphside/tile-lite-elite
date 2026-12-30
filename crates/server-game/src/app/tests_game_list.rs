//! `GET /games`: whose list a game is in (#105; 71-03, *One version, moved in
//! one place* and the `Hide` row), driven through the routes as a client does.
//!
//! The rule, from the documents and not from the code: a seat names its player
//! while they hold it and after they declined it or were withdrawn from it; it
//! keeps the game in that player's list until the player hides it with
//! `Hide { seat: Some }`; a player's own withdrawal hides it in the same change;
//! and nothing one player does moves another player's list.

use super::tests::{
    create_test_state, read_json, register_player, send_empty_auth, send_json_auth,
    test_database_url,
};
use super::tests_send::*;
use super::*;
use api::game::{GameRelationship, GameSummaryDto};
use api::{CreateGameRequest, CreateSeatRequest, SeatClaim, SeatKind};
use axum::http::Method;

struct Three {
    state: AppState,
    app: Router,
    game_id: String,
    alice: api::PlayerSessionDto,
    bob: api::PlayerSessionDto,
    carol: api::PlayerSessionDto,
}

const ALICE_SEAT: u32 = 0;
const BOB_SEAT: u32 = 1;
const CAROL_SEAT: u32 = 2;

/// Alice creates a game for herself, Bob and Carol, and invites the two by
/// name: every seat is as listed, `Waiting`, with the two invitations unanswered.
async fn invited_game() -> Three {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = register_player(app.clone(), "Alice").await;
    let bob = register_player(app.clone(), "Bob").await;
    let carol = register_player(app.clone(), "Carol").await;
    let seat = |name: &str, claim| CreateSeatRequest {
        kind: SeatKind::Human,
        display_name: name.to_string(),
        engine_id: None,
        claim: Some(claim),
    };
    let named = |name: &str| SeatClaim::Named {
        display_name: name.to_string(),
    };
    let created: api::game::GameStateDto = read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            "/games",
            Some(&alice.session_token),
            &CreateGameRequest {
                seats: vec![
                    seat("Alice", SeatClaim::Creator),
                    seat("Bob", named("Bob")),
                    seat("Carol", named("Carol")),
                ],
                seed: Some(42),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
            },
        )
        .await,
    )
    .await;
    Three {
        state,
        app,
        game_id: created.id,
        alice,
        bob,
        carol,
    }
}

impl Three {
    /// Both invitations accepted: the game is `Waiting` with three claimed
    /// seats.
    async fn accepted(self) -> Self {
        for (token, seat) in [
            (&self.bob.session_token, BOB_SEAT),
            (&self.carol.session_token, CAROL_SEAT),
        ] {
            accepted(send_accept(self.app.clone(), token, &self.game_id, seat).await).await;
        }
        self
    }

    /// Alice, Bob and Carol's lists, as `(relationship)` of this game, in that
    /// order: `None` where it is not listed.
    async fn relationships(&self) -> [Option<GameRelationship>; 3] {
        let mut told = [None; 3];
        for (slot, player) in told.iter_mut().zip([&self.alice, &self.bob, &self.carol]) {
            *slot = self.entry(player).await.map(|game| game.relationship);
        }
        told
    }

    async fn entry(&self, player: &api::PlayerSessionDto) -> Option<GameSummaryDto> {
        let listed: Vec<GameSummaryDto> = read_json(
            send_empty_auth(
                self.app.clone(),
                Method::GET,
                "/games",
                Some(&player.session_token),
            )
            .await,
        )
        .await;
        listed.into_iter().find(|game| game.id == self.game_id)
    }
}

use GameRelationship::{Creator, Invited, Participant, YourTurn};

/// GAME-1 and GAME-12: aborting cancels every invitation still pending, so
/// once the game is over a seat left `Invited` is not an unanswered
/// invitation: it neither lists the game to its addressee, lets them read it
/// nor lets them chat in it.
#[tokio::test]
async fn an_invitee_of_a_game_that_was_aborted_has_it_neither_listed_nor_chat() {
    let game = invited_game().await;
    assert_eq!(
        game.relationships().await,
        [Some(Participant), Some(Invited), Some(Invited)]
    );
    for token in [&game.bob.session_token, &game.carol.session_token] {
        accepted(send_chat(game.app.clone(), token, &game.game_id, "before").await).await;
    }

    accepted(send_abort(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;

    assert_eq!(
        game.relationships().await,
        [Some(Participant), None, None],
        "Alice keeps it until she hides it; a cancelled invitation lists nothing"
    );
    for token in [&game.bob.session_token, &game.carol.session_token] {
        refused(
            send_chat(game.app.clone(), token, &game.game_id, "after").await,
            403,
            Reason::NotSeated,
        )
        .await;
        let read = send_empty_auth(
            game.app.clone(),
            Method::GET,
            &format!("/games/{}", game.game_id),
            Some(token),
        )
        .await;
        assert_eq!(read.status(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn a_seat_the_creator_withdraws_takes_its_game_off_its_players_list_at_once() {
    let game = invited_game().await.accepted().await;
    assert_eq!(
        game.relationships().await,
        [Some(Participant), Some(Participant), Some(Participant)]
    );

    accepted(
        send_withdraw(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            BOB_SEAT,
        )
        .await,
    )
    .await;

    // In the same change, with no hide sent, and nobody else's list moved
    // (DEL-5).
    assert_eq!(
        game.relationships().await,
        [Some(Participant), None, Some(Participant)]
    );
}

#[tokio::test]
async fn a_player_withdrawing_from_their_own_seat_has_the_game_leave_their_list_at_once() {
    let game = invited_game().await.accepted().await;

    accepted(
        send_withdraw(
            game.app.clone(),
            &game.bob.session_token,
            &game.game_id,
            BOB_SEAT,
        )
        .await,
    )
    .await;

    // In the same change, with no hide sent.
    assert_eq!(
        game.relationships().await,
        [Some(Participant), None, Some(Participant)]
    );
}

#[tokio::test]
async fn a_seat_declined_takes_its_game_off_its_players_list_at_once() {
    let game = invited_game().await;
    assert_eq!(
        game.relationships().await,
        [Some(Participant), Some(Invited), Some(Invited)]
    );

    accepted(
        send_decline(
            game.app.clone(),
            &game.bob.session_token,
            &game.game_id,
            BOB_SEAT,
        )
        .await,
    )
    .await;

    assert_eq!(
        game.relationships().await,
        [Some(Participant), None, Some(Invited)]
    );
}

#[tokio::test]
async fn a_seat_departed_from_a_game_in_play_keeps_it_listed_until_the_player_hides_it() {
    let game = invited_game().await.accepted().await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    // Alice is on turn in seat 0, and a seat may resign when it is not.
    assert_eq!(
        game.relationships().await,
        [Some(YourTurn), Some(Participant), Some(Participant)]
    );

    accepted(send_resign(game.app.clone(), &game.bob.session_token, &game.game_id, 1).await).await;

    // Two seats still play, so the game goes on, and Bob's departed seat keeps
    // it in his list.
    assert_eq!(
        game.relationships().await,
        [Some(YourTurn), Some(Participant), Some(Participant)]
    );

    accepted(
        send_hide(
            game.app.clone(),
            &game.bob.session_token,
            &game.game_id,
            Some(BOB_SEAT),
        )
        .await,
    )
    .await;

    assert_eq!(
        game.relationships().await,
        [Some(YourTurn), None, Some(Participant)]
    );
}

/// DEL-5: a timeout keeps the game listed too. Bob, not the creator, is the one
/// who times out, so nothing but his own seat can list it to him.
#[tokio::test]
async fn a_seat_that_timed_out_keeps_its_game_listed_until_the_player_hides_it() {
    let game = invited_game().await.accepted().await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    accepted(
        send_pass(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            0,
        )
        .await,
    )
    .await;
    game.state
        .lock_game(&game.game_id)
        .await
        .expect("the game exists")
        .turn_started_at = now_unix_seconds() - 60 * 60 * 24 * 365;
    expire_overdue_turns(&game.state).await;
    let departed = {
        let read = game.state.read_game(&game.game_id).await.unwrap();
        read.seats()[1].has_left()
    };
    assert!(departed, "Bob timed out");

    // Two seats still play, and it is Carol's turn.
    assert_eq!(
        game.relationships().await,
        [Some(Participant), Some(Participant), Some(YourTurn)]
    );

    accepted(
        send_hide(
            game.app.clone(),
            &game.bob.session_token,
            &game.game_id,
            Some(BOB_SEAT),
        )
        .await,
    )
    .await;

    assert_eq!(
        game.relationships().await,
        [Some(Participant), None, Some(YourTurn)]
    );
}

/// The seat Alice holds is never touched by any of this, and her own seat's
/// withdrawal does not hide her game from her either: she still created it.
#[tokio::test]
async fn a_creator_who_withdraws_their_own_seat_still_has_their_game() {
    let game = invited_game().await.accepted().await;

    accepted(
        send_withdraw(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            ALICE_SEAT,
        )
        .await,
    )
    .await;

    assert_eq!(
        game.relationships().await,
        [Some(Creator), Some(Participant), Some(Participant)]
    );
}

/// 71-03's `Hide` row, R17: a creator's `Hide` of their own seat hides that
/// seat only. The game leaves the creator's list when they hide it as its
/// creator, which is allowed once it is over.
#[tokio::test]
async fn a_creator_hiding_their_own_seat_keeps_the_game_until_they_hide_it_as_creator() {
    let game = invited_game().await.accepted().await;

    // Waiting: withdraw the seat, then hide it.
    accepted(
        send_withdraw(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            ALICE_SEAT,
        )
        .await,
    )
    .await;
    accepted(
        send_hide(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            Some(ALICE_SEAT),
        )
        .await,
    )
    .await;
    assert_eq!(game.relationships().await[0], Some(Creator), "waiting");
}

#[tokio::test]
async fn a_creator_who_left_the_game_in_play_still_has_it_until_it_is_over() {
    let game = invited_game().await.accepted().await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;

    // Alice leaves the game in play. She is still its creator, an active
    // participant (GAME-15), so cannot hide her seat before it is over
    // (DEL-5); the game goes on.
    accepted(
        send_resign(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            0,
        )
        .await,
    )
    .await;
    let own_seat = send_hide(
        game.app.clone(),
        &game.alice.session_token,
        &game.game_id,
        Some(ALICE_SEAT),
    )
    .await;
    assert_eq!(own_seat.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        game.relationships().await[0],
        Some(Participant),
        "listed still, by the seat she holds"
    );

    // Hiding it as its creator waits for the end.
    let early = send_hide(
        game.app.clone(),
        &game.alice.session_token,
        &game.game_id,
        None,
    )
    .await;
    assert_eq!(early.status(), StatusCode::BAD_REQUEST);
    assert_eq!(game.relationships().await[0], Some(Participant));

    // The others leave; the game is over, and Alice hides it as its creator.
    for (token, seat) in [(&game.bob.session_token, 1), (&game.carol.session_token, 2)] {
        let _ = send_resign(game.app.clone(), token, &game.game_id, seat).await;
    }
    accepted(
        send_hide(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(game.relationships().await[0], None);
}

/// R18: once the game is over, a creator who played in it takes it off their
/// list with one `Hide` of their own seat, as with `Hide { seat: None }`; no
/// other player's list moves.
#[tokio::test]
async fn a_creator_who_played_a_finished_game_hides_it_with_their_own_seat_once() {
    let game = invited_game().await.accepted().await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    for (token, seat) in [(&game.bob.session_token, 1), (&game.carol.session_token, 2)] {
        accepted(send_resign(game.app.clone(), token, &game.game_id, seat).await).await;
    }
    let before = game.relationships().await;
    assert_eq!(before[0], Some(Participant), "Alice still holds her seat");

    accepted(
        send_hide(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            Some(ALICE_SEAT),
        )
        .await,
    )
    .await;

    assert_eq!(
        game.relationships().await,
        [None, before[1], before[2]],
        "Alice's list loses the game and nobody else's changes"
    );
}

/// R19: in a finished game a player who is not the creator hides their own
/// seat and the game leaves their list only: the creator still has it listed
/// and a third player's entry is unchanged. The rule is the creator's alone, to
/// take the game off a creator's list with their own seat (71-03's `Hide` row).
#[tokio::test]
async fn a_non_creator_hiding_their_own_seat_of_a_finished_game_leaves_the_creators_list_alone() {
    let game = invited_game().await.accepted().await;
    // Alice withdraws her seat, so the game is listed for her only as its
    // creator, which is what a wrongful hide would take away.
    accepted(
        send_withdraw(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            ALICE_SEAT,
        )
        .await,
    )
    .await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    // Bob resigns: the game is over.
    accepted(send_resign(game.app.clone(), &game.bob.session_token, &game.game_id, 0).await).await;
    let before = game.relationships().await;
    assert_eq!(before[0], Some(Creator));
    assert!(before[1].is_some() && before[2].is_some());

    accepted(
        send_hide(
            game.app.clone(),
            &game.bob.session_token,
            &game.game_id,
            Some(BOB_SEAT),
        )
        .await,
    )
    .await;

    assert_eq!(
        game.relationships().await,
        [before[0], None, before[2]],
        "only Bob's list loses the game: the creator keeps it and Carol's entry is as it was"
    );
}

/// R18: the creator who withdrew and hid their own seat while the game was
/// `Waiting` still has it listed once it is started.
#[tokio::test]
async fn a_creator_who_withdrew_and_hid_their_seat_still_has_the_game_after_the_start() {
    let game = invited_game().await.accepted().await;
    accepted(
        send_withdraw(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            ALICE_SEAT,
        )
        .await,
    )
    .await;
    accepted(
        send_hide(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            Some(ALICE_SEAT),
        )
        .await,
    )
    .await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    assert_eq!(game.relationships().await[0], Some(Creator));
}

/// A creator who withdrew their own seat, then aborted the game and hid it
/// with no seat, no longer has it listed: the hide takes their spent seat too.
#[tokio::test]
async fn a_creator_who_withdrew_their_seat_and_hides_an_aborted_game_with_no_seat_loses_it() {
    let game = invited_game().await;
    accepted(
        send_withdraw(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            ALICE_SEAT,
        )
        .await,
    )
    .await;
    accepted(send_abort(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    assert_eq!(game.relationships().await[0], Some(Creator));
    accepted(
        send_hide(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(game.relationships().await[0], None);
}

/// A decliner's game is off their list from the decline, and stays off at the
/// start, which drops the spent seats.
#[tokio::test]
async fn a_decliners_game_stays_off_their_list_at_the_start() {
    let game = invited_game().await;
    accepted(
        send_decline(
            game.app.clone(),
            &game.bob.session_token,
            &game.game_id,
            BOB_SEAT,
        )
        .await,
    )
    .await;
    accepted(
        send_accept(
            game.app.clone(),
            &game.carol.session_token,
            &game.game_id,
            CAROL_SEAT,
        )
        .await,
    )
    .await;
    assert_eq!(game.relationships().await[1], None);

    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    assert_eq!(game.relationships().await[1], None);
}

/// GAME-12: a caller who may not chat in the game is told of no message.
#[tokio::test]
async fn a_decliner_is_told_of_no_message_in_a_game_they_may_not_chat_in() {
    let game = invited_game().await;
    accepted(
        send_decline(
            game.app.clone(),
            &game.bob.session_token,
            &game.game_id,
            BOB_SEAT,
        )
        .await,
    )
    .await;
    accepted(
        send_accept(
            game.app.clone(),
            &game.carol.session_token,
            &game.game_id,
            CAROL_SEAT,
        )
        .await,
    )
    .await;
    accepted(
        send_chat(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            "hello",
        )
        .await,
    )
    .await;

    let carol = game.entry(&game.carol).await.expect("listed");
    assert!(carol.last_message_received_at.is_some(), "the control");
    assert!(
        game.entry(&game.bob).await.is_none(),
        "the decliner's list has no such game"
    );
}

/// A player who declined and is then invited again has the game listed as an
/// invitation to answer, not as a seat they hold or hid.
#[tokio::test]
async fn a_decliner_invited_again_finds_the_new_invitation_in_their_list() {
    let game = invited_game().await;
    accepted(
        send_decline(
            game.app.clone(),
            &game.bob.session_token,
            &game.game_id,
            BOB_SEAT,
        )
        .await,
    )
    .await;
    accepted(
        send_add_seat(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            api::game::NewSeatDto::ByName {
                display_name: "Bob".to_string(),
            },
        )
        .await,
    )
    .await;

    let bobs = game.entry(&game.bob).await.expect("listed");
    assert_eq!(bobs.relationship, Invited);
    assert_eq!(bobs.invitation_seat, Some(3));
}

/// The list's seats carry no rack, whatever the viewer holds (`rack` is always
/// `None` there): a started game, where the caller's own rack is visible in
/// `GET /games/{id}`, lists its seats without one.
#[tokio::test]
async fn a_listed_game_carries_no_rack() {
    let game = invited_game().await.accepted().await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;

    // The game itself shows Alice her own rack, so there is one to leak.
    let full: api::game::GameStateDto = read_json(
        send_empty_auth(
            game.app.clone(),
            Method::GET,
            &format!("/games/{}", game.game_id),
            Some(&game.alice.session_token),
        )
        .await,
    )
    .await;
    assert!(
        full.seats.iter().any(|seat| seat.rack.is_some()),
        "the control: the game's own read shows the caller a rack"
    );

    for player in [&game.alice, &game.bob, &game.carol] {
        let listed = game.entry(player).await.expect("listed");
        assert_eq!(listed.seats.len(), 3);
        assert!(
            listed.seats.iter().all(|seat| seat.rack.is_none()),
            "a listed seat carries no rack"
        );
    }
}

/// Once the game is over, the creator's `Hide` with no seat takes it off their
/// list whatever state their own seat is in: a seat they still hold, one they
/// played to the end, or one they gave up.
#[tokio::test]
async fn a_creator_holding_a_claimed_seat_hides_an_aborted_game_with_no_seat() {
    let game = invited_game().await.accepted().await;
    accepted(send_abort(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    assert!(
        game.relationships().await[0].is_some(),
        "listed until hidden"
    );
    accepted(
        send_hide(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(game.relationships().await[0], None);
}

#[tokio::test]
async fn a_creator_who_played_to_the_end_hides_the_game_with_no_seat() {
    let game = invited_game().await.accepted().await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    for (token, seat) in [(&game.bob.session_token, 1), (&game.carol.session_token, 2)] {
        accepted(send_resign(game.app.clone(), token, &game.game_id, seat).await).await;
    }
    assert!(
        game.relationships().await[0].is_some(),
        "listed until hidden"
    );
    accepted(
        send_hide(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(game.relationships().await[0], None);
}

#[tokio::test]
async fn a_creator_who_resigned_hides_the_ended_game_with_no_seat() {
    let game = invited_game().await.accepted().await;
    accepted(send_start(game.app.clone(), &game.alice.session_token, &game.game_id).await).await;
    accepted(
        send_resign(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            0,
        )
        .await,
    )
    .await;
    accepted(send_resign(game.app.clone(), &game.bob.session_token, &game.game_id, 1).await).await;
    assert!(
        game.relationships().await[0].is_some(),
        "listed until hidden"
    );
    accepted(
        send_hide(
            game.app.clone(),
            &game.alice.session_token,
            &game.game_id,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(game.relationships().await[0], None);
}
