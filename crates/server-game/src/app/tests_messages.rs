//! `POST /games/{game_id}/messages`, the emailed link's accept and decline,
//! `GET /open-seats` and the invitation's preview, at HTTP level (71-05, *The
//! interface layer*; 71-03's table of who may send what; 71-04, *Who may
//! accept*; INV-2, INV-5, INV-8, GAME-10).
//!
//! Each kind of message is sent once where it is allowed and once where it is
//! refused, by the status and the reason a client reads. The link's refusals
//! are tested case by case, and the log's rows are read from the database.

use super::tests::{
    create_test_state, create_two_human_game, read_json, register_player, send_empty_auth,
    send_json_auth, test_database_url,
};
use super::tests_game_service::{broken, fail_next_saves, version_of};
use super::tests_send::*;
use super::*;
use api::game::{
    GameMessageDto as M, InfoReason, InvitationDto, InvitationPreviewDto as Preview, NewSeatDto,
    OpenSeatDto, SeatDto, SeatRackDto, SeatStateDto,
};
use api::{CreateGameRequest, CreateSeatRequest, SeatClaim, SeatKind, TileDto};
use axum::http::Method;
use rules_shared::{Letter, MoveGenerator, Rack, RulesEngine};
use sqlx::Row;

pub(super) async fn send(state: &AppState, token: &str, game_id: &str, message: M) -> Answer {
    send_message(build_router(state.clone()), Some(token), game_id, message).await
}

pub(super) fn seat(game: &api::game::GameStateDto, id: u32) -> &SeatDto {
    game.seats
        .iter()
        .find(|seat| seat.id == id)
        .unwrap_or_else(|| panic!("the view has seat {id}"))
}

pub(super) fn rack_of(letters: &[char]) -> Rack {
    let mut rack = Rack::default();
    for letter in letters {
        rack.add_letter(Letter::from(*letter));
    }
    rack
}

pub(super) fn human(name: &str, claim: SeatClaim) -> CreateSeatRequest {
    CreateSeatRequest {
        kind: SeatKind::Human,
        display_name: name.to_string(),
        engine_id: None,
        claim: Some(claim),
    }
}

/// A game made through `POST /games`, as its creator's client makes it.
pub(super) async fn create(state: &AppState, token: &str, seats: Vec<CreateSeatRequest>) -> String {
    let created: api::game::GameStateDto = read_json(
        send_json_auth(
            build_router(state.clone()),
            Method::POST,
            "/games",
            Some(token),
            &CreateGameRequest {
                seats,
                seed: Some(5),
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
    created.id
}

/// Alice's waiting game: her own seat, and a seat anybody may take.
pub(super) async fn alices_open_game(state: &AppState, alice: &str) -> String {
    create(
        state,
        alice,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Open seat", SeatClaim::Open),
        ],
    )
    .await
}

pub(super) async fn seat_id(state: &AppState, game_id: &str, number: u8) -> u32 {
    let game = state.read_game(game_id).await.expect("the game exists");
    game.seats()
        .iter()
        .find(|seat| seat.number == number)
        .expect("the seat exists")
        .id
        .0
}

/// The invitation row a seat was sent under: its ID is the link's.
pub(super) async fn invitation_of(state: &AppState, game_id: &str, seat: u32) -> String {
    persistence::get_invitations_for_game(&state.db, game_id)
        .await
        .expect("the rows load")
        .into_iter()
        .find(|row| row.seat_id.0 == seat)
        .expect("the seat was sent an invitation")
        .id
}

pub(super) async fn accept_link(state: &AppState, token: Option<&str>, invitation: &str) -> Answer {
    send_accept_by_link(build_router(state.clone()), token, invitation).await
}

pub(super) async fn decline_link(
    state: &AppState,
    token: Option<&str>,
    invitation: &str,
) -> Answer {
    send_decline_by_link(build_router(state.clone()), token, invitation).await
}

async fn preview(state: &AppState, token: Option<&str>, invitation: &str) -> Answer {
    send_empty_auth(
        build_router(state.clone()),
        Method::GET,
        &format!("/invitations/{invitation}/preview"),
        token,
    )
    .await
}

async fn open_seats(state: &AppState, token: Option<&str>) -> Answer {
    send_empty_auth(
        build_router(state.clone()),
        Method::GET,
        "/open-seats",
        token,
    )
    .await
}

pub(super) async fn log_rows(
    state: &AppState,
    game_id: &str,
) -> Vec<(String, Option<String>, String)> {
    sqlx::query(
        "select kind, actor_id, payload_json from game_events where game_id = ?1 order by version",
    )
    .bind(game_id)
    .fetch_all(&state.db)
    .await
    .expect("the log loads")
    .into_iter()
    .map(|row| (row.get(0), row.get(1), row.get(2)))
    .collect()
}

/// Alice and Bob in a game under way, with racks the test knows: seat 0 holds
/// A and T, seat 1 a Q, and the bag has tiles to spare.
async fn game_under_way(state: &AppState) -> (String, String, String) {
    let game = create_two_human_game(build_router(state.clone())).await;
    {
        let mut held = state.lock_game(&game.game.id).await.expect("the game");
        *held.bag_mut() = vec![rules_shared::Tile::Letter(Letter::from('X')); 20];
        held.seats_mut()[0].set_rack(rack_of(&['A', 'T']));
        held.seats_mut()[1].set_rack(rack_of(&['Q']));
    }
    (
        game.game.id,
        game.alice.session_token,
        game.bob.session_token,
    )
}

pub(super) fn opening_move(state_game: &GameSession) -> api::MoveCandidateDto {
    let engine = RulesEngine {
        rules: &state_game.rules,
        dictionary: rules_shared::dictionary_by_name(&state_game.rules.language)
            .expect("the game's dictionary"),
    };
    let candidate = engine
        .enumerate_legal_moves(state_game.state(), &state_game.seats()[0].rack())
        .next()
        .expect("A and T open");
    game_wire::move_candidate_to_dto(&candidate, &state_game.rules.alphabet)
}

// ---- play: place, pass, exchange, resign ---------------------------------------

#[tokio::test]
async fn a_move_is_applied_and_answered_with_the_callers_view() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, alice, bob) = game_under_way(&state).await;
    let candidate = opening_move(&state.read_game(&game_id).await.unwrap());
    let before = version_of(&state, &game_id).await;

    // Refused: seat 0 is Alice's, so Bob may not move it.
    refused(
        send(
            &state,
            &bob,
            &game_id,
            M::Place {
                seat: 0,
                candidate: candidate.clone(),
            },
        )
        .await,
        403,
        Reason::NotYourSeat,
    )
    .await;
    // Refused by the wire: a letter the alphabet has not, naming the value.
    let mut odd = candidate.clone();
    odd.tiles[0].tile = TileDto::Letter {
        letter: "1".to_string(),
    };
    let error = refused(
        send(
            &state,
            &alice,
            &game_id,
            M::Place {
                seat: 0,
                candidate: odd,
            },
        )
        .await,
        400,
        Reason::MoveRefused,
    )
    .await;
    assert!(error.sentence().contains("'1' is not a letter"));
    assert_eq!(
        version_of(&state, &game_id).await,
        before,
        "nothing changed"
    );

    let answer =
        accepted(send(&state, &alice, &game_id, M::Place { seat: 0, candidate }).await).await;
    assert_eq!(answer.reason, None);
    assert_eq!(answer.game.version, before + 1);
    assert_eq!(answer.game.moves.len(), 1);
    // The caller's own rack, and only the count of the other.
    assert!(matches!(
        seat(&answer.game, 0).rack,
        Some(SeatRackDto::Visible { .. })
    ));
    assert!(matches!(
        seat(&answer.game, 1).rack,
        Some(SeatRackDto::Hidden { .. })
    ));
    assert_eq!(version_of(&state, &game_id).await, before + 1);
}

#[tokio::test]
async fn a_pass_an_exchange_and_a_resignation_are_messages_too() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, alice, bob) = game_under_way(&state).await;

    // Bob's pass is out of turn.
    refused(
        send(&state, &bob, &game_id, M::Pass { seat: 1 }).await,
        400,
        Reason::NotYourTurn,
    )
    .await;
    let answer = accepted(send(&state, &alice, &game_id, M::Pass { seat: 0 }).await).await;
    assert_eq!(answer.game.current_seat, 1);

    // Bob holds a Q, not an A.
    refused(
        send(
            &state,
            &bob,
            &game_id,
            M::Exchange {
                seat: 1,
                tiles: vec![TileDto::Letter {
                    letter: "A".to_string(),
                }],
            },
        )
        .await,
        400,
        Reason::MoveRefused,
    )
    .await;
    let answer = accepted(
        send(
            &state,
            &bob,
            &game_id,
            M::Exchange {
                seat: 1,
                tiles: vec![TileDto::Letter {
                    letter: "Q".to_string(),
                }],
            },
        )
        .await,
    )
    .await;
    assert_eq!(answer.game.current_seat, 0);

    // A resignation needs no turn: Bob's, with Alice on turn, ends the game.
    let answer = accepted(send(&state, &bob, &game_id, M::Resign { seat: 1 }).await).await;
    assert_eq!(answer.game.status, api::GameStatus::Finished);
    refused(
        send(&state, &bob, &game_id, M::Resign { seat: 1 }).await,
        400,
        Reason::GameNotActive,
    )
    .await;
}

// ---- the creator's messages ------------------------------------------------------

