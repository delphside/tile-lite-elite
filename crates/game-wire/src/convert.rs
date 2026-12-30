//! The conversions between the shared objects and the DTOs: the bridge the
//! interface layer hides. Each `_from_dto` refuses what the objects cannot
//! hold, with a [`WireError`] naming the value; each `_to_dto` cannot fail.
//! The identity `game_from_dto(&game_to_dto(&view)) == Ok(view)` holds for
//! every view, and is this crate's property test.

use std::fmt;

use api::game::{
    AcceptedDto, BoardCellDto, ChatContentDto, ChatMessageDto, DepartureDto, DirectionDto,
    GameMessageDto, GameStateDto, GameStatus as GameStatusDto, InvitationDto, MoveCandidateDto,
    MoveRecordDto, MoveTypeDto, NewSeatDto, PlayerRefDto, PositionDto, PremiumDto, RackDto,
    SeatDto, SeatRackDto, SeatRefDto, SeatStateDto, ServerMessageDto, TileDto, TilePlacementDto,
};
use rules_shared::{
    Alphabet, BoardCell, BoardState, Direction, EmptyCell, FilledCell, Letter, MAX_ALPHABET_SIZE,
    MoveCandidate, Position, Premium, Rack, Tile, TilePlacement, VariantRules,
};

use crate::{
    Accepted, ChatContent, ChatMessage, Departure, FinalBonus, GameId, GameMessage, GameStatus,
    GameUpdate, GameView, Invitation, MoveKind, MoveRecord, NewSeat, PlayerId, PlayerRef, SeatId,
    SeatRack, SeatRef, SeatState, SeatView, Variant,
};

/// Why something from the wire is not an object the game can hold. Each
/// names the value at fault, since the caller reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// A letter the game's alphabet does not have.
    NotALetter(String),
    /// A board of the wrong size.
    BoardSize {
        expected: usize,
        got: usize,
    },
    StartOffBoard {
        x: u8,
        y: u8,
        width: u8,
        height: u8,
    },
    NoTiles,
    TooManyTiles {
        most: u8,
        got: usize,
    },
    OffsetOffBoard {
        offset: u8,
        x: u8,
        y: u8,
    },
    /// A placed blank that does not say what it stands for.
    BlankUnnamed,
    UnknownVariant(String),
    /// A seat whose rack or score does not fit its state.
    SeatShape {
        seat: u32,
    },
    /// A final bonus with a seat and no points, or points and no seat.
    FinalBonusHalf,
    /// A blank offered for exchange that says what it stands for: only a
    /// placed blank does.
    BlankNamedInExchange,
    /// An empty square marked as holding a blank.
    BlankOnEmptySquare {
        x: u8,
        y: u8,
    },
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotALetter(s) => write!(f, "'{s}' is not a letter in this game's alphabet"),
            Self::BoardSize { expected, got } => {
                write!(f, "Expected {expected} board cells, got {got}")
            }
            Self::StartOffBoard {
                x,
                y,
                width,
                height,
            } => write!(
                f,
                "Start square ({x}, {y}) is outside the {width}x{height} board"
            ),
            Self::NoTiles => f.write_str("A move must place at least one tile"),
            Self::TooManyTiles { most, got } => {
                write!(f, "A move places at most {most} tiles, not {got}")
            }
            Self::OffsetOffBoard { offset, x, y } => {
                write!(f, "Offset {offset} from ({x}, {y}) runs off the board")
            }
            Self::BlankUnnamed => f.write_str("A blank must say which letter it stands for"),
            Self::UnknownVariant(name) => write!(f, "'{name}' is not an edition"),
            Self::SeatShape { seat } => {
                write!(f, "Seat {seat}'s rack or score does not fit its state")
            }
            Self::FinalBonusHalf => f.write_str("A final bonus needs both its seat and its points"),
            Self::BlankNamedInExchange => {
                f.write_str("A blank in an exchange stands for no letter")
            }
            Self::BlankOnEmptySquare { x, y } => {
                write!(f, "Square ({x}, {y}) is empty but marked as a blank")
            }
        }
    }
}

impl std::error::Error for WireError {}

// ----- tiles, racks, the board and a move ------------------------------------

fn letter_from_dto(s: &str, alphabet: &Alphabet) -> Result<Letter, WireError> {
    alphabet
        .to_letter(s)
        .ok_or_else(|| WireError::NotALetter(s.to_string()))
}

