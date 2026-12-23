//! The one place the client reads the server's game DTOs (`api::game`) and
//! hands them to the screens in the shape the screens were written for.
//!
//! The server moved to one game model (#71, WP A): a seat is one record with a
//! state, a game names its players once, and a client sends every change as a
//! message. The screens still read the old shapes (a flat participant with a
//! name, a rating and an invitation status; a rack for each participant), so
//! this module holds those shapes as the client's own types and converts the
//! new ones into them, and nothing else in the client reads `api::game`'s
//! game, summary or frame types. WP B (#269) moves the screens onto the new
//! DTOs and deletes this module whole.
//!
//! What the new shapes do not carry, and so the screens no longer show:
//! a bot's engine name and rating (a bot seat reads "Bot"; its account arrives
//! with the database rebuild), the rating change a finished game made, the
//! number of tiles an exchange swapped, and the end-of-game rack adjustments
//! as moves of their own.

use std::collections::HashMap;

use api::game as wire;
use api::{BoardCellDto, GameStatus, PositionDto, RackDto, SeatKind};

/// What the screens show for a seat nobody holds yet and for a bot.
const OPEN_SEAT_NAME: &str = "Open seat";
const BOT_NAME: &str = "Bot";

/// Why a game is in the list: the old reading of the new
/// [`wire::GameRelationship`], with the open seats the server lists apart
/// (`GET /open-seats`) as `InvitedOpen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameRelationship {
    YourTurn,
    Participant,
    Creator,
    InvitedByName,
    InvitedOpen,
}

/// How an unclaimed seat stands, as the roster shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatInvitationStatus {
    /// Invitation sent, awaiting response.
    Pending,
    /// Declined, or the seat's holder withdrew.
    Rejected,
}