#[tokio::test]
async fn the_creator_adds_each_kind_of_seat_and_each_invited_seat_is_sent() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let game_id = alices_open_game(&state, &alice.session_token).await;
    let (a, b) = (&alice.session_token, &bob.session_token);

    refused(
        send(
            &state,
            b,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::Open,
            },
        )
        .await,
        403,
        Reason::NotGameCreator,
    )
    .await;
    refused(
        send(
            &state,
            a,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::ByName {
                    display_name: "Nobody".to_string(),
                },
            },
        )
        .await,
        404,
        Reason::PlayerNotFound,
    )
    .await;

    // By name, as its owner spells it.
    let answer = accepted(
        send(
            &state,
            a,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::ByName {
                    display_name: "bob".to_string(),
                },
            },
        )
        .await,
    )
    .await;
    assert_eq!(answer.game.seats.len(), 3);
    let by_name = seat_id(&state, &game_id, 2).await;
    assert!(matches!(
        &seat(&answer.game, by_name).state,
        SeatStateDto::Invited { invitation: InvitationDto::ByName { addressee_id } }
            if *addressee_id == bob.player_id
    ));
    // Its invitation was sent with it: a row under the seat.
    invitation_of(&state, &game_id, by_name).await;

    // By email: the creator sees the address, and a row is written.
    let answer = accepted(
        send(
            &state,
            a,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::ByEmail {
                    email: "carol@example.com".to_string(),
                },
            },
        )
        .await,
    )
    .await;
    let by_email = seat_id(&state, &game_id, 3).await;
    assert!(matches!(
        &seat(&answer.game, by_email).state,
        SeatStateDto::Invited { invitation: InvitationDto::Email { address: Some(address), .. } }
            if address == "carol@example.com"
    ));
    invitation_of(&state, &game_id, by_email).await;

    // An open seat, and a bot, which is held on the spot.
    accepted(
        send(
            &state,
            a,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::Open,
            },
        )
        .await,
    )
    .await;
    let answer = accepted(
        send(
            &state,
            a,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::Bot {
                    player_id: greedy_account(&state),
                },
            },
        )
        .await,
    )
    .await;
    assert_eq!(answer.game.seats.len(), 6);
    assert!(matches!(
        seat(&answer.game, seat_id(&state, &game_id, 5).await).state,
        SeatStateDto::Claimed
    ));
    // Each change is in the log with Alice as its actor.
    let rows = log_rows(&state, &game_id).await;
    let added: Vec<_> = rows.iter().filter(|row| row.0 == "seat_added").collect();
    assert_eq!(added.len(), 4);
    assert!(
        added
            .iter()
            .all(|row| row.1.as_deref() == Some(alice.player_id.as_str()))
    );
}

#[tokio::test]
async fn the_creator_swaps_withdraws_and_starts_and_nobody_else_may() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let mallory = register_player(build_router(state.clone()), "Mallory").await;
    let (a, b, m) = (
        &alice.session_token,
        &bob.session_token,
        &mallory.session_token,
    );
    let game_id = create(
        &state,
        a,
        vec![
            human("Alice", SeatClaim::Creator),
            human(
                "Bob",
                SeatClaim::Named {
                    display_name: "Bob".to_string(),
                },
            ),
            human("Open seat", SeatClaim::Open),
        ],
    )
    .await;
    let (alice_seat, bob_seat, open_seat) = (
        seat_id(&state, &game_id, 0).await,
        seat_id(&state, &game_id, 1).await,
        seat_id(&state, &game_id, 2).await,
    );
    accepted(
        send(
            &state,
            b,
            &game_id,
            M::InvitationAccepted { seat: bob_seat },
        )
        .await,
    )
    .await;

    // Swapping seats: the creator's, the ids staying with their seats.
    refused(
        send(
            &state,
            b,
            &game_id,
            M::SeatsSwapped {
                a: alice_seat,
                b: bob_seat,
            },
        )
        .await,
        403,
        Reason::NotGameCreator,
    )
    .await;
    refused(
        send(
            &state,
            a,
            &game_id,
            M::SeatsSwapped {
                a: alice_seat,
                b: 999,
            },
        )
        .await,
        400,
        Reason::UnknownSeat,
    )
    .await;
    let answer = accepted(
        send(
            &state,
            a,
            &game_id,
            M::SeatsSwapped {
                a: alice_seat,
                b: bob_seat,
            },
        )
        .await,
    )
    .await;
    assert_eq!(seat(&answer.game, bob_seat).number, 0);
    assert_eq!(seat(&answer.game, alice_seat).number, 1);

    // A seat is given up by the creator or by its own player, and by nobody else.
    refused(
        send(&state, m, &game_id, M::SeatWithdrawn { seat: bob_seat }).await,
        403,
        Reason::NotYourSeat,
    )
    .await;
    let answer =
        accepted(send(&state, b, &game_id, M::SeatWithdrawn { seat: bob_seat }).await).await;
    assert!(matches!(
        seat(&answer.game, bob_seat).state,
        SeatStateDto::Withdrawn
    ));
    let answer =
        accepted(send(&state, a, &game_id, M::SeatWithdrawn { seat: open_seat }).await).await;
    assert!(matches!(
        seat(&answer.game, open_seat).state,
        SeatStateDto::Withdrawn
    ));
    // The creator's withdrawal cancelled the open seat's pending invitation.
    let rows = persistence::get_invitations_for_game(&state.db, &game_id)
        .await
        .unwrap();
    assert!(
        rows.iter()
            .any(|row| row.seat_id.0 == open_seat && row.status == "cancelled")
    );

    // Alone with spent seats, the game cannot start.
    refused(
        send(&state, b, &game_id, M::Start).await,
        403,
        Reason::NotGameCreator,
    )
    .await;
    refused(
        send(&state, a, &game_id, M::Start).await,
        400,
        Reason::TooFewSeats,
    )
    .await;
}