/// Panics on a letter outside `alphabet`: an object holds only its own
/// game's letters, so that is a defect, not something the wire can send.
fn letter_to_dto(letter: Letter, alphabet: &Alphabet) -> String {
    alphabet
        .to_grapheme(letter)
        .expect("a tile's letter belongs to its game's alphabet")
        .to_string()
}

/// Panics on a letter outside `alphabet`, as `letter_to_dto` does.
pub fn tile_to_dto(tile: Tile, alphabet: &Alphabet) -> TileDto {
    match tile {
        Tile::Letter(letter) => TileDto::Letter {
            letter: letter_to_dto(letter, alphabet),
        },
        Tile::Blank { acting_as } => TileDto::Blank {
            acting_as: acting_as.map(|letter| letter_to_dto(letter, alphabet)),
        },
    }
}

/// A tile from the wire, its letters read in the game's alphabet.
pub fn tile_from_dto(tile: TileDto, alphabet: &Alphabet) -> Result<Tile, WireError> {
    Ok(match tile {
        TileDto::Letter { letter } => Tile::Letter(letter_from_dto(&letter, alphabet)?),
        TileDto::Blank { acting_as } => Tile::Blank {
            acting_as: acting_as
                .map(|letter| letter_from_dto(&letter, alphabet))
                .transpose()?,
        },
    })
}

/// Every count, the full width, so the identity holds for any rack.
pub fn rack_to_dto(rack: &Rack) -> RackDto {
    RackDto {
        counts: rack.counts.to_vec(),
        blanks: rack.blanks,
    }
}

/// Pads a narrower wire rack with zeroes, and ignores counts past the widest
/// alphabet.
pub fn rack_from_dto(rack: &RackDto) -> Rack {
    let mut counts = [0u8; MAX_ALPHABET_SIZE];
    let len = rack.counts.len().min(MAX_ALPHABET_SIZE);
    counts[..len].copy_from_slice(&rack.counts[..len]);
    Rack {
        counts,
        blanks: rack.blanks,
    }
}

fn premium_to_dto(premium: Premium) -> PremiumDto {
    match premium {
        Premium::Blank => PremiumDto::Blank,
        Premium::DoubleLetter => PremiumDto::DoubleLetter,
        Premium::TripleLetter => PremiumDto::TripleLetter,
        Premium::DoubleWord => PremiumDto::DoubleWord,
        Premium::TripleWord => PremiumDto::TripleWord,
    }
}

fn premium_from_dto(premium: &PremiumDto) -> Premium {
    match premium {
        PremiumDto::Blank => Premium::Blank,
        PremiumDto::DoubleLetter => Premium::DoubleLetter,
        PremiumDto::TripleLetter => Premium::TripleLetter,
        PremiumDto::DoubleWord => Premium::DoubleWord,
        PremiumDto::TripleWord => Premium::TripleWord,
    }
}

/// Row by row. A filled square carries no premium, as the board holds none
/// for it.
pub fn board_to_dto(board: &BoardState, alphabet: &Alphabet) -> Vec<BoardCellDto> {
    board
        .cells
        .iter()
        .map(|cell| match cell {
            BoardCell::Empty(empty) => BoardCellDto {
                premium: premium_to_dto(empty.premium),
                letter: None,
                is_blank: false,
            },
            BoardCell::Filled(FilledCell { letter, is_blank }) => BoardCellDto {
                premium: PremiumDto::Blank,
                letter: Some(letter_to_dto(*letter, alphabet)),
                is_blank: *is_blank,
            },
        })
        .collect()
}

pub fn board_from_dto(
    cells: &[BoardCellDto],
    alphabet: &Alphabet,
) -> Result<BoardState, WireError> {
    let expected = BoardState::WIDTH * BoardState::HEIGHT;
    if cells.len() != expected {
        return Err(WireError::BoardSize {
            expected,
            got: cells.len(),
        });
    }
    let mut board = BoardState::default();
    for (index, cell) in cells.iter().enumerate() {
        let position = Position::new(
            (index % BoardState::WIDTH) as u8,
            (index / BoardState::WIDTH) as u8,
        );
        let board_cell = match &cell.letter {
            Some(letter) => BoardCell::Filled(FilledCell {
                letter: letter_from_dto(letter, alphabet)?,
                is_blank: cell.is_blank,
            }),
            None if cell.is_blank => {
                return Err(WireError::BlankOnEmptySquare {
                    x: position.x,
                    y: position.y,
                });
            }
            None => BoardCell::Empty(EmptyCell {
                premium: premium_from_dto(&cell.premium),
            }),
        };
        board.set(position, board_cell);
    }
    Ok(board)
}

