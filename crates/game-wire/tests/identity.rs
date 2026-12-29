//! The interface layer's identity (71-05, *DTOs are invisible*): for any
//! view, `game_from_dto(&game_to_dto(&view)) == Ok(view)`, and the same for
//! the message and the frame, through JSON as a client receives them.

use api::game::{GameMessageDto, GameStateDto, ServerMessageDto};
use game_wire::*;
use proptest::prelude::*;
use rules_shared::{
    BoardCell, BoardState, Direction, FilledCell, Letter, MAX_ALPHABET_SIZE, MoveCandidate,
    Position, Rack, Tile, TilePlacement, VariantRules,
};

fn editions() -> Vec<&'static str> {
    VariantRules::EDITION_NAMES
        .iter()
        .chain(VariantRules::RETIRED_EDITION_NAMES)
        .copied()
        .collect()
}

fn letter_in(rules: &VariantRules) -> impl Strategy<Value = Letter> + use<> {
    (0..rules.alphabet.len() as u8).prop_map(Letter)
}

/// A tile as it sits on a rack: a blank stands for nothing yet.
fn rack_tile_in(rules: &VariantRules) -> impl Strategy<Value = Tile> + use<> {
    prop_oneof![
        letter_in(rules).prop_map(Tile::Letter),
        Just(Tile::Blank { acting_as: None }),
    ]
}

fn rack() -> impl Strategy<Value = Rack> {
    (proptest::collection::vec(0u8..4, MAX_ALPHABET_SIZE), 0u8..3).prop_map(|(counts, blanks)| {
        let mut rack = Rack::default();
        rack.counts.copy_from_slice(&counts);
        rack.blanks = blanks;
        rack
    })
}

fn player() -> impl Strategy<Value = PlayerId> {
    "[a-z0-9-]{1,12}".prop_map(PlayerId)
}

/// Any rating a float can hold. Exact through JSON only with serde_json's
/// `float_roundtrip`, which this test turns on: without it the parser can
/// land one unit in the last place away from a 17-digit float.
fn rating() -> impl Strategy<Value = f64> {
    proptest::num::f64::NORMAL | proptest::num::f64::SUBNORMAL | proptest::num::f64::ZERO
}

fn seat_state() -> impl Strategy<Value = SeatState> {
    let invitation = prop_oneof![
        player().prop_map(|addressee| Invitation::ByName { addressee }),
        (
            proptest::option::of(player()),
            proptest::option::of("[a-z]{1,8}@example\\.org")
        )
            .prop_map(|(addressee, address)| Invitation::Email { addressee, address }),
        Just(Invitation::Open)
    ];
    let seat_rack = prop_oneof![
        rack().prop_map(SeatRack::Visible),
        (0u8..8).prop_map(SeatRack::Hidden)
    ];
    let departure = prop_oneof![
        Just(Departure::Resigned),
        Just(Departure::ForceResigned),
        Just(Departure::TimedOut)
    ];
    prop_oneof![
        invitation.prop_map(SeatState::Invited),
        Just(SeatState::Claimed),
        proptest::option::of("[a-z]{1,8}@example\\.org")
            .prop_map(|address| SeatState::Declined { address }),
        Just(SeatState::Withdrawn),
        (seat_rack, -200i32..900).prop_map(|(rack, score)| SeatState::Playing { rack, score }),
        (-200i32..900, departure).prop_map(|(score, how)| SeatState::Departed { score, how }),
    ]
}

fn seat() -> impl Strategy<Value = SeatView> {
    (
        1u32..20,
        0u8..4,
        proptest::option::of(player()),
        seat_state(),
    )
        .prop_map(|(id, number, player, state)| SeatView {
            id: SeatId(id),
            number,
            player,
            state,
        })
}

fn board(rules: &VariantRules) -> impl Strategy<Value = BoardState> + use<> {
    let empty = BoardState::new(rules);
    proptest::collection::vec((0usize..225, letter_in(rules), any::<bool>()), 0..40).prop_map(
        move |filled| {
            let mut board = empty;
            for (index, letter, is_blank) in filled {
                let position = Position::new((index % 15) as u8, (index / 15) as u8);
                board.set(position, BoardCell::Filled(FilledCell { letter, is_blank }));
            }
            board
        },
    )
}

fn move_record() -> impl Strategy<Value = MoveRecord> {
    let kind = prop_oneof![
        Just(MoveKind::Place),
        Just(MoveKind::Pass),
        Just(MoveKind::Exchange),
        Just(MoveKind::Resign),
        Just(MoveKind::ForceResign),
        Just(MoveKind::Timeout),
        Just(MoveKind::RackAdjustment),
    ];
    (
        0i64..200,
        0u8..4,
        kind,
        proptest::option::of("[A-Z]{2,7}"),
        -100i32..200,
        proptest::collection::vec((0u8..15, 0u8..15), 0..7),
        proptest::option::of(any::<u64>()),
    )
        .prop_map(
            |(number, seat, kind, main_word, score_delta, positions, elapsed_us)| MoveRecord {
                number,
                seat,
                kind,
                main_word,
                score_delta,
                positions: positions
                    .into_iter()
                    .map(|(x, y)| Position::new(x, y))
                    .collect(),
                elapsed_us,
            },
        )
}