/// **71-03's table of who may send what**, one row for each sender the table
/// excludes and each it allows: a refused message answers its status and reason
/// and changes nothing (the version and the log are as they were), and an
/// applied one records its sender as the log row's `actor_id`.
#[tokio::test]
async fn the_game_service_refuses_every_message_from_a_caller_its_table_does_not_allow() {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let alice = register_player(app(), "Alice").await;
    let bob = register_player(app(), "Bob").await;
    let carol = register_player(app(), "Carol").await;
    let dave = register_player(app(), "Dave").await;
    let fay = register_player(app(), "Fay").await;
    let named = |name: &str| SeatClaim::Named {
        display_name: name.to_string(),
    };
    let game_id = create(
        &state,
        &alice.session_token,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Bob", named("Bob")),
            human("Dave", named("Dave")),
            human("Fay", named("Fay")),
            human("Open seat", SeatClaim::Open),
            human(
                "Invited player",
                SeatClaim::Email {
                    email: "zed@example.com".to_string(),
                },
            ),
        ],
    )
    .await;
    let mut ids = Vec::new();
    for number in 0..6 {
        ids.push(seat_id(&state, &game_id, number).await);
    }
    let [
        alice_seat,
        bob_seat,
        dave_seat,
        fay_seat,
        open_seat,
        email_seat,
    ] = ids[..]
    else {
        panic!("six seats");
    };
    accepted(
        send(
            &state,
            &bob.session_token,
            &game_id,
            M::InvitationAccepted { seat: bob_seat },
        )
        .await,
    )
    .await;

    // Refusals first, each leaving the version and the log as they were.
    let refusals: Vec<(&str, &PlayerSessionDto, M, u16, Reason)> = vec![
        (
            "force-resign, a seat",
            &bob,
            M::ForceResign {
                seat: alice_seat as u8,
            },
            403,
            Reason::NotGameCreator,
        ),
        (
            "abort, a stranger",
            &carol,
            M::Abort,
            403,
            Reason::NotGameCreator,
        ),
        (
            "add a seat, a player",
            &bob,
            M::SeatAdded {
                seat: NewSeatDto::Open,
            },
            403,
            Reason::NotGameCreator,
        ),
        (
            "swap, a player",
            &bob,
            M::SeatsSwapped {
                a: alice_seat,
                b: bob_seat,
            },
            403,
            Reason::NotGameCreator,
        ),
        (
            "start, a stranger",
            &carol,
            M::Start,
            403,
            Reason::NotGameCreator,
        ),
        (
            "keep, a player",
            &bob,
            M::KeepRequested,
            403,
            Reason::NotGameCreator,
        ),
        (
            "withdraw, a stranger, another's seat",
            &carol,
            M::SeatWithdrawn { seat: bob_seat },
            403,
            Reason::NotYourSeat,
        ),
        (
            "withdraw, a player, another's seat",
            &bob,
            M::SeatWithdrawn { seat: dave_seat },
            403,
            Reason::NotYourSeat,
        ),
        (
            "hide, a player still claimed",
            &bob,
            M::Hide {
                seat: Some(bob_seat),
            },
            400,
            Reason::GameNotOver,
        ),
        (
            "hide, another's seat",
            &carol,
            M::Hide {
                seat: Some(bob_seat),
            },
            403,
            Reason::NotYourSeat,
        ),
        (
            "hide, no seat, not the creator",
            &carol,
            M::Hide { seat: None },
            403,
            Reason::NotGameCreator,
        ),
        (
            "accept, a seat with another addressee",
            &carol,
            M::InvitationAccepted { seat: dave_seat },
            403,
            Reason::NotYourInvitation,
        ),
        (
            "decline, a seat with another addressee",
            &carol,
            M::InvitationDeclined { seat: dave_seat },
            403,
            Reason::NotYourInvitation,
        ),
        (
            "accept, an Invited seat with no addressee",
            &carol,
            M::InvitationAccepted { seat: email_seat },
            403,
            Reason::NotYourInvitation,
        ),
        (
            "decline, an Invited seat with no addressee",
            &carol,
            M::InvitationDeclined { seat: email_seat },
            403,
            Reason::NotYourInvitation,
        ),
        (
            "decline, an open seat, a stranger",
            &carol,
            M::InvitationDeclined { seat: open_seat },
            403,
            Reason::NotYourInvitation,
        ),
        (
            "chat, anyone holding no seat",
            &carol,
            M::ChatPosted {
                body: "hi".to_string(),
            },
            403,
            Reason::NotSeated,
        ),
    ];
    for (what, caller, message, status, reason) in refusals {
        let (version, rows) = (
            version_of(&state, &game_id).await,
            log_rows(&state, &game_id).await.len(),
        );
        refused(
            send(&state, &caller.session_token, &game_id, message).await,
            status,
            reason,
        )
        .await;
        assert_eq!(version_of(&state, &game_id).await, version, "{what}");
        assert_eq!(log_rows(&state, &game_id).await.len(), rows, "{what}");
    }

    // The allowed senders, each recorded as the log row's `actor_id`.
    let allowed: Vec<(&str, &PlayerSessionDto, M, &str)> = vec![
        (
            "the addressee accepts",
            &dave,
            M::InvitationAccepted { seat: dave_seat },
            "invitation_accepted",
        ),
        (
            "the addressee declines",
            &fay,
            M::InvitationDeclined { seat: fay_seat },
            "invitation_declined",
        ),
        (
            "a stranger takes an open seat",
            &carol,
            M::InvitationAccepted { seat: open_seat },
            "invitation_accepted",
        ),
        (
            "the creator withdraws another's seat",
            &alice,
            M::SeatWithdrawn { seat: email_seat },
            "seat_withdrawn",
        ),
        (
            "a player gives up their own seat",
            &bob,
            M::SeatWithdrawn { seat: bob_seat },
            "seat_withdrawn",
        ),
        (
            "a player who withdrew hides the game",
            &bob,
            M::Hide {
                seat: Some(bob_seat),
            },
            "seat_hidden",
        ),
        (
            "a player who declined hides it",
            &fay,
            M::Hide {
                seat: Some(fay_seat),
            },
            "seat_hidden",
        ),
    ];
    for (what, caller, message, kind) in allowed {
        accepted(send(&state, &caller.session_token, &game_id, message).await).await;
        let rows = log_rows(&state, &game_id).await;
        let last = rows.last().expect("the change is logged");
        assert_eq!(last.0, kind, "{what}");
        assert_eq!(last.1.as_deref(), Some(caller.player_id.as_str()), "{what}");
    }

    // A creator with no seat: a hide is refused until the game is over, and
    // allowed once it is.
    let erin = register_player(app(), "Erin").await;
    let seatless = create(
        &state,
        &erin.session_token,
        vec![human("Bob", named("Bob")), human("Carol", named("Carol"))],
    )
    .await;
    let (version, rows) = (
        version_of(&state, &seatless).await,
        log_rows(&state, &seatless).await.len(),
    );
    refused(
        send(
            &state,
            &erin.session_token,
            &seatless,
            M::Hide { seat: None },
        )
        .await,
        400,
        Reason::GameNotOver,
    )
    .await;
    assert_eq!(version_of(&state, &seatless).await, version);
    assert_eq!(log_rows(&state, &seatless).await.len(), rows);
    force_end(build_router(state.clone()), &seatless).await;
    accepted(
        send(
            &state,
            &erin.session_token,
            &seatless,
            M::Hide { seat: None },
        )
        .await,
    )
    .await;
    let rows = log_rows(&state, &seatless).await;
    assert_eq!(rows.last().map(|row| row.0.as_str()), Some("seat_hidden"));
    assert_eq!(
        rows.last().and_then(|row| row.1.as_deref()),
        Some(erin.player_id.as_str())
    );

    // A player who has resigned from a game still running may hide it; one
    // still playing may not.
    let trio = create(
        &state,
        &alice.session_token,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Bob", named("Bob")),
            human("Carol", named("Carol")),
        ],
    )
    .await;
    let (trio_bob, trio_carol) = (
        seat_id(&state, &trio, 1).await,
        seat_id(&state, &trio, 2).await,
    );
    accepted(
        send(
            &state,
            &bob.session_token,
            &trio,
            M::InvitationAccepted { seat: trio_bob },
        )
        .await,
    )
    .await;
    accepted(
        send(
            &state,
            &carol.session_token,
            &trio,
            M::InvitationAccepted { seat: trio_carol },
        )
        .await,
    )
    .await;
    accepted(send(&state, &alice.session_token, &trio, M::Start).await).await;
    refused(
        send(
            &state,
            &carol.session_token,
            &trio,
            M::Hide {
                seat: Some(trio_carol),
            },
        )
        .await,
        400,
        Reason::GameNotOver,
    )
    .await;
    let bob_number = {
        let game = state.read_game(&trio).await.unwrap();
        game.seat(game_wire::SeatId(trio_bob)).unwrap().number
    };
    accepted(
        send(
            &state,
            &bob.session_token,
            &trio,
            M::Resign { seat: bob_number },
        )
        .await,
    )
    .await;
    assert_eq!(
        state.read_game(&trio).await.unwrap().status,
        api::GameStatus::Active,
        "the game is still running"
    );
    accepted(
        send(
            &state,
            &bob.session_token,
            &trio,
            M::Hide {
                seat: Some(trio_bob),
            },
        )
        .await,
    )
    .await;
}

#[tokio::test]
async fn a_second_start_and_a_keep_after_the_start_change_nothing_and_say_so() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, alice, bob) = game_under_way(&state).await;
    let version = version_of(&state, &game_id).await;
    let rows = log_rows(&state, &game_id).await.len();

    let again = accepted(send(&state, &alice, &game_id, M::Start).await).await;
    assert_eq!(again.reason, Some(InfoReason::GameAlreadyStarted));
    assert_eq!(again.game.version, version);
    let kept = accepted(send(&state, &alice, &game_id, M::KeepRequested).await).await;
    assert_eq!(kept.reason, Some(InfoReason::GameAlreadyStarted));
    assert_eq!(kept.game.version, version);
    assert_eq!(
        log_rows(&state, &game_id).await.len(),
        rows,
        "nothing logged"
    );

    // Not the creator's to ask.
    refused(
        send(&state, &bob, &game_id, M::KeepRequested).await,
        403,
        Reason::NotGameCreator,
    )
    .await;
    // And a keep on a waiting game is a change.
    let waiting = {
        let alice = register_player(build_router(state.clone()), "Cleo").await;
        (
            alices_open_game(&state, &alice.session_token).await,
            alice.session_token,
        )
    };
    let before = version_of(&state, &waiting.0).await;
    let answer = accepted(send(&state, &waiting.1, &waiting.0, M::KeepRequested).await).await;
    assert_eq!(answer.reason, None);
    assert_eq!(answer.game.version, before + 1);
}

#[tokio::test]
async fn an_abort_and_a_force_resignation_are_the_creators() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, alice, bob) = game_under_way(&state).await;

    refused(
        send(&state, &bob, &game_id, M::ForceResign { seat: 0 }).await,
        403,
        Reason::NotGameCreator,
    )
    .await;
    refused(
        send(&state, &bob, &game_id, M::Abort).await,
        403,
        Reason::NotGameCreator,
    )
    .await;
    // The creator's own seat cannot be force-resigned.
    refused(
        send(&state, &alice, &game_id, M::ForceResign { seat: 0 }).await,
        400,
        Reason::CreatorSeatProtected,
    )
    .await;
    let answer = accepted(send(&state, &alice, &game_id, M::ForceResign { seat: 1 }).await).await;
    assert_eq!(answer.game.status, api::GameStatus::Finished);

    // A finished game cannot be aborted, and a waiting one can be called off.
    refused(
        send(&state, &alice, &game_id, M::Abort).await,
        400,
        Reason::GameAlreadyEnded,
    )
    .await;
    let creator = register_player(build_router(state.clone()), "Dee").await;
    let waiting = alices_open_game(&state, &creator.session_token).await;
    let answer = accepted(send(&state, &creator.session_token, &waiting, M::CallOff).await).await;
    assert_eq!(answer.game.status, api::GameStatus::Aborted);
}

/// With `/start` and the keep's own route gone, a creator's `Start` or keep on an
/// aborted game reaches `apply` through `/messages`: it is a business refusal,
/// as an accept, a decline or a claim on one is, and only an `Active` or
/// `Finished` game answers `GameAlreadyStarted` (design authority, 2026-12-14).
#[tokio::test]
async fn a_start_and_a_keep_on_an_aborted_game_are_refused_as_aborted() {
    let state = create_test_state(&test_database_url()).await;
    let creator = register_player(build_router(state.clone()), "Edda").await;
    let token = &creator.session_token;
    let game_id = alices_open_game(&state, token).await;
    accepted(send(&state, token, &game_id, M::CallOff).await).await;
    let version = version_of(&state, &game_id).await;
    let rows = log_rows(&state, &game_id).await.len();

    for message in [M::Start, M::KeepRequested] {
        refused(
            send(&state, token, &game_id, message).await,
            400,
            Reason::GameAborted,
        )
        .await;
    }
    assert_eq!(version_of(&state, &game_id).await, version);
    assert_eq!(log_rows(&state, &game_id).await.len(), rows);
}