/// A placement for the wire, its letters as the game's alphabet writes them.
pub fn move_candidate_to_dto(candidate: &MoveCandidate, alphabet: &Alphabet) -> MoveCandidateDto {
    MoveCandidateDto {
        start: position_to_dto(candidate.start),
        direction: match candidate.direction {
            Direction::Horizontal => DirectionDto::Horizontal,
            Direction::Vertical => DirectionDto::Vertical,
        },
        tiles: candidate
            .tiles
            .iter()
            .map(|placement| TilePlacementDto {
                offset: placement.offset,
                tile: tile_to_dto(placement.tile, alphabet),
            })
            .collect(),
    }
}

/// The one place a move enters, so it refuses any value the rules engine
/// could not index with; the engine's own checks stay as a second line.
pub fn move_candidate_from_dto(
    candidate: MoveCandidateDto,
    rules: &VariantRules,
) -> Result<MoveCandidate, WireError> {
    let start = candidate.start;
    if start.x >= rules.width || start.y >= rules.height {
        return Err(WireError::StartOffBoard {
            x: start.x,
            y: start.y,
            width: rules.width,
            height: rules.height,
        });
    }
    let direction = match candidate.direction {
        DirectionDto::Horizontal => Direction::Horizontal,
        DirectionDto::Vertical => Direction::Vertical,
    };
    if candidate.tiles.is_empty() {
        return Err(WireError::NoTiles);
    }
    if candidate.tiles.len() > rules.rack_size as usize {
        return Err(WireError::TooManyTiles {
            most: rules.rack_size,
            got: candidate.tiles.len(),
        });
    }
    let (along, limit) = match direction {
        Direction::Horizontal => (start.x, rules.width),
        Direction::Vertical => (start.y, rules.height),
    };
    let mut tiles = Vec::with_capacity(candidate.tiles.len());
    for placement in candidate.tiles {
        if !along
            .checked_add(placement.offset)
            .is_some_and(|end| end < limit)
        {
            return Err(WireError::OffsetOffBoard {
                offset: placement.offset,
                x: start.x,
                y: start.y,
            });
        }
        let tile = tile_from_dto(placement.tile, &rules.alphabet)?;
        if matches!(tile, Tile::Blank { acting_as: None }) {
            return Err(WireError::BlankUnnamed);
        }
        tiles.push(TilePlacement {
            offset: placement.offset,
            tile,
        });
    }
    Ok(MoveCandidate {
        start: Position::new(start.x, start.y),
        direction,
        tiles,
    })
}

fn position_to_dto(position: Position) -> PositionDto {
    PositionDto {
        x: position.x,
        y: position.y,
    }
}

// ----- the message ------------------------------------------------------------

/// A message for the wire, as a client sends it.
pub fn message_to_dto(message: &GameMessage, alphabet: &Alphabet) -> GameMessageDto {
    match message {
        GameMessage::Place { seat, candidate } => GameMessageDto::Place {
            seat: *seat,
            candidate: move_candidate_to_dto(candidate, alphabet),
        },
        GameMessage::Pass { seat } => GameMessageDto::Pass { seat: *seat },
        GameMessage::Exchange { seat, tiles } => GameMessageDto::Exchange {
            seat: *seat,
            tiles: tiles.iter().map(|t| tile_to_dto(*t, alphabet)).collect(),
        },
        GameMessage::Resign { seat } => GameMessageDto::Resign { seat: *seat },
        GameMessage::ForceResign { seat } => GameMessageDto::ForceResign { seat: *seat },
        GameMessage::Abort => GameMessageDto::Abort,
        GameMessage::CallOff => GameMessageDto::CallOff,
        GameMessage::EditionChanged { variant } => GameMessageDto::EditionChanged {
            variant: variant.clone(),
        },
        GameMessage::MoveTimeLimitChanged {
            move_time_limit_seconds,
        } => GameMessageDto::MoveTimeLimitChanged {
            move_time_limit_seconds: *move_time_limit_seconds,
        },
        GameMessage::SeatAdded { seat } => GameMessageDto::SeatAdded {
            seat: match seat {
                NewSeat::Own => NewSeatDto::Own,
                NewSeat::Bot { player } => NewSeatDto::Bot {
                    player_id: player.0.clone(),
                },
                NewSeat::ByName { display_name } => NewSeatDto::ByName {
                    display_name: display_name.clone(),
                },
                NewSeat::ByEmail { email } => NewSeatDto::ByEmail {
                    email: email.clone(),
                },
                NewSeat::Open => NewSeatDto::Open,
            },
        },
        GameMessage::InvitationAccepted { seat } => {
            GameMessageDto::InvitationAccepted { seat: seat.0 }
        }
        GameMessage::InvitationDeclined { seat } => {
            GameMessageDto::InvitationDeclined { seat: seat.0 }
        }
        GameMessage::SeatWithdrawn { seat } => GameMessageDto::SeatWithdrawn { seat: seat.0 },
        GameMessage::KeepRequested => GameMessageDto::KeepRequested,
        GameMessage::Start => GameMessageDto::Start,
        GameMessage::SeatsSwapped { a, b } => GameMessageDto::SeatsSwapped { a: a.0, b: b.0 },
        GameMessage::ChatPosted { body } => GameMessageDto::ChatPosted { body: body.clone() },
        GameMessage::Hide { seat } => GameMessageDto::Hide {
            seat: seat.map(|s| s.0),
        },
    }
}