fn chat_content() -> impl Strategy<Value = ChatContent> {
    prop_oneof![
        (player(), ".{0,40}").prop_map(|(player, body)| ChatContent::Posted { player, body }),
        proptest::sample::select(editions()).prop_map(|edition| ChatContent::EditionChanged {
            variant: edition.to_string(),
        }),
        any::<u64>().prop_map(
            |move_time_limit_seconds| ChatContent::MoveTimeLimitChanged {
                move_time_limit_seconds,
            }
        ),
        Just(ChatContent::Unknown),
    ]
}

fn view() -> impl Strategy<Value = GameView> {
    proptest::sample::select(editions()).prop_flat_map(|edition| {
        let variant = Variant::new(edition).expect("a registry edition");
        let rules = variant.rules();
        let status = prop_oneof![
            Just(GameStatus::Waiting),
            Just(GameStatus::Active),
            Just(GameStatus::Finished),
            Just(GameStatus::Aborted),
        ];
        (
            (
                "[a-z0-9]{1,12}",
                1i64..1000,
                0i64..300,
                status,
                player(),
                0u8..4,
                proptest::option::of(0u8..4),
                0u16..100,
            ),
            (
                1u64..864_000,
                any::<i64>(),
                proptest::collection::vec(seat(), 0..6),
                board(&rules),
                proptest::collection::vec(move_record(), 0..10),
                proptest::collection::vec(("[a-z0-9]{1,8}", chat_content(), any::<i64>()), 0..5),
                proptest::collection::vec(
                    (player(), ".{1,20}", proptest::option::of(rating())),
                    0..5,
                ),
                proptest::option::of((0u8..4, -200i32..200)),
            ),
        )
            .prop_map(
                move |(
                    (id, version, turn, status, creator, current_seat, winner_seat, bag_count),
                    (limit, started, seats, board, moves, messages, players, bonus),
                )| GameView {
                    game_id: GameId(id),
                    version,
                    turn,
                    status,
                    creator,
                    variant: variant.clone(),
                    language: "sowpods".into(),
                    board_layout: "standard".into(),
                    current_seat,
                    winner_seat,
                    final_bonus: bonus.map(|(seat, points)| FinalBonus { seat, points }),
                    bag_count,
                    move_time_limit_seconds: limit,
                    turn_started_at: started,
                    seats,
                    board,
                    moves,
                    messages: messages
                        .into_iter()
                        .map(|(id, content, created_at)| ChatMessage {
                            id,
                            created_at,
                            content,
                        })
                        .collect(),
                    players: players
                        .into_iter()
                        .map(|(id, display_name, current_rating)| PlayerRef {
                            id,
                            display_name,
                            current_rating,
                        })
                        .collect(),
                },
            )
    })
}

fn message(rules: &VariantRules) -> impl Strategy<Value = GameMessage> + use<> {
    let placed = (0u8..15, 0u8..15, any::<bool>(), 1usize..=7).prop_flat_map({
        let rules = rules.clone();
        move |(x, y, horizontal, count)| {
            let along = if horizontal { x } else { y };
            let room = (15 - along) as usize;
            let count = count.min(room);
            let named_tile = prop_oneof![
                letter_in(&rules).prop_map(Tile::Letter),
                letter_in(&rules).prop_map(|l| Tile::Blank { acting_as: Some(l) }),
            ];
            proptest::collection::vec(named_tile, count).prop_map(move |tiles| MoveCandidate {
                start: Position::new(x, y),
                direction: if horizontal {
                    Direction::Horizontal
                } else {
                    Direction::Vertical
                },
                tiles: tiles
                    .into_iter()
                    .enumerate()
                    .map(|(offset, tile)| TilePlacement {
                        offset: offset as u8,
                        tile,
                    })
                    .collect(),
            })
        }
    });
    let seat_id = (1u32..20).prop_map(SeatId);
    let new_seat = prop_oneof![
        Just(NewSeat::Own),
        player().prop_map(|player| NewSeat::Bot { player }),
        ".{1,20}".prop_map(|display_name| NewSeat::ByName { display_name }),
        "[a-z]{1,8}@example\\.org".prop_map(|email| NewSeat::ByEmail { email }),
        Just(NewSeat::Open),
    ];
    prop_oneof![
        (0u8..4, placed).prop_map(|(seat, candidate)| GameMessage::Place { seat, candidate }),
        (0u8..4).prop_map(|seat| GameMessage::Pass { seat }),
        (0u8..4, proptest::collection::vec(rack_tile_in(rules), 1..7))
            .prop_map(|(seat, tiles)| GameMessage::Exchange { seat, tiles }),
        (0u8..4).prop_map(|seat| GameMessage::Resign { seat }),
        (0u8..4).prop_map(|seat| GameMessage::ForceResign { seat }),
        Just(GameMessage::Abort),
        Just(GameMessage::CallOff),
        proptest::sample::select(editions()).prop_map(|edition| GameMessage::EditionChanged {
            variant: edition.to_string(),
        }),
        any::<u64>().prop_map(
            |move_time_limit_seconds| GameMessage::MoveTimeLimitChanged {
                move_time_limit_seconds,
            }
        ),
        new_seat.prop_map(|seat| GameMessage::SeatAdded { seat }),
        seat_id
            .clone()
            .prop_map(|seat| GameMessage::InvitationAccepted { seat }),
        seat_id
            .clone()
            .prop_map(|seat| GameMessage::InvitationDeclined { seat }),
        seat_id
            .clone()
            .prop_map(|seat| GameMessage::SeatWithdrawn { seat }),
        Just(GameMessage::KeepRequested),
        Just(GameMessage::Start),
        (seat_id.clone(), seat_id.clone()).prop_map(|(a, b)| GameMessage::SeatsSwapped { a, b }),
        ".{0,40}".prop_map(|body| GameMessage::ChatPosted { body }),
        proptest::option::of(seat_id).prop_map(|seat| GameMessage::Hide { seat }),
    ]
}