// ---- chat and hide ------------------------------------------------------------------

#[tokio::test]
async fn chat_is_for_the_seated_and_a_finished_game_is_hidden_by_its_own_players() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, alice, bob) = game_under_way(&state).await;
    let mallory = register_player(build_router(state.clone()), "Mallory").await;

    let answer = accepted(
        send(
            &state,
            &bob,
            &game_id,
            M::ChatPosted {
                body: "  gg  ".to_string(),
            },
        )
        .await,
    )
    .await;
    assert_eq!(answer.game.messages.len(), 1);
    assert!(
        matches!(&answer.game.messages[0].content, api::game::ChatContentDto::Posted { body, .. } if body == "gg")
    );
    refused(
        send(
            &state,
            &mallory.session_token,
            &game_id,
            M::ChatPosted {
                body: "hi".to_string(),
            },
        )
        .await,
        403,
        Reason::NotSeated,
    )
    .await;
    refused(
        send(
            &state,
            &bob,
            &game_id,
            M::ChatPosted {
                body: "   ".to_string(),
            },
        )
        .await,
        400,
        Reason::ChatEmpty,
    )
    .await;

    // Hiding: not while the seat is still in play, and only the seat's own.
    let (alice_seat, bob_seat) = (
        seat_id(&state, &game_id, 0).await,
        seat_id(&state, &game_id, 1).await,
    );
    refused(
        send(
            &state,
            &bob,
            &game_id,
            M::Hide {
                seat: Some(bob_seat),
            },
        )
        .await,
        400,
        Reason::GameNotOver,
    )
    .await;
    accepted(send(&state, &bob, &game_id, M::Resign { seat: 1 }).await).await;
    refused(
        send(
            &state,
            &alice,
            &game_id,
            M::Hide {
                seat: Some(bob_seat),
            },
        )
        .await,
        403,
        Reason::NotYourSeat,
    )
    .await;
    let before = version_of(&state, &game_id).await;
    let answer = accepted(
        send(
            &state,
            &bob,
            &game_id,
            M::Hide {
                seat: Some(bob_seat),
            },
        )
        .await,
    )
    .await;
    assert_eq!(answer.game.version, before, "a hide changes nobody's view");
    // The game has left Bob's list and is still in Alice's.
    let list = |token: String| {
        let state = state.clone();
        async move {
            let games: Vec<api::game::GameSummaryDto> = read_json(
                send_empty_auth(build_router(state), Method::GET, "/games", Some(&token)).await,
            )
            .await;
            games
        }
    };
    assert!(
        list(bob.clone())
            .await
            .iter()
            .all(|game| game.id != game_id)
    );
    assert!(
        list(alice.clone())
            .await
            .iter()
            .any(|game| game.id == game_id)
    );
    // Hiding a game one holds no seat in is the creator's, as every message
    // the creator alone may send is: a seated player who sends it without a
    // seat (R14 b) and a stranger are both told so, not that the game is not
    // theirs.
    for (who, caller) in [
        ("a seated non-creator", &bob),
        ("a stranger", &mallory.session_token),
    ] {
        let answer = send(&state, caller, &game_id, M::Hide { seat: None }).await;
        let error = refused(answer, 403, Reason::NotGameCreator).await;
        assert!(
            error.sentence().contains("creator"),
            "{who} is told whose it is: {}",
            error.sentence()
        );
    }
    let _ = alice_seat;
}

// ---- accepting and declining ----------------------------------------------------------

#[tokio::test]
async fn an_invitation_is_accepted_or_declined_by_its_addressee_and_an_open_seat_by_anyone() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let mallory = register_player(build_router(state.clone()), "Mallory").await;
    let game_id = create(
        &state,
        &alice.session_token,
        vec![
            human("Alice", SeatClaim::Creator),
            human(
                "Bob",
                SeatClaim::Named {
                    display_name: "Bob".to_string(),
                },
            ),
            human(
                "Carol",
                SeatClaim::Named {
                    display_name: "Carol".to_string(),
                },
            ),
            human("Open seat", SeatClaim::Open),
        ],
    )
    .await;
    let (bob_seat, carol_seat, open_seat) = (
        seat_id(&state, &game_id, 1).await,
        seat_id(&state, &game_id, 2).await,
        seat_id(&state, &game_id, 3).await,
    );
    let m = &mallory.session_token;

    // Somebody else's invitation is not theirs to answer.
    refused(
        send(
            &state,
            m,
            &game_id,
            M::InvitationAccepted { seat: bob_seat },
        )
        .await,
        403,
        Reason::NotYourInvitation,
    )
    .await;
    refused(
        send(
            &state,
            m,
            &game_id,
            M::InvitationDeclined { seat: bob_seat },
        )
        .await,
        403,
        Reason::NotYourInvitation,
    )
    .await;
    // Nobody declines an open seat: it has no addressee.
    refused(
        send(
            &state,
            m,
            &game_id,
            M::InvitationDeclined { seat: open_seat },
        )
        .await,
        403,
        Reason::NotYourInvitation,
    )
    .await;

    let answer = accepted(
        send(
            &state,
            &bob.session_token,
            &game_id,
            M::InvitationAccepted { seat: bob_seat },
        )
        .await,
    )
    .await;
    assert!(matches!(
        seat(&answer.game, bob_seat).state,
        SeatStateDto::Claimed
    ));
    assert_eq!(
        seat(&answer.game, bob_seat).player_id.as_deref(),
        Some(bob.player_id.as_str())
    );
    let answer = accepted(
        send(
            &state,
            &carol.session_token,
            &game_id,
            M::InvitationDeclined { seat: carol_seat },
        )
        .await,
    )
    .await;
    assert!(matches!(
        seat(&answer.game, carol_seat).state,
        SeatStateDto::Declined { address: None }
    ));
    // Any signed-in player takes an open seat, whoever else holds one.
    let answer = accepted(
        send(
            &state,
            m,
            &game_id,
            M::InvitationAccepted { seat: open_seat },
        )
        .await,
    )
    .await;
    assert_eq!(
        seat(&answer.game, open_seat).player_id.as_deref(),
        Some(mallory.player_id.as_str())
    );
    // A second taker is told it is gone.
    refused(
        send(
            &state,
            &carol.session_token,
            &game_id,
            M::InvitationAccepted { seat: open_seat },
        )
        .await,
        400,
        Reason::InvitationNotAvailable,
    )
    .await;

    // The rows record what was answered, and each answer is the answerer's in
    // the log.
    let rows = persistence::get_invitations_for_game(&state.db, &game_id)
        .await
        .unwrap();
    let status = |seat: u32| {
        rows.iter()
            .find(|row| row.seat_id.0 == seat)
            .map(|row| row.status.clone())
    };
    assert_eq!(status(bob_seat).as_deref(), Some("accepted"));
    assert_eq!(status(carol_seat).as_deref(), Some("rejected"));
    assert_eq!(status(open_seat).as_deref(), Some("accepted"));
    let log = log_rows(&state, &game_id).await;
    let accepted_by: Vec<_> = log
        .iter()
        .filter(|row| row.0 == "invitation_accepted")
        .map(|row| row.1.clone())
        .collect();
    assert_eq!(
        accepted_by,
        vec![Some(bob.player_id.clone()), Some(mallory.player_id.clone())]
    );
}

// ---- the emailed link ----------------------------------------------------------------

/// Alice's game with a seat for an address nobody has answered, and the link.
pub(super) async fn game_with_a_link(state: &AppState, alice: &str) -> (String, u32, String) {
    let game_id = create(
        state,
        alice,
        vec![
            human("Alice", SeatClaim::Creator),
            human(
                "carol@example.com",
                SeatClaim::Email {
                    email: "carol@example.com".to_string(),
                },
            ),
        ],
    )
    .await;
    let seat = seat_id(state, &game_id, 1).await;
    let link = invitation_of(state, &game_id, seat).await;
    (game_id, seat, link)
}

async fn taken(response: Answer) -> api::game::InvitationAcceptedDto {
    assert_eq!(response.status(), StatusCode::OK);
    read_json(response).await
}

async fn row_of(state: &AppState, invitation: &str) -> persistence::InvitationRecord {
    persistence::get_invitation_by_id(&state.db, invitation)
        .await
        .expect("the row loads")
        .expect("the row exists")
}

/// Alice starts `game_id`, a bot taking the place of the `spent` seat.
async fn start_with_a_bot(state: &AppState, alice: &str, game_id: &str) {
    accepted(
        send(
            state,
            alice,
            game_id,
            M::SeatAdded {
                seat: NewSeatDto::Bot {
                    player_id: greedy_account(state),
                },
            },
        )
        .await,
    )
    .await;
    accepted(send(state, alice, game_id, M::Start).await).await;
}