/// The game's rules are needed to check a move or an exchange against its
/// board and alphabet.
pub fn message_from_dto(
    message: GameMessageDto,
    rules: &VariantRules,
) -> Result<GameMessage, WireError> {
    Ok(match message {
        GameMessageDto::Place { seat, candidate } => GameMessage::Place {
            seat,
            candidate: move_candidate_from_dto(candidate, rules)?,
        },
        GameMessageDto::Pass { seat } => GameMessage::Pass { seat },
        GameMessageDto::Exchange { seat, tiles } => GameMessage::Exchange {
            seat,
            tiles: tiles
                .into_iter()
                .map(|t| match t {
                    TileDto::Blank { acting_as: Some(_) } => Err(WireError::BlankNamedInExchange),
                    t => tile_from_dto(t, &rules.alphabet),
                })
                .collect::<Result<_, _>>()?,
        },
        GameMessageDto::Resign { seat } => GameMessage::Resign { seat },
        GameMessageDto::ForceResign { seat } => GameMessage::ForceResign { seat },
        GameMessageDto::Abort => GameMessage::Abort,
        GameMessageDto::CallOff => GameMessage::CallOff,
        GameMessageDto::EditionChanged { variant } => GameMessage::EditionChanged { variant },
        GameMessageDto::MoveTimeLimitChanged {
            move_time_limit_seconds,
        } => GameMessage::MoveTimeLimitChanged {
            move_time_limit_seconds,
        },
        GameMessageDto::SeatAdded { seat } => GameMessage::SeatAdded {
            seat: match seat {
                NewSeatDto::Own => NewSeat::Own,
                NewSeatDto::Bot { player_id } => NewSeat::Bot {
                    player: PlayerId(player_id),
                },
                NewSeatDto::ByName { display_name } => NewSeat::ByName { display_name },
                NewSeatDto::ByEmail { email } => NewSeat::ByEmail { email },
                NewSeatDto::Open => NewSeat::Open,
            },
        },
        GameMessageDto::InvitationAccepted { seat } => {
            GameMessage::InvitationAccepted { seat: SeatId(seat) }
        }
        GameMessageDto::InvitationDeclined { seat } => {
            GameMessage::InvitationDeclined { seat: SeatId(seat) }
        }
        GameMessageDto::SeatWithdrawn { seat } => GameMessage::SeatWithdrawn { seat: SeatId(seat) },
        GameMessageDto::KeepRequested => GameMessage::KeepRequested,
        GameMessageDto::Start => GameMessage::Start,
        GameMessageDto::SeatsSwapped { a, b } => GameMessage::SeatsSwapped {
            a: SeatId(a),
            b: SeatId(b),
        },
        GameMessageDto::ChatPosted { body } => GameMessage::ChatPosted { body },
        GameMessageDto::Hide { seat } => GameMessage::Hide {
            seat: seat.map(SeatId),
        },
    })
}

// ----- the game -----------------------------------------------------------------