/// A seat to accept or decline: the game and the seat's id, which is what
/// `InvitationAccepted` and `InvitationDeclined` name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatInvitation {
    pub game_id: String,
    pub seat: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParticipantDto {
    /// The seat's id, fixed for the life of the game; messages before the
    /// start name a seat by it.
    pub seat_id: u32,
    /// The turn order.
    pub seat_number: u8,
    pub kind: SeatKind,
    pub display_name: String,
    /// Who holds the seat; `None` while it is invited, spent or a bot's.
    pub player_id: Option<String>,
    /// Who the seat is for or was: its holder, the addressee of an invitation
    /// that names one, or whoever declined or withdrew.
    pub addressee_id: Option<String>,
    pub engine_id: Option<String>,
    pub score: i32,
    pub rating_before: Option<f64>,
    pub rating_after: Option<f64>,
    pub current_rating: Option<f64>,
    pub invitation_status: Option<SeatInvitationStatus>,
    pub invited_email: Option<String>,
    pub resigned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveRecordDto {
    pub move_number: i64,
    pub seat_number: u8,
    /// `place`, `pass`, `exchange`, `resign`, `force_resign` or `timeout`.
    pub move_type: String,
    pub main_word: Option<String>,
    pub score_delta: i32,
    pub positions: Vec<PositionDto>,
    pub description: String,
    pub elapsed_us: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessageDto {
    pub id: String,
    pub player_id: String,
    pub display_name: String,
    pub body: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GameStateDto {
    pub id: String,
    pub version: i64,
    pub status: GameStatus,
    pub creator_player_id: Option<String>,
    pub variant: String,
    pub language: String,
    pub board_layout: String,
    pub turn_number: i64,
    pub current_seat: u8,
    pub winner_seat: Option<u8>,
    pub final_bonus_seat: Option<u8>,
    pub final_bonus_points: Option<i32>,
    pub bag_count: usize,
    pub move_time_limit_seconds: u64,
    pub turn_started_at: i64,
    pub participants: Vec<ParticipantDto>,
    pub board: Vec<BoardCellDto>,
    /// One for each participant, in order. Only the viewer's own has tiles.
    pub racks: Vec<RackDto>,
    pub moves: Vec<MoveRecordDto>,
    pub messages: Vec<ChatMessageDto>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GameSummaryDto {
    pub id: String,
    pub status: GameStatus,
    pub variant: String,
    pub current_seat: u8,
    pub participants: Vec<ParticipantDto>,
    pub last_activity_at: i64,
    pub move_time_limit_seconds: u64,
    pub turn_started_at: i64,
    pub relationship: GameRelationship,
    /// Set for `InvitedByName` and `InvitedOpen`: the seat to accept or
    /// decline.
    pub invitation: Option<SeatInvitation>,
    pub last_message_received_at: Option<i64>,
}

// ----- reading the new shapes ---------------------------------------------------

fn name_of(players: &HashMap<&str, &wire::PlayerRefDto>, id: &str) -> Option<String> {
    players.get(id).map(|player| player.display_name.clone())
}

fn participants_of(
    seats: &[wire::SeatDto],
    players: &[wire::PlayerRefDto],
    status: GameStatus,
) -> Vec<ParticipantDto> {
    let by_id: HashMap<&str, &wire::PlayerRefDto> = players
        .iter()
        .map(|player| (player.id.as_str(), player))
        .collect();
    let mut seats: Vec<&wire::SeatDto> = seats.iter().collect();
    seats.sort_by_key(|seat| seat.number);
    seats
        .into_iter()
        .map(|seat| participant_of(seat, &by_id, status))
        .collect()
}

fn participant_of(
    seat: &wire::SeatDto,
    players: &HashMap<&str, &wire::PlayerRefDto>,
    status: GameStatus,
) -> ParticipantDto {
    use wire::SeatStateDto as State;
    let held = matches!(
        seat.state,
        State::Claimed | State::Playing | State::Departed { .. }
    );
    // A held seat with no account is a bot's: its account arrives with the
    // database rebuild.
    let is_bot = held && seat.player_id.is_none();
    let mut addressee_id = seat.player_id.clone();
    let mut invited_email = None;
    let mut invitation_status = None;
    let mut display_name = None;
    match &seat.state {
        State::Invited { invitation } => {
            invitation_status = Some(SeatInvitationStatus::Pending);
            match invitation {
                wire::InvitationDto::ByName { addressee_id: id } => {
                    addressee_id = Some(id.clone());
                }
                wire::InvitationDto::Email {
                    addressee_id: id,
                    address,
                } => {
                    addressee_id = id.clone();
                    invited_email = address.clone();
                    display_name = address.clone();
                }
                wire::InvitationDto::Open => {}
            }
        }
        State::Declined { .. } | State::Withdrawn => {
            invitation_status = Some(SeatInvitationStatus::Rejected);
        }
        State::Claimed | State::Playing | State::Departed { .. } => {}
    }
    let named = addressee_id.as_deref().and_then(|id| name_of(players, id));
    let display_name = if is_bot {
        BOT_NAME.to_string()
    } else {
        named
            .or(display_name)
            .unwrap_or_else(|| OPEN_SEAT_NAME.to_string())
    };
    let current_rating = seat
        .player_id
        .as_deref()
        .and_then(|id| players.get(id))
        .and_then(|player| player.current_rating);
    ParticipantDto {
        seat_id: seat.id,
        seat_number: seat.number,
        kind: if is_bot {
            SeatKind::Engine
        } else {
            SeatKind::Human
        },
        display_name,
        // Only a held seat has a player; the others name an addressee apart.
        player_id: if held { seat.player_id.clone() } else { None },
        addressee_id,
        engine_id: None,
        score: seat.score.unwrap_or(0),
        rating_before: None,
        rating_after: None,
        current_rating,
        invitation_status,
        invited_email,
        resigned: matches!(seat.state, State::Departed { .. }) || status == GameStatus::Aborted,
    }
}

fn move_type_of(kind: wire::MoveTypeDto) -> &'static str {
    use wire::MoveTypeDto as Kind;
    match kind {
        Kind::Place => "place",
        Kind::Pass => "pass",
        Kind::Exchange => "exchange",
        Kind::Resign => "resign",
        Kind::ForceResign => "force_resign",
        Kind::Timeout => "timeout",
        Kind::RackAdjustment => "rack_adjustment",
    }
}

/// The sentence the move strip shows, built from the record and the seat's
/// name as the server used to write it.
fn describe(record: &wire::MoveRecordDto, name: &str) -> String {
    use wire::MoveTypeDto as Kind;
    match record.move_type {
        Kind::Place => format!(
            "{name} played {} for {}",
            record.main_word.as_deref().unwrap_or(""),
            record.score_delta
        ),
        Kind::Pass => format!("{name} passed"),
        Kind::Exchange => format!("{name} exchanged tiles"),
        Kind::Resign => format!("{name} resigned"),
        Kind::ForceResign => format!("{name} was resigned by the game's creator"),
        Kind::Timeout => format!("{name} was retired for exceeding the move time limit"),
        Kind::RackAdjustment => format!("{name}'s rack was adjusted by {}", record.score_delta),
    }
}

/// One game as its viewer was sent it.
pub fn game_from_dto(game: &wire::GameStateDto) -> GameStateDto {
    let participants = participants_of(&game.seats, &game.players, game.status);
    let mut seats: Vec<&wire::SeatDto> = game.seats.iter().collect();
    seats.sort_by_key(|seat| seat.number);
    let racks = seats
        .iter()
        .map(|seat| match &seat.rack {
            Some(wire::SeatRackDto::Visible { tiles }) => tiles.clone(),
            _ => RackDto {
                counts: Vec::new(),
                blanks: 0,
            },
        })
        .collect();
    let names: HashMap<u8, &str> = participants
        .iter()
        .map(|participant| (participant.seat_number, participant.display_name.as_str()))
        .collect();
    let by_id: HashMap<&str, &wire::PlayerRefDto> = game
        .players
        .iter()
        .map(|player| (player.id.as_str(), player))
        .collect();
    GameStateDto {
        id: game.id.clone(),
        version: game.version,
        status: game.status,
        creator_player_id: Some(game.creator_player_id.clone()),
        variant: game.variant.clone(),
        language: game.language.clone(),
        board_layout: game.board_layout.clone(),
        turn_number: game.turn,
        current_seat: game.current_seat,
        winner_seat: game.winner_seat,
        final_bonus_seat: game.final_bonus_seat,
        final_bonus_points: game.final_bonus_points,
        bag_count: usize::from(game.bag_count),
        move_time_limit_seconds: game.move_time_limit_seconds,
        turn_started_at: game.turn_started_at,
        board: game.board.clone(),
        racks,
        // A rack adjustment is a score change of the end of the game, not a
        // turn: the screens read the last move of a seat as what it did.
        moves: game
            .moves
            .iter()
            .filter(|record| record.move_type != wire::MoveTypeDto::RackAdjustment)
            .map(|record| MoveRecordDto {
                move_number: record.move_number,
                seat_number: record.seat_number,
                move_type: move_type_of(record.move_type).to_string(),
                main_word: record.main_word.clone(),
                score_delta: record.score_delta,
                positions: record.positions.clone(),
                description: describe(
                    record,
                    names.get(&record.seat_number).copied().unwrap_or(BOT_NAME),
                ),
                elapsed_us: record.elapsed_us,
            })
            .collect(),
        messages: game
            .messages
            .iter()
            .map(|message| ChatMessageDto {
                id: message.id.clone(),
                player_id: message.player_id.clone(),
                display_name: name_of(&by_id, &message.player_id).unwrap_or_default(),
                body: message.body.clone(),
                created_at: message.created_at,
            })
            .collect(),
        participants,
    }
}

/// One row of the list the server sent for the caller.
pub fn summary_from_dto(summary: &wire::GameSummaryDto) -> GameSummaryDto {
    let relationship = match summary.relationship {
        wire::GameRelationship::YourTurn => GameRelationship::YourTurn,
        wire::GameRelationship::Participant => GameRelationship::Participant,
        wire::GameRelationship::Creator => GameRelationship::Creator,
        wire::GameRelationship::Invited => GameRelationship::InvitedByName,
    };
    GameSummaryDto {
        id: summary.id.clone(),
        status: summary.status,
        variant: summary.variant.clone(),
        current_seat: summary.current_seat,
        participants: participants_of(&summary.seats, &summary.players, summary.status),
        last_activity_at: summary.last_activity_at,
        move_time_limit_seconds: summary.move_time_limit_seconds,
        turn_started_at: summary.turn_started_at,
        relationship,
        invitation: summary.invitation_seat.map(|seat| SeatInvitation {
            game_id: summary.id.clone(),
            seat,
        }),
        last_message_received_at: summary.last_message_received_at,
    }
}

/// A seat anybody may take, as a row of the list: the creator and the seat
/// waiting.
fn open_seat_row(open: &wire::OpenSeatDto) -> GameSummaryDto {
    let participant =
        |seat_number: u8, display_name: &str, player_id: Option<&str>| ParticipantDto {
            seat_id: u32::from(seat_number),
            seat_number,
            kind: SeatKind::Human,
            display_name: display_name.to_string(),
            player_id: player_id.map(str::to_string),
            addressee_id: player_id.map(str::to_string),
            engine_id: None,
            score: 0,
            rating_before: None,
            rating_after: None,
            current_rating: None,
            invitation_status: player_id.is_none().then_some(SeatInvitationStatus::Pending),
            invited_email: None,
            resigned: false,
        };
    GameSummaryDto {
        id: open.game_id.clone(),
        status: GameStatus::Waiting,
        variant: open.variant.clone(),
        current_seat: 0,
        participants: vec![
            participant(0, &open.creator.display_name, Some(&open.creator.id)),
            participant(1, OPEN_SEAT_NAME, None),
        ],
        last_activity_at: open.created_at,
        move_time_limit_seconds: 0,
        turn_started_at: 0,
        relationship: GameRelationship::InvitedOpen,
        invitation: Some(SeatInvitation {
            game_id: open.game_id.clone(),
            seat: open.seat,
        }),
        last_message_received_at: None,
    }
}

/// The caller's list: their games, then the open seats of games they are not
/// already listed in, newest activity first.
pub fn list_from_dtos(
    games: &[wire::GameSummaryDto],
    open_seats: &[wire::OpenSeatDto],
) -> Vec<GameSummaryDto> {
    let mut list: Vec<GameSummaryDto> = games.iter().map(summary_from_dto).collect();
    for open in open_seats {
        if !list.iter().any(|row| row.id == open.game_id) {
            list.push(open_seat_row(open));
        }
    }
    list.sort_by_key(|row| std::cmp::Reverse(row.last_activity_at));
    list
}

// ----- the invitation's page ----------------------------------------------------------

/// What the page behind an emailed link shows: who invited the visitor, and
/// whether the link is still live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitationPreviewDto {
    pub inviting_player_display_name: String,
    pub status: api::InvitationStatus,
}

/// The server answers the preview tagged by what the link is for the visitor;
/// the page reads whether it is live. A link the visitor cannot use reads as
/// one that is no longer pending, which the page treats as unavailable.
pub fn preview_from_dto(preview: wire::InvitationPreviewDto) -> InvitationPreviewDto {
    use api::InvitationStatus as Status;
    use wire::InvitationPreviewDto as Preview;
    let (inviter, status) = match preview {
        Preview::Open { inviter, .. } => (inviter, Status::Pending),
        // The page does not name the inviter for the addressee's own seat.
        Preview::Yours { .. } => ("A player".to_string(), Status::Pending),
        Preview::Spent { inviter } => (inviter, Status::Accepted),
        Preview::Aborted { inviter } | Preview::Started { inviter } => (inviter, Status::Cancelled),
    };
    InvitationPreviewDto {
        inviting_player_display_name: inviter,
        status,
    }
}

// ----- the frames -----------------------------------------------------------------

/// What one WebSocket frame tells the client.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// The game as the viewer may see it now.
    Game(Box<GameStateDto>),
    /// The game no longer exists.
    Removed(String),
    /// A frame the screens have nothing to do with: the account's seat list.
    Other,
}

pub fn frame_from_text(text: &str) -> Result<Frame, String> {
    let frame: wire::ServerMessageDto =
        serde_json::from_str(text).map_err(|error| error.to_string())?;
    Ok(match frame {
        wire::ServerMessageDto::State { game, .. } => Frame::Game(Box::new(game_from_dto(&game))),
        wire::ServerMessageDto::GameRemoved { game_id } => Frame::Removed(game_id),
        wire::ServerMessageDto::Seats { .. } => Frame::Other,
    })
}

// ----- sending ----------------------------------------------------------------------

/// The seat's id for the number the roster shows it under, which a message
/// before the start needs.
pub fn seat_id_of(game: &GameStateDto, seat_number: u8) -> Option<u32> {
    game.participants
        .iter()
        .find(|participant| participant.seat_number == seat_number)
        .map(|participant| participant.seat_id)
}

/// The seat of this game that is the viewer's own or is for them: the one
/// they hold, or the one invited, declined or withdrawn naming them. What a
/// message that hides the game names.
pub fn viewers_seat(
    participants: &[ParticipantDto],
    viewer_player_id: Option<&str>,
) -> Option<u32> {
    let viewer = viewer_player_id?;
    participants
        .iter()
        .find(|participant| participant.addressee_id.as_deref() == Some(viewer))
        .map(|participant| participant.seat_id)
}

/// The seat to accept once an invitation's link is claimed: the one that names
/// the visitor, else the first anybody may take.
pub fn seat_to_accept(game: &wire::GameStateDto, visitor: &str) -> Option<u32> {
    use wire::{InvitationDto, SeatStateDto};
    let invited = || {
        game.seats.iter().filter_map(|seat| match &seat.state {
            SeatStateDto::Invited { invitation } => Some((seat.id, invitation)),
            _ => None,
        })
    };
    invited()
        .find(|(_, invitation)| match invitation {
            InvitationDto::ByName { addressee_id } => addressee_id == visitor,
            InvitationDto::Email { addressee_id, .. } => addressee_id.as_deref() == Some(visitor),
            InvitationDto::Open => false,
        })
        .or_else(|| invited().find(|(_, invitation)| matches!(invitation, InvitationDto::Open)))
        .map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::{InvitationDto, PlayerRefDto, SeatDto, SeatRackDto, SeatStateDto};

    fn player(id: &str, name: &str, rating: Option<f64>) -> PlayerRefDto {
        PlayerRefDto {
            id: id.to_string(),
            display_name: name.to_string(),
            current_rating: rating,
        }
    }

    fn seat(id: u32, number: u8, player_id: Option<&str>, state: SeatStateDto) -> SeatDto {
        SeatDto {
            id,
            number,
            player_id: player_id.map(str::to_string),
            state,
            rack: None,
            score: None,
        }
    }

    fn players() -> Vec<PlayerRefDto> {
        vec![
            player("alice", "Alice", Some(1520.0)),
            player("bob", "Bob", None),
        ]
    }

    #[test]
    fn a_held_seat_is_a_human_with_its_name_and_rating() {
        let seats = [seat(0, 0, Some("alice"), SeatStateDto::Claimed)];
        let rows = participants_of(&seats, &players(), GameStatus::Waiting);
        assert_eq!(rows[0].display_name, "Alice");
        assert_eq!(rows[0].kind, SeatKind::Human);
        assert_eq!(rows[0].player_id.as_deref(), Some("alice"));
        assert_eq!(rows[0].current_rating, Some(1520.0));
        assert_eq!(rows[0].invitation_status, None);
    }

    #[test]
    fn a_held_seat_with_no_account_is_a_bot() {
        let seats = [seat(1, 1, None, SeatStateDto::Claimed)];
        let rows = participants_of(&seats, &players(), GameStatus::Waiting);
        assert_eq!(rows[0].kind, SeatKind::Engine);
        assert_eq!(rows[0].display_name, "Bot");
    }

    #[test]
    fn an_invited_seat_is_pending_and_names_who_it_is_for() {
        let seats = [
            seat(
                2,
                2,
                None,
                SeatStateDto::Invited {
                    invitation: InvitationDto::ByName {
                        addressee_id: "bob".to_string(),
                    },
                },
            ),
            seat(
                3,
                3,
                None,
                SeatStateDto::Invited {
                    invitation: InvitationDto::Open,
                },
            ),
            seat(
                4,
                4,
                None,
                SeatStateDto::Invited {
                    invitation: InvitationDto::Email {
                        addressee_id: None,
                        address: Some("carol@example.org".to_string()),
                    },
                },
            ),
        ];
        let rows = participants_of(&seats, &players(), GameStatus::Waiting);
        assert_eq!(rows[0].display_name, "Bob");
        assert_eq!(rows[0].player_id, None, "nobody holds it yet");
        assert_eq!(rows[0].addressee_id.as_deref(), Some("bob"));
        assert_eq!(
            rows[0].invitation_status,
            Some(SeatInvitationStatus::Pending)
        );
        assert_eq!(rows[1].display_name, "Open seat");
        assert_eq!(rows[2].invited_email.as_deref(), Some("carol@example.org"));
    }

    #[test]
    fn a_declined_or_withdrawn_seat_is_rejected_and_still_names_who_said_no() {
        let seats = [
            seat(2, 2, Some("bob"), SeatStateDto::Declined { address: None }),
            seat(3, 3, None, SeatStateDto::Withdrawn),
        ];
        let rows = participants_of(&seats, &players(), GameStatus::Waiting);
        assert_eq!(
            rows[0].invitation_status,
            Some(SeatInvitationStatus::Rejected)
        );
        assert_eq!(rows[0].player_id, None);
        assert_eq!(rows[0].addressee_id.as_deref(), Some("bob"));
        assert_eq!(
            rows[1].invitation_status,
            Some(SeatInvitationStatus::Rejected)
        );
    }

    #[test]
    fn a_departed_seat_and_every_seat_of_an_aborted_game_read_as_resigned() {
        let seats = [
            seat(
                0,
                0,
                Some("alice"),
                SeatStateDto::Departed {
                    how: wire::DepartureDto::Resigned,
                },
            ),
            seat(1, 1, Some("bob"), SeatStateDto::Playing),
        ];
        let active = participants_of(&seats, &players(), GameStatus::Active);
        assert_eq!([active[0].resigned, active[1].resigned], [true, false]);
        let aborted = participants_of(&seats, &players(), GameStatus::Aborted);
        assert!(aborted.iter().all(|row| row.resigned));
    }

    #[test]
    fn seats_come_in_turn_order_and_only_the_visible_rack_has_tiles() {
        let mut first = seat(5, 1, Some("bob"), SeatStateDto::Playing);
        first.rack = Some(SeatRackDto::Hidden { count: 7 });
        let mut second = seat(4, 0, Some("alice"), SeatStateDto::Playing);
        second.rack = Some(SeatRackDto::Visible {
            tiles: RackDto {
                counts: vec![1, 2],
                blanks: 1,
            },
        });
        let game = wire::GameStateDto {
            id: "g".to_string(),
            version: 3,
            turn: 1,
            status: GameStatus::Active,
            creator_player_id: "alice".to_string(),
            variant: "official".to_string(),
            language: "sowpods".to_string(),
            board_layout: "official".to_string(),
            current_seat: 0,
            winner_seat: None,
            final_bonus_seat: None,
            final_bonus_points: None,
            bag_count: 86,
            move_time_limit_seconds: 0,
            turn_started_at: 0,
            seats: vec![first, second],
            board: Vec::new(),
            moves: Vec::new(),
            messages: Vec::new(),
            players: players(),
        };
        let read = game_from_dto(&game);
        assert_eq!(read.participants[0].seat_id, 4);
        assert_eq!(read.participants[1].seat_id, 5);
        assert_eq!(read.racks[0].counts, vec![1, 2]);
        assert!(
            read.racks[1].counts.is_empty(),
            "another's rack has no tiles"
        );
        assert_eq!(read.bag_count, 86);
        assert_eq!(seat_id_of(&read, 1), Some(5));
        assert_eq!(viewers_seat(&read.participants, Some("bob")), Some(5));
    }

    #[test]
    fn the_open_seats_join_the_list_once_and_never_for_a_game_already_in_it() {
        let open = |game: &str| wire::OpenSeatDto {
            game_id: game.to_string(),
            seat: 1,
            creator: player("alice", "Alice", None),
            variant: "official".to_string(),
            seats_filled: 1,
            seats_total: 2,
            created_at: 10,
        };
        let listed = wire::GameSummaryDto {
            id: "mine".to_string(),
            status: GameStatus::Waiting,
            variant: "official".to_string(),
            current_seat: 0,
            seats: Vec::new(),
            players: Vec::new(),
            last_activity_at: 5,
            move_time_limit_seconds: 0,
            turn_started_at: 0,
            relationship: wire::GameRelationship::Participant,
            invitation_seat: None,
            last_message_received_at: None,
        };
        let list = list_from_dtos(&[listed], &[open("mine"), open("theirs")]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "theirs", "newest first");
        assert_eq!(list[0].relationship, GameRelationship::InvitedOpen);
        assert_eq!(
            list[0].invitation,
            Some(SeatInvitation {
                game_id: "theirs".to_string(),
                seat: 1
            })
        );
        assert_eq!(list[1].relationship, GameRelationship::Participant);
    }

    #[test]
    fn a_link_reads_live_only_where_the_visitor_can_still_use_it() {
        use api::InvitationStatus as Status;
        let read = |preview| preview_from_dto(preview).status;
        assert_eq!(
            read(wire::InvitationPreviewDto::Open {
                inviter: "Alice".to_string(),
                invited_email: None,
                game_id: "g".to_string(),
                variant: "official".to_string(),
                seats_filled: 1,
                seats_total: 2,
            }),
            Status::Pending
        );
        assert_eq!(
            read(wire::InvitationPreviewDto::Spent {
                inviter: "Alice".to_string()
            }),
            Status::Accepted
        );
        assert_eq!(
            read(wire::InvitationPreviewDto::Started {
                inviter: "Alice".to_string()
            }),
            Status::Cancelled
        );
    }

    #[test]
    fn a_state_frame_becomes_the_game_and_a_removal_names_it() {
        let removed = frame_from_text(r#"{"kind":"game_removed","game_id":"g1"}"#).unwrap();
        assert_eq!(removed, Frame::Removed("g1".to_string()));
        let seats = frame_from_text(r#"{"kind":"seats","seats":[]}"#).unwrap();
        assert_eq!(seats, Frame::Other);
        assert!(frame_from_text("not json").is_err());
    }

    #[test]
    fn the_seat_to_accept_after_a_claim_is_the_one_that_names_the_visitor() {
        let open = SeatStateDto::Invited {
            invitation: InvitationDto::Open,
        };
        let yours = SeatStateDto::Invited {
            invitation: InvitationDto::Email {
                addressee_id: Some("bob".to_string()),
                address: None,
            },
        };
        let mut game = wire::GameStateDto {
            id: "g".to_string(),
            version: 1,
            turn: 0,
            status: GameStatus::Waiting,
            creator_player_id: "alice".to_string(),
            variant: "official".to_string(),
            language: "sowpods".to_string(),
            board_layout: "official".to_string(),
            current_seat: 0,
            winner_seat: None,
            final_bonus_seat: None,
            final_bonus_points: None,
            bag_count: 0,
            move_time_limit_seconds: 0,
            turn_started_at: 0,
            seats: vec![seat(1, 1, None, open), seat(2, 2, None, yours)],
            board: Vec::new(),
            moves: Vec::new(),
            messages: Vec::new(),
            players: players(),
        };
        assert_eq!(seat_to_accept(&game, "bob"), Some(2));
        assert_eq!(seat_to_accept(&game, "carol"), Some(1), "an open seat");
        game.seats.clear();
        assert_eq!(seat_to_accept(&game, "bob"), None);
    }
}