#[tokio::test]
async fn an_accept_by_link_gives_the_caller_the_seat_in_one_change() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let (game_id, seat_of_link, link) = game_with_a_link(&state, &alice.session_token).await;
    let before = version_of(&state, &game_id).await;
    let rows = log_rows(&state, &game_id).await.len();

    let answer = taken(accept_link(&state, Some(&carol.session_token), &link).await).await;
    assert_eq!(answer.seat, seat_of_link);
    assert_eq!(answer.game.id, game_id);
    assert_eq!(answer.game.version, before + 1);
    let held = seat(&answer.game, seat_of_link);
    assert_eq!(held.state, SeatStateDto::Claimed);
    assert_eq!(held.player_id.as_deref(), Some(carol.player_id.as_str()));
    let stored = state.read_game(&game_id).await.unwrap();
    assert_eq!(stored.seats()[1].display_name, "Carol");
    drop(stored);

    let log = log_rows(&state, &game_id).await;
    assert_eq!(log.len(), rows + 1);
    let (kind, actor, _) = log.last().expect("a row");
    assert_eq!(kind, "invitation_accepted");
    assert_eq!(actor.as_deref(), Some(carol.player_id.as_str()));
    let row = row_of(&state, &link).await;
    assert_eq!(row.status, "accepted");
    assert_eq!(
        row.invited_player_id.as_deref(),
        Some(carol.player_id.as_str())
    );
    assert!(row.responded_at.is_some());

    // The holder follows it again: the same answer, nothing changed.
    let again = taken(accept_link(&state, Some(&carol.session_token), &link).await).await;
    assert_eq!((again.seat, again.game.version), (seat_of_link, before + 1));
    assert_eq!(version_of(&state, &game_id).await, before + 1);
    assert_eq!(log_rows(&state, &game_id).await.len(), rows + 1);
}

#[tokio::test]
async fn a_decline_by_link_takes_no_account_and_names_nobody() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;

    let dave = register_player(build_router(state.clone()), "Dave").await;
    let expired = sqlx::query("update sessions set expires_at = 1 where player_id = ?1")
        .bind(&dave.player_id)
        .execute(&state.db)
        .await
        .unwrap();
    assert_eq!(expired.rows_affected(), 1);

    // With no token, a valid one, an expired one and a made-up one: the same
    // answer.
    for token in [
        None,
        Some(carol.session_token.as_str()),
        Some(dave.session_token.as_str()),
        Some("made-up"),
    ] {
        let (game_id, seat_of_link, link) = game_with_a_link(&state, &alice.session_token).await;
        let before = version_of(&state, &game_id).await;
        let rows = log_rows(&state, &game_id).await.len();

        let answer = decline_link(&state, token, &link).await;
        assert_eq!(answer.status(), StatusCode::NO_CONTENT, "{token:?}");
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(body.is_empty());

        assert_eq!(version_of(&state, &game_id).await, before + 1);
        let game = state.read_game(&game_id).await.unwrap();
        let held = game
            .seats()
            .iter()
            .find(|held| held.id.0 == seat_of_link)
            .unwrap();
        assert_eq!(held.state, SeatState::Declined);
        assert_eq!(held.player, None);
        assert_eq!(held.display_name, "carol@example.com", "it keeps its name");
        drop(game);
        let log = log_rows(&state, &game_id).await;
        assert_eq!(log.len(), rows + 1);
        let (kind, actor, payload) = log.last().expect("a row");
        assert_eq!(kind, "invitation_declined");
        assert_eq!(actor, &None, "{token:?}");
        assert!(!payload.contains(&carol.player_id) && !payload.contains("@"));
        assert!(!payload.contains(&dave.player_id));
        let row = row_of(&state, &link).await;
        assert_eq!(row.status, "rejected");
        assert_eq!(row.invited_player_id, None);
        assert!(row.responded_at.is_some());

        // Answered once.
        refused(
            decline_link(&state, token, &link).await,
            400,
            Reason::InvitationNotAvailable,
        )
        .await;
        assert_eq!(version_of(&state, &game_id).await, before + 1);
    }
}

/// The creator alone is shown the address a declined seat was invited at
/// (INV-6).
#[tokio::test]
async fn only_the_creator_sees_the_address_on_a_declined_seat() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let game_id = create(
        &state,
        &alice.session_token,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Open seat", SeatClaim::Open),
            human(
                "carol@example.com",
                SeatClaim::Email {
                    email: "carol@example.com".to_string(),
                },
            ),
        ],
    )
    .await;
    let open = seat_id(&state, &game_id, 1).await;
    let emailed = seat_id(&state, &game_id, 2).await;
    let link = invitation_of(&state, &game_id, emailed).await;
    accepted(
        send(
            &state,
            &bob.session_token,
            &game_id,
            M::InvitationAccepted { seat: open },
        )
        .await,
    )
    .await;
    assert_eq!(
        decline_link(&state, None, &link).await.status(),
        StatusCode::NO_CONTENT
    );

    for (token, address) in [
        (&alice.session_token, Some("carol@example.com".to_string())),
        (&bob.session_token, None),
    ] {
        let view: api::game::GameStateDto = read_json(
            send_empty_auth(
                build_router(state.clone()),
                Method::GET,
                &format!("/games/{game_id}"),
                Some(token),
            )
            .await,
        )
        .await;
        assert_eq!(
            seat(&view, emailed).state,
            SeatStateDto::Declined { address }
        );
    }
}

/// Refusals of accept and decline, in the order the design gives (71-04; INV-3).
#[tokio::test]
async fn an_answer_by_link_is_refused_in_the_order_the_design_gives() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let dave = register_player(build_router(state.clone()), "Dave").await;
    let (a, c, d) = (
        &alice.session_token,
        &carol.session_token,
        &dave.session_token,
    );
    let both = |link: String, status: u16, reason: Reason| {
        let (state, token) = (state.clone(), d.clone());
        async move {
            refused(
                accept_link(&state, Some(&token), &link).await,
                status,
                reason,
            )
            .await;
            refused(decline_link(&state, None, &link).await, status, reason).await;
        }
    };

    // No session, before anything else; and an id nobody holds.
    let (game_id, _, link) = game_with_a_link(&state, a).await;
    for invitation in [link.as_str(), "no-such-invitation"] {
        refused(
            accept_link(&state, None, invitation).await,
            401,
            Reason::SignInRequired,
        )
        .await;
    }
    refused(
        accept_link(&state, Some("made-up"), &link).await,
        401,
        Reason::SessionExpired,
    )
    .await;
    both(
        "no-such-invitation".to_string(),
        404,
        Reason::InvitationNotFound,
    )
    .await;

    // A named seat's invitation and an open seat's are no link's to answer, by
    // the named player either.
    let other_game = create(
        &state,
        a,
        vec![
            human("Alice", SeatClaim::Creator),
            human(
                "Carol",
                SeatClaim::Named {
                    display_name: "Carol".to_string(),
                },
            ),
            human("Open seat", SeatClaim::Open),
        ],
    )
    .await;
    for number in [1, 2] {
        let seat = seat_id(&state, &other_game, number).await;
        let link = invitation_of(&state, &other_game, seat).await;
        both(link.clone(), 400, Reason::InvitationNotAvailable).await;
    }
    let named = invitation_of(&state, &other_game, seat_id(&state, &other_game, 1).await).await;
    refused(
        accept_link(&state, Some(c), &named).await,
        400,
        Reason::InvitationNotAvailable,
    )
    .await;

    // Held by another; and a held seat is not declined, even by its holder.
    taken(accept_link(&state, Some(c), &link).await).await;
    let before = version_of(&state, &game_id).await;
    both(link.clone(), 400, Reason::InvitationNotAvailable).await;
    refused(
        decline_link(&state, Some(c), &link).await,
        400,
        Reason::InvitationNotAvailable,
    )
    .await;
    assert_eq!(version_of(&state, &game_id).await, before);

    // A spent seat.
    let (spent_game, spent_seat, spent_link) = game_with_a_link(&state, a).await;
    accepted(
        send(
            &state,
            a,
            &spent_game,
            M::SeatWithdrawn { seat: spent_seat },
        )
        .await,
    )
    .await;
    both(spent_link.clone(), 400, Reason::InvitationNotAvailable).await;

    // The game started: too late to answer, for a seat it dropped or kept, as
    // the preview says.
    start_with_a_bot(&state, a, &spent_game).await;
    both(spent_link, 400, Reason::GameNotWaiting).await;
    let (started, _, started_link) = game_with_a_link(&state, a).await;
    taken(accept_link(&state, Some(c), &started_link).await).await;
    accepted(send(&state, a, &started, M::Start).await).await;
    both(started_link, 400, Reason::GameNotWaiting).await;

    // An aborted game says so, whatever the seat.
    accepted(send(&state, a, &game_id, M::CallOff).await).await;
    both(link.clone(), 400, Reason::GameAborted).await;
    refused(
        accept_link(&state, Some(c), &link).await,
        400,
        Reason::GameAborted,
    )
    .await;
}

/// A seat whose addressee is an account (#439 is to name one) is theirs alone
/// (INV-4, INV-5).
#[tokio::test]
async fn an_addressed_seats_link_is_its_addressees_alone() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let dave = register_player(build_router(state.clone()), "Dave").await;
    let (game_id, seat_of_link, link) = game_with_a_link(&state, &alice.session_token).await;
    {
        let mut held = state.lock_game(&game_id).await.expect("the game");
        match &mut held.seats_mut()[1].state {
            SeatState::Invited { addressee, .. } => {
                *addressee = Some(PlayerId(carol.player_id.clone()));
            }
            other => panic!("an invited seat, not {other:?}"),
        }
    }
    let seen = |token: String| {
        let (state, link) = (state.clone(), link.clone());
        async move { read_json::<Preview>(preview(&state, Some(&token), &link).await).await }
    };
    assert_eq!(
        seen(carol.session_token.clone()).await,
        Preview::Yours {
            game_id: game_id.clone(),
            seat: seat_of_link
        }
    );
    assert_eq!(
        seen(dave.session_token.clone()).await,
        Preview::Spent {
            inviter: "Alice".to_string()
        }
    );
    refused(
        accept_link(&state, Some(&dave.session_token), &link).await,
        400,
        Reason::InvitationNotAvailable,
    )
    .await;
    refused(
        decline_link(&state, None, &link).await,
        400,
        Reason::InvitationNotAvailable,
    )
    .await;
    let answer = taken(accept_link(&state, Some(&carol.session_token), &link).await).await;
    assert_eq!(answer.seat, seat_of_link);
}