fn chat_to_dto(message: &ChatMessage) -> ChatMessageDto {
    ChatMessageDto {
        id: message.id.clone(),
        created_at: message.created_at,
        content: match &message.content {
            ChatContent::Posted { player, body } => ChatContentDto::Posted {
                player_id: player.0.clone(),
                body: body.clone(),
            },
            ChatContent::EditionChanged { variant } => ChatContentDto::EditionChanged {
                variant: variant.clone(),
            },
            ChatContent::MoveTimeLimitChanged {
                move_time_limit_seconds,
            } => ChatContentDto::MoveTimeLimitChanged {
                move_time_limit_seconds: *move_time_limit_seconds,
            },
            ChatContent::Unknown => ChatContentDto::Unknown,
        },
    }
}

fn chat_from_dto(dto: &ChatMessageDto) -> ChatMessage {
    ChatMessage {
        id: dto.id.clone(),
        created_at: dto.created_at,
        content: match &dto.content {
            ChatContentDto::Posted { player_id, body } => ChatContent::Posted {
                player: PlayerId(player_id.clone()),
                body: body.clone(),
            },
            ChatContentDto::EditionChanged { variant } => ChatContent::EditionChanged {
                variant: variant.clone(),
            },
            ChatContentDto::MoveTimeLimitChanged {
                move_time_limit_seconds,
            } => ChatContent::MoveTimeLimitChanged {
                move_time_limit_seconds: *move_time_limit_seconds,
            },
            ChatContentDto::Unknown => ChatContent::Unknown,
        },
    }
}

fn status_to_dto(status: GameStatus) -> GameStatusDto {
    match status {
        GameStatus::Waiting => GameStatusDto::Waiting,
        GameStatus::Active => GameStatusDto::Active,
        GameStatus::Finished => GameStatusDto::Finished,
        GameStatus::Aborted => GameStatusDto::Aborted,
    }
}

fn status_from_dto(status: GameStatusDto) -> GameStatus {
    match status {
        GameStatusDto::Waiting => GameStatus::Waiting,
        GameStatusDto::Active => GameStatus::Active,
        GameStatusDto::Finished => GameStatus::Finished,
        GameStatusDto::Aborted => GameStatus::Aborted,
    }
}

fn departure_to_dto(how: Departure) -> DepartureDto {
    match how {
        Departure::Resigned => DepartureDto::Resigned,
        Departure::ForceResigned => DepartureDto::ForceResigned,
        Departure::TimedOut => DepartureDto::TimedOut,
    }
}

fn departure_from_dto(how: DepartureDto) -> Departure {
    match how {
        DepartureDto::Resigned => Departure::Resigned,
        DepartureDto::ForceResigned => Departure::ForceResigned,
        DepartureDto::TimedOut => Departure::TimedOut,
    }
}

fn seat_to_dto(seat: &SeatView) -> SeatDto {
    let (state, rack, score) = match &seat.state {
        SeatState::Invited(invitation) => (
            SeatStateDto::Invited {
                invitation: match invitation {
                    Invitation::ByName { addressee } => InvitationDto::ByName {
                        addressee_id: addressee.0.clone(),
                    },
                    Invitation::Email { addressee, address } => InvitationDto::Email {
                        addressee_id: addressee.as_ref().map(|p| p.0.clone()),
                        address: address.clone(),
                    },
                    Invitation::Open => InvitationDto::Open,
                },
            },
            None,
            None,
        ),
        SeatState::Claimed => (SeatStateDto::Claimed, None, None),
        SeatState::Declined { address } => (
            SeatStateDto::Declined {
                address: address.clone(),
            },
            None,
            None,
        ),
        SeatState::Withdrawn => (SeatStateDto::Withdrawn, None, None),
        SeatState::Playing { rack, score } => (
            SeatStateDto::Playing,
            Some(match rack {
                SeatRack::Visible(rack) => SeatRackDto::Visible {
                    tiles: rack_to_dto(rack),
                },
                SeatRack::Hidden(count) => SeatRackDto::Hidden { count: *count },
            }),
            Some(*score),
        ),
        SeatState::Departed { score, how } => (
            SeatStateDto::Departed {
                how: departure_to_dto(*how),
            },
            None,
            Some(*score),
        ),
    };
    SeatDto {
        id: seat.id.0,
        number: seat.number,
        player_id: seat.player.as_ref().map(|p| p.0.clone()),
        state,
        rack,
        score,
    }
}

