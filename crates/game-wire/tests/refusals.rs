//! What the conversions refuse: anything the objects cannot hold.

use api::game::*;
use game_wire::*;
use rules_shared::VariantRules;

fn seat(state: SeatStateDto, rack: Option<SeatRackDto>, score: Option<i32>) -> SeatDto {
    SeatDto {
        id: 4,
        number: 0,
        player_id: Some("p".into()),
        state,
        rack,
        score,
    }
}

fn game_with(seats: Vec<SeatDto>, variant: &str, board_cells: usize) -> GameStateDto {
    GameStateDto {
        id: "g".into(),
        version: 1,
        turn: 0,
        status: api::game::GameStatus::Waiting,
        creator_player_id: "p".into(),
        variant: variant.into(),
        language: "sowpods".into(),
        board_layout: "standard".into(),
        current_seat: 0,
        winner_seat: None,
        final_bonus_seat: None,
        final_bonus_points: None,
        bag_count: 0,
        move_time_limit_seconds: 60,
        turn_started_at: 0,
        seats,
        board: vec![
            BoardCellDto {
                premium: PremiumDto::Blank,
                letter: None,
                is_blank: false,
            };
            board_cells
        ],
        moves: vec![],
        messages: vec![],
        players: vec![],
    }
}

#[test]
fn a_seat_whose_rack_or_score_does_not_fit_its_state_is_refused() {
    let hidden = Some(SeatRackDto::Hidden { count: 7 });
    for bad in [
        seat(SeatStateDto::Playing, None, Some(0)),
        seat(SeatStateDto::Playing, hidden.clone(), None),
        seat(SeatStateDto::Claimed, hidden.clone(), None),
        seat(SeatStateDto::Claimed, None, Some(3)),
        seat(SeatStateDto::Declined { address: None }, None, Some(3)),
        seat(SeatStateDto::Withdrawn, None, Some(3)),
        seat(
            SeatStateDto::Invited {
                invitation: InvitationDto::Open,
            },
            None,
            Some(3),
        ),
        seat(
            SeatStateDto::Departed {
                how: DepartureDto::Resigned,
            },
            hidden,
            Some(3),
        ),
    ] {
        assert_eq!(
            game_from_dto(&game_with(vec![bad], "official", 225)),
            Err(WireError::SeatShape { seat: 4 })
        );
    }
}

#[test]
fn a_hidden_rack_is_not_an_empty_one() {
    let hidden = seat(
        SeatStateDto::Playing,
        Some(SeatRackDto::Hidden { count: 0 }),
        Some(0),
    );
    let empty = seat(
        SeatStateDto::Playing,
        Some(SeatRackDto::Visible {
            tiles: RackDto {
                counts: vec![],
                blanks: 0,
            },
        }),
        Some(0),
    );
    let read = |s| {
        game_from_dto(&game_with(vec![s], "official", 225))
            .unwrap()
            .seats[0]
            .clone()
    };
    assert_ne!(read(hidden).state, read(empty).state);
}

#[test]
fn an_unknown_edition_and_a_short_board_are_refused() {
    assert_eq!(
        game_from_dto(&game_with(vec![], "klingon", 225)),
        Err(WireError::UnknownVariant("klingon".into()))
    );
    assert_eq!(
        game_from_dto(&game_with(vec![], "official", 224)),
        Err(WireError::BoardSize {
            expected: 225,
            got: 224
        })
    );
}

#[test]
fn a_move_the_board_or_the_alphabet_cannot_address_is_refused_naming_the_value() {
    let rules = VariantRules::official();
    let place = |x, y, offsets: Vec<(u8, TileDto)>| GameMessageDto::Place {
        seat: 0,
        candidate: MoveCandidateDto {
            start: PositionDto { x, y },
            direction: DirectionDto::Horizontal,
            tiles: offsets
                .into_iter()
                .map(|(offset, tile)| TilePlacementDto { offset, tile })
                .collect(),
        },
    };
    let down = |x, y, offsets: Vec<(u8, TileDto)>| GameMessageDto::Place {
        seat: 0,
        candidate: MoveCandidateDto {
            start: PositionDto { x, y },
            direction: DirectionDto::Vertical,
            tiles: offsets
                .into_iter()
                .map(|(offset, tile)| TilePlacementDto { offset, tile })
                .collect(),
        },
    };
    let a = || TileDto::Letter { letter: "A".into() };
    let cases = [
        (
            place(15, 0, vec![(0, a())]),
            "Start square (15, 0) is outside the 15x15 board",
        ),
        (place(7, 7, vec![]), "A move must place at least one tile"),
        (
            place(10, 7, vec![(5, a())]),
            "Offset 5 from (10, 7) runs off the board",
        ),
        (
            place(
                7,
                7,
                vec![(
                    0,
                    TileDto::Letter {
                        letter: "Ä".into()
                    },
                )],
            ),
            "'Ä' is not a letter in this game's alphabet",
        ),
        (
            place(7, 7, vec![(0, TileDto::Blank { acting_as: None })]),
            "A blank must say which letter it stands for",
        ),
        (
            place(0, 7, (0..8).map(|o| (o, a())).collect()),
            "A move places at most 7 tiles, not 8",
        ),
        (
            down(7, 10, vec![(5, a())]),
            "Offset 5 from (7, 10) runs off the board",
        ),
    ];
    for (message, sentence) in cases {
        let refused = message_from_dto(message, &rules).unwrap_err();
        assert_eq!(refused.to_string(), sentence);
    }
}

#[test]
fn a_blank_named_in_an_exchange_is_refused() {
    let rules = VariantRules::official();
    let exchange = GameMessageDto::Exchange {
        seat: 0,
        tiles: vec![TileDto::Blank {
            acting_as: Some("A".into()),
        }],
    };
    assert_eq!(
        message_from_dto(exchange, &rules),
        Err(WireError::BlankNamedInExchange)
    );
}

#[test]
fn an_empty_square_marked_as_a_blank_is_refused_naming_the_square() {
    let mut game = game_with(vec![], "official", 225);
    game.board[3 * 15 + 2].is_blank = true;
    assert_eq!(
        game_from_dto(&game),
        Err(WireError::BlankOnEmptySquare { x: 2, y: 3 })
    );
}

#[test]
fn a_final_bonus_with_only_its_seat_or_only_its_points_is_refused() {
    for (seat, points) in [(Some(1), None), (None, Some(12))] {
        let mut game = game_with(vec![], "official", 225);
        game.final_bonus_seat = seat;
        game.final_bonus_points = points;
        assert_eq!(game_from_dto(&game), Err(WireError::FinalBonusHalf));
    }
}