#[tokio::test]
async fn after_a_decline_by_link_the_start_drops_the_seat() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let (game_id, seat_of_link, link) = game_with_a_link(&state, &alice.session_token).await;
    assert_eq!(
        decline_link(&state, None, &link).await.status(),
        StatusCode::NO_CONTENT
    );
    start_with_a_bot(&state, &alice.session_token, &game_id).await;
    let game = state.read_game(&game_id).await.unwrap();
    assert_eq!(game.seats().len(), 2);
    assert!(game.seats().iter().all(|held| held.id.0 != seat_of_link));
}

#[tokio::test]
async fn a_get_never_answers_an_invitation() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let (game_id, _seat, link) = game_with_a_link(&state, &alice.session_token).await;
    let before = version_of(&state, &game_id).await;
    let rows = log_rows(&state, &game_id).await.len();

    // Followed signed in, as a browser does.
    let seen = preview(&state, Some(&carol.session_token), &link).await;
    assert_eq!(seen.status(), StatusCode::OK);
    let list = open_seats(&state, Some(&carol.session_token)).await;
    assert_eq!(list.status(), StatusCode::OK);
    // Neither answer takes a GET.
    for answer in ["accept", "decline"] {
        let got = send_empty_auth(
            build_router(state.clone()),
            Method::GET,
            &format!("/invitations/{link}/{answer}"),
            Some(&carol.session_token),
        )
        .await;
        assert_eq!(got.status(), StatusCode::METHOD_NOT_ALLOWED, "{answer}");
    }
    let game = state.read_game(&game_id).await.unwrap();
    assert!(matches!(
        game.seats()[1].state,
        SeatState::Invited {
            addressee: None,
            ..
        }
    ));
    drop(game);
    assert_eq!(version_of(&state, &game_id).await, before);
    assert_eq!(log_rows(&state, &game_id).await.len(), rows);
}

// ---- the preview ----------------------------------------------------------------------

#[tokio::test]
async fn the_preview_says_what_the_link_is_for_the_visitor() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let dave = register_player(build_router(state.clone()), "Dave").await;
    let (game_id, seat_of_link, link) = game_with_a_link(&state, &alice.session_token).await;
    let read = |response: Answer| async move {
        assert_eq!(response.status(), StatusCode::OK);
        read_json::<Preview>(response).await
    };

    // Unknown: 404, signed in or not.
    refused(
        preview(&state, None, "no-such-invitation").await,
        404,
        Reason::InvitationNotFound,
    )
    .await;

    // Open to anybody who follows it, signed in or not.
    for token in [None, Some(carol.session_token.as_str())] {
        assert_eq!(
            read(preview(&state, token, &link).await).await,
            Preview::Open {
                inviter: "Alice".to_string(),
                invited_email: Some("carol@example.com".to_string()),
                game_id: game_id.clone(),
                variant: "official".to_string(),
                seats_filled: 1,
                seats_total: 2,
            }
        );
    }

    // An open seat's preview names no address.
    let open_game = alices_open_game(&state, &alice.session_token).await;
    let open_link = invitation_of(&state, &open_game, seat_id(&state, &open_game, 1).await).await;
    assert!(matches!(
        read(preview(&state, None, &open_link).await).await,
        Preview::Open {
            invited_email: None,
            ..
        }
    ));

    // Once Carol has accepted it, it is hers, and spent for everybody else.
    taken(accept_link(&state, Some(&carol.session_token), &link).await).await;
    assert_eq!(
        read(preview(&state, Some(&carol.session_token), &link).await).await,
        Preview::Yours {
            game_id: game_id.clone(),
            seat: seat_of_link
        }
    );
    let spent = preview(&state, Some(&dave.session_token), &link).await;
    assert_eq!(spent.status(), StatusCode::OK);
    let body = String::from_utf8(
        axum::body::to_bytes(spent.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Preview>(&body).unwrap(),
        Preview::Spent {
            inviter: "Alice".to_string()
        }
    );
    // Never who took it, nor the address it was sent to (INV-8).
    assert!(!body.contains("Carol") && !body.contains(&carol.player_id));
    assert!(!body.contains("@"));
    assert_eq!(
        read(preview(&state, None, &link).await).await,
        Preview::Spent {
            inviter: "Alice".to_string()
        }
    );

    // The game aborted, or started, to whoever holds no seat by the link.
    accepted(send(&state, &alice.session_token, &game_id, M::CallOff).await).await;
    assert_eq!(
        read(preview(&state, Some(&dave.session_token), &link).await).await,
        Preview::Aborted {
            inviter: "Alice".to_string()
        }
    );
    let (started, started_seat, started_link) =
        game_with_a_link(&state, &alice.session_token).await;
    accepted(
        send(
            &state,
            &alice.session_token,
            &started,
            M::SeatWithdrawn { seat: started_seat },
        )
        .await,
    )
    .await;
    accepted(
        send(
            &state,
            &alice.session_token,
            &started,
            M::SeatAdded {
                seat: NewSeatDto::Bot {
                    player_id: greedy_account(&state),
                },
            },
        )
        .await,
    )
    .await;
    accepted(send(&state, &alice.session_token, &started, M::Start).await).await;
    assert_eq!(
        read(preview(&state, None, &started_link).await).await,
        Preview::Started {
            inviter: "Alice".to_string()
        }
    );
}

/// The seat's holder is told it is theirs in every status of the game;
/// anybody else is told what the game has come to.
#[tokio::test]
async fn the_preview_says_yours_to_the_holder_whatever_the_games_status() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let dave = register_player(build_router(state.clone()), "Dave").await;
    let a = &alice.session_token;

    for status in ["waiting", "active", "finished", "aborted"] {
        let (game_id, seat_of_link, link) = game_with_a_link(&state, a).await;
        taken(accept_link(&state, Some(&carol.session_token), &link).await).await;
        match status {
            "waiting" => {}
            "active" => {
                accepted(send(&state, a, &game_id, M::Start).await).await;
            }
            "finished" => {
                accepted(send(&state, a, &game_id, M::Start).await).await;
                accepted(send(&state, a, &game_id, M::Resign { seat: 0 }).await).await;
            }
            _ => {
                accepted(send(&state, a, &game_id, M::CallOff).await).await;
            }
        }
        let inviter = "Alice".to_string();
        let others = match status {
            "waiting" => Preview::Spent { inviter },
            "aborted" => Preview::Aborted { inviter },
            _ => Preview::Started { inviter },
        };
        let yours = Preview::Yours {
            game_id,
            seat: seat_of_link,
        };
        for (who, token, expected) in [
            ("the holder", Some(carol.session_token.as_str()), &yours),
            (
                "another account",
                Some(dave.session_token.as_str()),
                &others,
            ),
            ("no session", None, &others),
        ] {
            let response = preview(&state, token, &link).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                &read_json::<Preview>(response).await,
                expected,
                "{who}, {status}"
            );
        }
    }
}

/// An invitation still waiting on its addressee opens as theirs only while the
/// game is waiting: after an abort they are told of it, as anybody is.
#[tokio::test]
async fn the_preview_tells_an_addressee_that_the_game_was_aborted() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let game_id = create(
        &state,
        &alice.session_token,
        vec![
            human("Alice", SeatClaim::Creator),
            human(
                "Bob",
                SeatClaim::Named {
                    display_name: "Bob".to_string(),
                },
            ),
        ],
    )
    .await;
    let seat = seat_id(&state, &game_id, 1).await;
    let invitation = invitation_of(&state, &game_id, seat).await;
    let response = preview(&state, Some(&bob.session_token), &invitation).await;
    assert_eq!(
        read_json::<Preview>(response).await,
        Preview::Yours {
            game_id: game_id.clone(),
            seat
        }
    );
    accepted(send(&state, &alice.session_token, &game_id, M::CallOff).await).await;
    let response = preview(&state, Some(&bob.session_token), &invitation).await;
    assert_eq!(
        read_json::<Preview>(response).await,
        Preview::Aborted {
            inviter: "Alice".to_string()
        }
    );
}

/// 71-04, *An invitation to an aborted game says the game was aborted*: so do
/// the page and both answers of an emailed link, unanswered at the abort or
/// declined before it, to a visitor signed in or not.
#[tokio::test]
async fn an_emailed_link_to_an_aborted_game_says_so_on_its_page_and_to_both_answers() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let (a, c) = (&alice.session_token, Some(carol.session_token.as_str()));

    for declined_first in [false, true] {
        let (game_id, _, link) = game_with_a_link(&state, a).await;
        if declined_first {
            let declined = decline_link(&state, None, &link).await;
            assert_eq!(declined.status(), StatusCode::NO_CONTENT);
        }
        accepted(send(&state, a, &game_id, M::CallOff).await).await;

        for visitor in [None, c] {
            assert_eq!(
                read_json::<Preview>(preview(&state, visitor, &link).await).await,
                Preview::Aborted {
                    inviter: "Alice".to_string()
                },
                "declined first: {declined_first}"
            );
        }
        let answers = [
            accept_link(&state, c, &link).await,
            decline_link(&state, None, &link).await,
        ];
        for answer in answers {
            refused(answer, 400, Reason::GameAborted).await;
        }
    }
}