fn seat_from_dto(seat: &SeatDto) -> Result<SeatView, WireError> {
    let shape = WireError::SeatShape { seat: seat.id };
    let state = match (&seat.state, &seat.rack, seat.score) {
        (SeatStateDto::Invited { invitation }, None, None) => {
            SeatState::Invited(match invitation {
                InvitationDto::ByName { addressee_id } => Invitation::ByName {
                    addressee: PlayerId(addressee_id.clone()),
                },
                InvitationDto::Email {
                    addressee_id,
                    address,
                } => Invitation::Email {
                    addressee: addressee_id.clone().map(PlayerId),
                    address: address.clone(),
                },
                InvitationDto::Open => Invitation::Open,
            })
        }
        (SeatStateDto::Claimed, None, None) => SeatState::Claimed,
        (SeatStateDto::Declined { address }, None, None) => SeatState::Declined {
            address: address.clone(),
        },
        (SeatStateDto::Withdrawn, None, None) => SeatState::Withdrawn,
        (SeatStateDto::Playing, Some(rack), Some(score)) => SeatState::Playing {
            rack: match rack {
                SeatRackDto::Visible { tiles } => SeatRack::Visible(rack_from_dto(tiles)),
                SeatRackDto::Hidden { count } => SeatRack::Hidden(*count),
            },
            score,
        },
        (SeatStateDto::Departed { how }, None, Some(score)) => SeatState::Departed {
            score,
            how: departure_from_dto(*how),
        },
        _ => return Err(shape),
    };
    Ok(SeatView {
        id: SeatId(seat.id),
        number: seat.number,
        player: seat.player_id.clone().map(PlayerId),
        state,
    })
}

fn move_kind_to_dto(kind: MoveKind) -> MoveTypeDto {
    match kind {
        MoveKind::Place => MoveTypeDto::Place,
        MoveKind::Pass => MoveTypeDto::Pass,
        MoveKind::Exchange => MoveTypeDto::Exchange,
        MoveKind::Resign => MoveTypeDto::Resign,
        MoveKind::ForceResign => MoveTypeDto::ForceResign,
        MoveKind::Timeout => MoveTypeDto::Timeout,
        MoveKind::RackAdjustment => MoveTypeDto::RackAdjustment,
    }
}

fn move_kind_from_dto(kind: MoveTypeDto) -> MoveKind {
    match kind {
        MoveTypeDto::Place => MoveKind::Place,
        MoveTypeDto::Pass => MoveKind::Pass,
        MoveTypeDto::Exchange => MoveKind::Exchange,
        MoveTypeDto::Resign => MoveKind::Resign,
        MoveTypeDto::ForceResign => MoveKind::ForceResign,
        MoveTypeDto::Timeout => MoveKind::Timeout,
        MoveTypeDto::RackAdjustment => MoveKind::RackAdjustment,
    }
}

/// A view for the wire. `game_from_dto` gives the same view back.
pub fn game_to_dto(view: &GameView) -> GameStateDto {
    let alphabet = view.variant.rules().alphabet;
    GameStateDto {
        id: view.game_id.0.clone(),
        version: view.version,
        turn: view.turn,
        status: status_to_dto(view.status),
        creator_player_id: view.creator.0.clone(),
        variant: view.variant.name().to_string(),
        language: view.language.clone(),
        board_layout: view.board_layout.clone(),
        current_seat: view.current_seat,
        winner_seat: view.winner_seat,
        final_bonus_seat: view.final_bonus.map(|b| b.seat),
        final_bonus_points: view.final_bonus.map(|b| b.points),
        bag_count: view.bag_count,
        move_time_limit_seconds: view.move_time_limit_seconds,
        turn_started_at: view.turn_started_at,
        seats: view.seats.iter().map(seat_to_dto).collect(),
        board: board_to_dto(&view.board, &alphabet),
        moves: view
            .moves
            .iter()
            .map(|m| MoveRecordDto {
                move_number: m.number,
                seat_number: m.seat,
                move_type: move_kind_to_dto(m.kind),
                main_word: m.main_word.clone(),
                score_delta: m.score_delta,
                positions: m.positions.iter().map(|p| position_to_dto(*p)).collect(),
                elapsed_us: m.elapsed_us,
            })
            .collect(),
        messages: view.messages.iter().map(chat_to_dto).collect(),
        players: view
            .players
            .iter()
            .map(|p| PlayerRefDto {
                id: p.id.0.clone(),
                display_name: p.display_name.clone(),
                current_rating: p.current_rating,
            })
            .collect(),
    }
}