/// A spread of events: each kind of seat reference, and an end with its
/// adjustments.
fn events() -> Vec<GameEventDto> {
    let ended = Some(api::game::GameEndDto {
        winner: Some(1),
        adjustments: vec![
            api::game::RackAdjustmentDto {
                seat: 0,
                score_delta: -7,
            },
            api::game::RackAdjustmentDto {
                seat: 1,
                score_delta: 7,
            },
        ],
    });
    vec![
        GameEventDto::Placed {
            seat: 1,
            main_word: "QUA".into(),
            score: 31,
            ended: ended.clone(),
        },
        GameEventDto::Passed { seat: 0, ended },
        GameEventDto::Exchanged {
            seat: 2,
            count: 3,
            ended: None,
        },
        GameEventDto::SeatsSwapped { a: 4, b: 9 },
        GameEventDto::SeatHidden { seat: None },
        GameEventDto::ChatPosted {
            seat: Some(4),
            player: "p4".into(),
        },
        GameEventDto::EditionChanged {
            variant: "german".into(),
        },
        GameEventDto::MoveTimeLimitChanged {
            move_time_limit_seconds: 7200,
        },
        GameEventDto::Started,
        GameEventDto::Unknown,
    ]
}

proptest! {
    #[test]
    fn a_view_survives_the_wire(
        view in view(),
        reason in proptest::option::of(proptest::sample::select(vec![InfoReason::GameAlreadyStarted, InfoReason::Unknown])),
    ) {
        let dto = game_to_dto(&view);
        prop_assert_eq!(game_from_dto(&dto), Ok(view.clone()));

        let json = serde_json::to_string(&dto).unwrap();
        let received: GameStateDto = serde_json::from_str(&json).unwrap();
        prop_assert_eq!(game_from_dto(&received), Ok(view.clone()));

        let accepted = Accepted { view, reason };
        let json = serde_json::to_string(&accepted_to_dto(&accepted)).unwrap();
        let received: api::game::AcceptedDto = serde_json::from_str(&json).unwrap();
        prop_assert_eq!(accepted_from_dto(&received), Ok(accepted));
    }

    #[test]
    fn a_frame_survives_the_wire(
        view in view(),
        because in proptest::option::of(proptest::sample::select(events())),
        seats in proptest::collection::vec((("[a-z]{1,6}"), 1u32..9), 0..4)) {
        let seats: Vec<SeatRef> = seats
            .into_iter()
            .map(|(g, s)| SeatRef { game_id: GameId(g), seat: SeatId(s) })
            .collect();
        for update in [
            GameUpdate::Game { view: view.clone(), because },
            GameUpdate::Seats(seats.clone()),
            GameUpdate::GameRemoved(view.game_id.clone()),
        ] {
            let json = serde_json::to_string(&update_to_dto(&update)).unwrap();
            let frame: ServerMessageDto = serde_json::from_str(&json).unwrap();
            prop_assert_eq!(update_from_dto(frame), Ok(update));
        }
    }

    #[test]
    fn a_message_survives_the_wire(
        (rules, message) in proptest::sample::select(editions()).prop_flat_map(|e| {
            let rules = VariantRules::by_name_including_retired(e).unwrap();
            (Just(rules.clone()), message(&rules))
        })
    ) {
        let json = serde_json::to_string(&message_to_dto(&message, &rules.alphabet)).unwrap();
        let received: GameMessageDto = serde_json::from_str(&json).unwrap();
        prop_assert_eq!(message_from_dto(received, &rules), Ok(message));
    }
}