/// Once the seat is withdrawn, by its player or by the creator, the account
/// that accepted by its link is answered as anybody else is (INV-8).
#[tokio::test]
async fn a_link_whose_accepted_seat_was_withdrawn_answers_that_account_as_anybody() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let (a, c) = (&alice.session_token, &carol.session_token);

    for (who, by) in [("her own withdrawal", c), ("the creator's", a)] {
        for status in ["waiting", "active", "aborted"] {
            let (game_id, seat, link) = game_with_a_link(&state, a).await;
            taken(accept_link(&state, Some(c), &link).await).await;
            accepted(send(&state, by, &game_id, M::SeatWithdrawn { seat }).await).await;
            match status {
                "waiting" => {}
                "active" => start_with_a_bot(&state, a, &game_id).await,
                _ => {
                    accepted(send(&state, a, &game_id, M::CallOff).await).await;
                }
            }
            let inviter = "Alice".to_string();
            let expected = match status {
                "waiting" => Preview::Spent { inviter },
                "active" => Preview::Started { inviter },
                _ => Preview::Aborted { inviter },
            };
            for token in [Some(c.as_str()), None] {
                let response = preview(&state, token, &link).await;
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    read_json::<Preview>(response).await,
                    expected,
                    "{who}, {status}"
                );
            }
        }
    }
}

/// A seat that departed is still its player's, so the link opens the game for
/// the account that accepted (INV-8), in play and once it is finished.
#[tokio::test]
async fn a_link_opens_the_game_for_the_account_that_accepted_and_then_left_it() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let (a, c) = (&alice.session_token, &carol.session_token);
    let (game_id, seat, link) = game_with_a_link(&state, a).await;
    taken(accept_link(&state, Some(c), &link).await).await;
    // With a bot in the game, Carol's leaving does not end it.
    start_with_a_bot(&state, a, &game_id).await;
    let number = state
        .read_game(&game_id)
        .await
        .unwrap()
        .seat(SeatId(seat))
        .unwrap()
        .number;
    accepted(send(&state, a, &game_id, M::ForceResign { seat: number }).await).await;

    let yours = Preview::Yours {
        game_id: game_id.clone(),
        seat,
    };
    let game = state.read_game(&game_id).await.unwrap();
    assert_eq!(game.status, api::GameStatus::Active);
    assert!(game.seat(SeatId(seat)).unwrap().has_left());
    drop(game);
    let response = preview(&state, Some(c), &link).await;
    assert_eq!(read_json::<Preview>(response).await, yours);
    let response = preview(&state, None, &link).await;
    assert_eq!(
        read_json::<Preview>(response).await,
        Preview::Started {
            inviter: "Alice".to_string()
        }
    );

    // Alice's leaving ends the game, and the link still opens it for Carol.
    let number = {
        let game = state.read_game(&game_id).await.unwrap();
        game.seats()
            .iter()
            .find(|seat| seat.holder() == Some(alice.player_id.as_str()))
            .unwrap()
            .number
    };
    accepted(send(&state, a, &game_id, M::Resign { seat: number }).await).await;
    let game = state.read_game(&game_id).await.unwrap();
    assert_eq!(game.status, api::GameStatus::Finished);
    drop(game);
    let response = preview(&state, Some(c), &link).await;
    assert_eq!(read_json::<Preview>(response).await, yours);
}

// ---- the open seats ------------------------------------------------------------------

#[tokio::test]
async fn the_open_seats_are_the_open_invitations_of_waiting_games_and_nothing_more() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let mallory = register_player(build_router(state.clone()), "Mallory").await;
    let listed = |token: String| {
        let state = state.clone();
        async move {
            let response = open_seats(&state, Some(&token)).await;
            assert_eq!(response.status(), StatusCode::OK);
            read_json::<Vec<OpenSeatDto>>(response).await
        }
    };

    refused(open_seats(&state, None).await, 401, Reason::SignInRequired).await;
    assert!(listed(mallory.session_token.clone()).await.is_empty());

    // A game with an open seat, a seat by name and a seat by email.
    let game_id = create(
        &state,
        &alice.session_token,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Open seat", SeatClaim::Open),
            human(
                "Bob",
                SeatClaim::Named {
                    display_name: "Bob".to_string(),
                },
            ),
            human(
                "carol@example.com",
                SeatClaim::Email {
                    email: "carol@example.com".to_string(),
                },
            ),
        ],
    )
    .await;
    let open_seat = seat_id(&state, &game_id, 1).await;
    let seats = listed(mallory.session_token.clone()).await;
    assert_eq!(seats.len(), 1, "only the open seat");
    let one = &seats[0];
    assert_eq!(
        (one.game_id.as_str(), one.seat),
        (game_id.as_str(), open_seat)
    );
    assert_eq!(one.creator.id, alice.player_id);
    assert_eq!(one.creator.display_name, "Alice");
    assert_eq!(one.variant, "official");
    assert_eq!((one.seats_filled, one.seats_total), (1, 4));
    assert!(one.created_at > 0);
    // Nothing of the invitation: no link, no address, nobody's name but the creator's.
    let body = serde_json::to_string(&seats).unwrap();
    let link = invitation_of(&state, &game_id, open_seat).await;
    assert!(!body.contains(&link) && !body.contains("carol@") && !body.contains(&bob.player_id));
    // The caller's own game is listed too, and a seated player may take a seat.
    assert_eq!(listed(alice.session_token.clone()).await.len(), 1);

    // Taken, the seat leaves the list.
    accepted(
        send(
            &state,
            &mallory.session_token,
            &game_id,
            M::InvitationAccepted { seat: open_seat },
        )
        .await,
    )
    .await;
    assert!(listed(bob.session_token.clone()).await.is_empty());

    // A second open seat leaves it once withdrawn, and one leaves it with the
    // game's start.
    accepted(
        send(
            &state,
            &alice.session_token,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::Open,
            },
        )
        .await,
    )
    .await;
    assert_eq!(listed(bob.session_token.clone()).await.len(), 1);
    let second = seat_id(&state, &game_id, 4).await;
    accepted(
        send(
            &state,
            &alice.session_token,
            &game_id,
            M::SeatWithdrawn { seat: second },
        )
        .await,
    )
    .await;
    assert!(listed(bob.session_token.clone()).await.is_empty());

    let other = alices_open_game(&state, &alice.session_token).await;
    assert_eq!(listed(bob.session_token.clone()).await.len(), 1);
    accepted(send(&state, &alice.session_token, &other, M::CallOff).await).await;
    assert!(listed(bob.session_token.clone()).await.is_empty());
}

// ---- a failed save ----------------------------------------------------------------------

#[tokio::test]
async fn a_save_that_fails_answers_503_with_retry_after_and_changes_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, alice, _bob) = game_under_way(&state).await;
    let version = version_of(&state, &game_id).await;
    fail_next_saves(&state, [broken()]);

    let response = send(&state, &alice, &game_id, M::Pass { seat: 0 }).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().contains_key("retry-after"));
    assert_eq!(version_of(&state, &game_id).await, version);
    // The same message is accepted once the database is back.
    accepted(send(&state, &alice, &game_id, M::Pass { seat: 0 }).await).await;
}

#[tokio::test]
async fn a_message_to_a_game_that_does_not_exist_is_a_404() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    refused(
        send(
            &state,
            &alice.session_token,
            "no-such-game",
            M::Pass { seat: 0 },
        )
        .await,
        404,
        Reason::GameNotFound,
    )
    .await;
    // Signed out, the route is 401 before it looks for the game.
    let signed_out = send_json_auth(
        build_router(state.clone()),
        Method::POST,
        "/games/no-such-game/messages",
        None,
        &M::Pass { seat: 0 },
    )
    .await;
    refused(signed_out, 401, Reason::SignInRequired).await;
}

#[tokio::test]
async fn the_game_and_the_caller_are_checked_before_a_name_is_looked_up() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let game_id = alices_open_game(&state, &alice.session_token).await;
    let by_unknown_name = || M::SeatAdded {
        seat: NewSeatDto::ByName {
            display_name: "Nobody".to_string(),
        },
    };
    // R14 a: a stranger is told the seat is the creator's, not that the name
    // is unknown, which would tell him which names exist.
    refused(
        send(&state, &bob.session_token, &game_id, by_unknown_name()).await,
        403,
        Reason::NotGameCreator,
    )
    .await;
    // And the game comes first of all.
    refused(
        send(
            &state,
            &bob.session_token,
            "no-such-game",
            by_unknown_name(),
        )
        .await,
        404,
        Reason::GameNotFound,
    )
    .await;
}

// ---- GAME-12: who may chat --------------------------------------------------------