/// A view from the wire. Refuses an edition this build does not know, a
/// board of the wrong size and a seat whose rack or score does not fit its
/// state.
pub fn game_from_dto(dto: &GameStateDto) -> Result<GameView, WireError> {
    let variant =
        Variant::new(&dto.variant).ok_or_else(|| WireError::UnknownVariant(dto.variant.clone()))?;
    let alphabet = variant.rules().alphabet;
    Ok(GameView {
        game_id: GameId(dto.id.clone()),
        version: dto.version,
        turn: dto.turn,
        status: status_from_dto(dto.status),
        creator: PlayerId(dto.creator_player_id.clone()),
        board: board_from_dto(&dto.board, &alphabet)?,
        variant,
        language: dto.language.clone(),
        board_layout: dto.board_layout.clone(),
        current_seat: dto.current_seat,
        winner_seat: dto.winner_seat,
        final_bonus: match (dto.final_bonus_seat, dto.final_bonus_points) {
            (Some(seat), Some(points)) => Some(FinalBonus { seat, points }),
            (None, None) => None,
            _ => return Err(WireError::FinalBonusHalf),
        },
        bag_count: dto.bag_count,
        move_time_limit_seconds: dto.move_time_limit_seconds,
        turn_started_at: dto.turn_started_at,
        seats: dto
            .seats
            .iter()
            .map(seat_from_dto)
            .collect::<Result<_, _>>()?,
        moves: dto
            .moves
            .iter()
            .map(|m| MoveRecord {
                number: m.move_number,
                seat: m.seat_number,
                kind: move_kind_from_dto(m.move_type),
                main_word: m.main_word.clone(),
                score_delta: m.score_delta,
                positions: m
                    .positions
                    .iter()
                    .map(|p| Position::new(p.x, p.y))
                    .collect(),
                elapsed_us: m.elapsed_us,
            })
            .collect(),
        messages: dto.messages.iter().map(chat_from_dto).collect(),
        players: dto
            .players
            .iter()
            .map(|p| PlayerRef {
                id: PlayerId(p.id.clone()),
                display_name: p.display_name.clone(),
                current_rating: p.current_rating,
            })
            .collect(),
    })
}

/// The answer to an accepted message.
pub fn accepted_to_dto(accepted: &Accepted) -> AcceptedDto {
    AcceptedDto {
        game: game_to_dto(&accepted.view),
        reason: accepted.reason,
    }
}

/// An accepted message's answer from the wire.
pub fn accepted_from_dto(accepted: &AcceptedDto) -> Result<Accepted, WireError> {
    Ok(Accepted {
        view: game_from_dto(&accepted.game)?,
        reason: accepted.reason,
    })
}

// ----- the envelope -------------------------------------------------------------

/// An account's list of seats for the wire.
pub fn seat_refs_to_dto(seats: &[SeatRef]) -> Vec<SeatRefDto> {
    seats
        .iter()
        .map(|s| SeatRefDto {
            game_id: s.game_id.0.clone(),
            seat: s.seat.0,
        })
        .collect()
}

/// An account's list of seats from the wire.
pub fn seat_refs_from_dto(seats: Vec<SeatRefDto>) -> Vec<SeatRef> {
    seats
        .into_iter()
        .map(|s| SeatRef {
            game_id: GameId(s.game_id),
            seat: SeatId(s.seat),
        })
        .collect()
}

/// One frame per update, one to one.
pub fn update_to_dto(update: &GameUpdate) -> ServerMessageDto {
    match update {
        GameUpdate::Game { view, because } => ServerMessageDto::State {
            game: game_to_dto(view),
            because: because.clone(),
        },
        GameUpdate::Seats(seats) => ServerMessageDto::Seats {
            seats: seat_refs_to_dto(seats),
        },
        GameUpdate::GameRemoved(id) => ServerMessageDto::GameRemoved {
            game_id: id.0.clone(),
        },
    }
}

/// A frame from the wire, as a client receives it.
pub fn update_from_dto(frame: ServerMessageDto) -> Result<GameUpdate, WireError> {
    Ok(match frame {
        ServerMessageDto::State { game, because } => GameUpdate::Game {
            view: game_from_dto(&game)?,
            because,
        },
        ServerMessageDto::Seats { seats } => GameUpdate::Seats(seat_refs_from_dto(seats)),
        ServerMessageDto::GameRemoved { game_id } => GameUpdate::GameRemoved(GameId(game_id)),
    })
}