#[tokio::test]
async fn a_creator_without_a_seat_and_an_invited_addressee_can_chat_and_a_decliner_cannot() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let mallory = register_player(build_router(state.clone()), "Mallory").await;
    // Alice creates the game and takes no seat: two seats, each invited by name.
    let game_id = create(
        &state,
        &alice.session_token,
        vec![
            human(
                "Bob",
                SeatClaim::Named {
                    display_name: "Bob".to_string(),
                },
            ),
            human(
                "Carol",
                SeatClaim::Named {
                    display_name: "Carol".to_string(),
                },
            ),
        ],
    )
    .await;
    let chat = |body: &str| M::ChatPosted {
        body: body.to_string(),
    };

    accepted(
        send(
            &state,
            &alice.session_token,
            &game_id,
            chat("from the creator"),
        )
        .await,
    )
    .await;
    let answer = accepted(send(&state, &bob.session_token, &game_id, chat("from Bob")).await).await;
    assert_eq!(answer.game.messages.len(), 2, "both messages are kept");
    refused(
        send(&state, &mallory.session_token, &game_id, chat("hi")).await,
        403,
        Reason::NotSeated,
    )
    .await;

    // Carol, invited and not yet answered, reads what was said.
    let carol_view: api::game::GameStateDto = read_json(
        send_empty_auth(
            build_router(state.clone()),
            Method::GET,
            &format!("/games/{game_id}"),
            Some(&carol.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(carol_view.messages.len(), 2);

    // Bob declines and is no longer one of the game's people.
    let bob_seat = seat_id(&state, &game_id, 0).await;
    accepted(
        send(
            &state,
            &bob.session_token,
            &game_id,
            M::InvitationDeclined { seat: bob_seat },
        )
        .await,
    )
    .await;
    refused(
        send(&state, &bob.session_token, &game_id, chat("still here")).await,
        403,
        Reason::NotSeated,
    )
    .await;
}

// ---- saves at the same moment ------------------------------------------------------

/// Saves of different games at once all succeed: each takes the write lock
/// before it reads (`BEGIN IMMEDIATE`), so none is refused with
/// `SQLITE_BUSY_SNAPSHOT` because another committed in between.
#[tokio::test]
async fn saves_of_different_games_at_the_same_moment_all_succeed() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let mut sessions = Vec::new();
    for _ in 0..12 {
        let game_id = alices_open_game(&state, &alice.session_token).await;
        let held = state.read_game(&game_id).await.expect("the game exists");
        sessions.push((*held).clone());
    }
    let saves: Vec<_> = sessions
        .into_iter()
        .map(|session| {
            let pool = state.db.clone();
            tokio::spawn(async move { persistence::save_game_logged(&pool, &session, &[]).await })
        })
        .collect();
    for save in saves {
        save.await
            .expect("the task ran")
            .expect("the save succeeds");
    }
}

// ---- RET-3's activity ------------------------------------------------------------------

async fn activity_of(state: &AppState, game_id: &str) -> i64 {
    sqlx::query_scalar("select last_activity_at from games where id = ?1")
        .bind(game_id)
        .fetch_one(&state.db)
        .await
        .expect("the game's row")
}

/// Puts a game's `last_activity_at` back to 0, so what the next change does to
/// it is read from the row.
async fn forget_activity(state: &AppState, game_id: &str) {
    sqlx::query("update games set last_activity_at = 0 where id = ?1")
        .bind(game_id)
        .execute(&state.db)
        .await
        .expect("the column is set");
}

/// RET-3's countdown reads `games.last_activity_at`, which the save writes with
/// the snapshot: a seat added, withdrawn, reordered, accepted or declined, by
/// message or by link, and a keep on a waiting game, each set it (71-test-wp-a, RET-3).
#[tokio::test]
async fn a_seat_change_and_a_keep_on_a_waiting_game_set_the_last_activity() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let dan = register_player(build_router(state.clone()), "Dan").await;
    let eve = register_player(build_router(state.clone()), "Eve").await;
    let (a, b, d, e) = (
        &alice.session_token,
        &bob.session_token,
        &dan.session_token,
        &eve.session_token,
    );
    let named = |name: &str| {
        human(
            name,
            SeatClaim::Named {
                display_name: name.to_string(),
            },
        )
    };
    let game_id = create(
        &state,
        a,
        vec![
            human("Alice", SeatClaim::Creator),
            named("Bob"),
            named("Dan"),
            human("Open seat", SeatClaim::Open),
            human(
                "carol@example.com",
                SeatClaim::Email {
                    email: "carol@example.com".to_string(),
                },
            ),
            human(
                "frank@example.com",
                SeatClaim::Email {
                    email: "frank@example.com".to_string(),
                },
            ),
        ],
    )
    .await;
    let created_at: i64 = sqlx::query_scalar("select created_at from games where id = ?1")
        .bind(&game_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(
        activity_of(&state, &game_id).await,
        created_at,
        "a new game's last activity is its creation"
    );
    // The creation is long ago, so a save that wrote it (or it plus a second)
    // as the activity could not pass for the time of the change.
    sqlx::query("update games set created_at = created_at - 100000 where id = ?1")
        .bind(&game_id)
        .execute(&state.db)
        .await
        .unwrap();
    let seat = |n| seat_id(&state, &game_id, n);
    let (alice_seat, bob_seat, dan_seat, open_seat, link_seat, declined_seat) = (
        seat(0).await,
        seat(1).await,
        seat(2).await,
        seat(3).await,
        seat(4).await,
        seat(5).await,
    );
    let link = invitation_of(&state, &game_id, link_seat).await;
    let declined_link = invitation_of(&state, &game_id, declined_seat).await;

    // Each change is made with the column put back to 0, and sets it.
    for (name, token, message) in [
        (
            "accepted",
            b,
            Some(M::InvitationAccepted { seat: bob_seat }),
        ),
        (
            "declined",
            d,
            Some(M::InvitationDeclined { seat: dan_seat }),
        ),
        (
            "added",
            a,
            Some(M::SeatAdded {
                seat: NewSeatDto::Open,
            }),
        ),
        (
            "reordered",
            a,
            Some(M::SeatsSwapped {
                a: alice_seat,
                b: bob_seat,
            }),
        ),
        ("withdrawn", a, Some(M::SeatWithdrawn { seat: open_seat })),
        ("kept", a, Some(M::KeepRequested)),
        ("accepted by link", e, None),
        ("declined by link", e, None),
    ] {
        forget_activity(&state, &game_id).await;
        let before = now_unix_seconds();
        let answer = match message {
            Some(message) => send(&state, token, &game_id, message).await,
            None if name == "accepted by link" => accept_link(&state, Some(token), &link).await,
            None => decline_link(&state, None, &declined_link).await,
        };
        assert!(answer.status().is_success(), "{name}");
        assert!(
            activity_of(&state, &game_id).await >= before,
            "{name} sets last_activity_at to the time of the change"
        );
    }
}

/// And none of these does: a chat, a hide, a reminder, a refused message and a
/// keep after the start. (A rename saves no game: it writes the player's row
/// only, so there is no game for it to touch.)
#[tokio::test]
async fn a_chat_a_hide_a_reminder_and_a_late_keep_leave_the_last_activity_alone() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, alice, bob) = game_under_way(&state).await;
    let alice_seat = seat_id(&state, &game_id, 0).await;
    let bob_seat = seat_id(&state, &game_id, 1).await;
    let fixed = |state: &AppState| {
        let state = state.clone();
        let game_id = game_id.clone();
        async move {
            let at = activity_of(&state, &game_id).await;
            assert_eq!(at, 0, "last_activity_at was put back to 0 and stayed there");
        }
    };

    // A chat, on a game in which it is allowed.
    forget_activity(&state, &game_id).await;
    accepted(
        send(
            &state,
            &bob,
            &game_id,
            M::ChatPosted {
                body: "hello".to_string(),
            },
        )
        .await,
    )
    .await;
    fixed(&state).await;

    // A keep after the start changes nothing.
    accepted(send(&state, &alice, &game_id, M::KeepRequested).await).await;
    fixed(&state).await;

    // A refused message saves nothing.
    refused(
        send(
            &state,
            &bob,
            &game_id,
            M::SeatWithdrawn { seat: alice_seat },
        )
        .await,
        403,
        Reason::NotYourSeat,
    )
    .await;
    fixed(&state).await;

    // A reminder: logged, saved, and not activity.
    {
        let mut game = state.lock_game(&game_id).await.expect("the game");
        game.turn_started_at = now_unix_seconds() + 1_000 - game.move_time_limit_seconds as i64;
    }
    assert_eq!(send_move_time_reminders(&state).await, 0);
    assert!(
        log_rows(&state, &game_id)
            .await
            .iter()
            .any(|row| row.0 == "reminder_sent"),
        "the reminder was recorded"
    );
    fixed(&state).await;

    // A hide, once the game is over; a resignation that ends it comes first.
    accepted(send(&state, &bob, &game_id, M::Resign { seat: 1 }).await).await;
    forget_activity(&state, &game_id).await;
    accepted(
        send(
            &state,
            &bob,
            &game_id,
            M::Hide {
                seat: Some(bob_seat),
            },
        )
        .await,
    )
    .await;
    fixed(&state).await;
}

/// A move is not RET-3's activity either: the retention countdown is for a game
/// that has not started.
#[tokio::test]
async fn a_move_and_a_resignation_leave_the_last_activity_alone() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, alice, _bob) = game_under_way(&state).await;
    forget_activity(&state, &game_id).await;
    accepted(send(&state, &alice, &game_id, M::Pass { seat: 0 }).await).await;
    assert_eq!(activity_of(&state, &game_id).await, 0);
}
