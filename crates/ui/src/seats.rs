//! How the screens show a seat, and the list of games.
//!
//! A game's own view and its row in the list say the same things of a seat in
//! two shapes: `game_wire::SeatView`, and the `SeatDto` of `GET /games`, which
//! never carries a rack. Both are read here into one [`SeatRow`], so the two
//! cannot come to show a seat differently.

use std::collections::HashMap;

use api::game::{
    GameRelationship, GameSummaryDto, InvitationDto, OpenSeatDto, PlayerRefDto, SeatDto,
    SeatStateDto,
};
use api::settings::MINIMUM_SEATS;
use game_wire::{
    ChatContent, GameId, GameMessage, GameStatus, GameView, Invitation, MoveKind, MoveRecord,
    PlayerId, SeatId, SeatRack, SeatState, SeatView,
};

use crate::edition_label::edition_label;
use crate::time_format::time_limit_label;

const OPEN_SEAT_NAME: &str = "Open seat";
const EMAIL_SEAT_NAME: &str = "Invited by email";
/// A seat declined or withdrawn, whose player nobody may be told.
const SPENT_SEAT_NAME: &str = "Closed seat";

/// How a bot's account is named, which no person's may be (docs/4.2.5
/// *Display names*).
const BOT_SUFFIX: &str = " (bot)";

/// What a bot's account is called without the ending that says it is one, or
/// `None` for a person's. In any case, as the server finds an account by name.
pub(crate) fn bot_name(name: &str) -> Option<&str> {
    let (bot, suffix) = name.split_at_checked(name.len().checked_sub(BOT_SUFFIX.len())?)?;
    suffix.eq_ignore_ascii_case(BOT_SUFFIX).then_some(bot)
}

/// Where a seat has got to, as the roster shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// Its invitation is waiting for an answer: from this player, or, where it
    /// names nobody the viewer may know, `None`.
    Invited(Option<PlayerId>),
    /// Anybody may take it.
    Open,
    /// The player asked said no.
    Declined,
    /// Taken back by the creator or given up by its player. The server does not
    /// say which.
    Withdrawn,
    Claimed,
    Playing,
    /// Its player has left the game.
    Departed,
}

/// One seat, as a screen shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SeatRow {
    pub id: SeatId,
    /// The turn order.
    pub number: u8,
    pub name: String,
    pub is_bot: bool,
    /// The seat's player, a spent seat's included.
    pub player: Option<PlayerId>,
    pub standing: Standing,
    pub score: i32,
    /// How many tiles it holds, which is public (GAME-14).
    pub tiles: Option<u8>,
    pub rating: Option<f64>,
}

impl SeatRow {
    /// The name without the mark a bot's account carries, for where the seat
    /// is shown as a bot some other way.
    pub fn unmarked_name(&self) -> &str {
        bot_name(&self.name).unwrap_or(&self.name)
    }

    /// Whether this player holds it: they claimed it, and it was not given up.
    pub fn is_held_by(&self, viewer: Option<&PlayerId>) -> bool {
        viewer.is_some()
            && self.player.as_ref() == viewer
            && matches!(
                self.standing,
                Standing::Claimed | Standing::Playing | Standing::Departed
            )
    }

    /// Whether its invitation is this player's to answer.
    pub fn invites(&self, viewer: Option<&PlayerId>) -> bool {
        viewer.is_some()
            && matches!(&self.standing, Standing::Invited(addressee) if addressee.as_ref() == viewer)
    }

    /// Declined or withdrawn: nobody will hold it.
    pub fn is_spent(&self) -> bool {
        matches!(self.standing, Standing::Declined | Standing::Withdrawn)
    }

    pub fn is_held(&self) -> bool {
        matches!(
            self.standing,
            Standing::Claimed | Standing::Playing | Standing::Departed
        )
    }
}

/// What a game shows of the people it mentions.
type People = HashMap<PlayerId, (String, Option<f64>)>;

fn row(
    id: SeatId,
    number: u8,
    player: Option<PlayerId>,
    standing: Standing,
    address: Option<String>,
    people: &People,
) -> SeatRow {
    let shown = match &standing {
        Standing::Invited(addressee) => addressee.as_ref(),
        _ => player.as_ref(),
    };
    let person = shown.and_then(|id| people.get(id));
    // Only the creator is sent the address they typed, and they are not told
    // whose it is (INV-6), so an address and a name never compete.
    let name = address
        .or_else(|| person.map(|(name, _)| name.clone()))
        .unwrap_or_else(|| {
            match standing {
                Standing::Invited(_) => EMAIL_SEAT_NAME,
                Standing::Declined | Standing::Withdrawn => SPENT_SEAT_NAME,
                _ => OPEN_SEAT_NAME,
            }
            .to_string()
        });
    let rating = person.and_then(|(_, rating)| *rating);
    SeatRow {
        id,
        number,
        is_bot: bot_name(&name).is_some(),
        name,
        rating: matches!(
            standing,
            Standing::Claimed | Standing::Playing | Standing::Departed
        )
        .then_some(rating)
        .flatten(),
        player,
        standing,
        score: 0,
        tiles: None,
    }
}

/// The seats of the open game, in turn order.
pub fn seats_of(view: &GameView) -> Vec<SeatRow> {
    let people: People = view
        .players
        .iter()
        .map(|p| (p.id.clone(), (p.display_name.clone(), p.current_rating)))
        .collect();
    let mut rows: Vec<SeatRow> = view
        .seats
        .iter()
        .map(|seat| seat_of(seat, &people))
        .collect();
    rows.sort_by_key(|row| row.number);
    rows
}

fn seat_of(seat: &SeatView, people: &People) -> SeatRow {
    let (standing, address) = match &seat.state {
        SeatState::Invited(Invitation::ByName { addressee }) => {
            (Standing::Invited(Some(addressee.clone())), None)
        }
        SeatState::Invited(Invitation::Email { addressee, address }) => {
            (Standing::Invited(addressee.clone()), address.clone())
        }
        SeatState::Invited(Invitation::Open) => (Standing::Open, None),
        SeatState::Claimed => (Standing::Claimed, None),
        SeatState::Declined { address } => (Standing::Declined, address.clone()),
        SeatState::Withdrawn => (Standing::Withdrawn, None),
        SeatState::Playing { .. } => (Standing::Playing, None),
        SeatState::Departed { .. } => (Standing::Departed, None),
    };
    let mut row = row(
        seat.id,
        seat.number,
        seat.player.clone(),
        standing,
        address,
        people,
    );
    if let SeatState::Playing { rack, score } = &seat.state {
        row.score = *score;
        row.tiles = Some(match rack {
            SeatRack::Visible(rack) => rack.count(),
            SeatRack::Hidden(count) => *count,
        });
    }
    if let SeatState::Departed { score, .. } = &seat.state {
        row.score = *score;
    }
    row
}

fn seat_of_dto(seat: &SeatDto, people: &People) -> SeatRow {
    let player = |id: &String| PlayerId(id.clone());
    let (standing, address) = match &seat.state {
        SeatStateDto::Invited { invitation } => match invitation {
            InvitationDto::ByName { addressee_id } => {
                (Standing::Invited(Some(player(addressee_id))), None)
            }
            InvitationDto::Email {
                addressee_id,
                address,
            } => (
                Standing::Invited(addressee_id.as_ref().map(player)),
                address.clone(),
            ),
            InvitationDto::Open => (Standing::Open, None),
        },
        SeatStateDto::Claimed => (Standing::Claimed, None),
        SeatStateDto::Declined { address } => (Standing::Declined, address.clone()),
        SeatStateDto::Withdrawn => (Standing::Withdrawn, None),
        SeatStateDto::Playing => (Standing::Playing, None),
        SeatStateDto::Departed { .. } => (Standing::Departed, None),
    };
    SeatRow {
        score: seat.score.unwrap_or(0),
        ..row(
            SeatId(seat.id),
            seat.number,
            seat.player_id.as_ref().map(player),
            standing,
            address,
            people,
        )
    }
}

/// Names that tell the seats of one game apart: a player holding two seats has
/// the turn-order number after their name.
fn distinct_names(seats: &[SeatRow]) -> Vec<String> {
    seats
        .iter()
        .map(|seat| {
            let shared = seats.iter().filter(|other| other.name == seat.name).count() > 1;
            if shared {
                format!("{} {}", seat.name, seat.number + 1)
            } else {
                seat.name.clone()
            }
        })
        .collect()
}

/// The seats' names as the screens show them, by turn order: told apart where
/// one player has two, and without the mark a bot's account carries.
pub fn short_names(seats: &[SeatRow]) -> Vec<String> {
    let unmarked: Vec<SeatRow> = seats
        .iter()
        .map(|seat| SeatRow {
            name: seat.unmarked_name().to_string(),
            ..seat.clone()
        })
        .collect();
    distinct_names(&unmarked)
}

/// What the start is still waiting for, in words, or `None` where it would be
/// accepted (GAME-3). A spent seat is dropped by the start, so it holds nothing
/// back and counts for nothing.
pub fn start_waits_for(seats: &[SeatRow]) -> Option<String> {
    let staying = seats.iter().filter(|seat| !seat.is_spent());
    if staying.clone().any(|seat| !seat.is_held()) {
        Some("Waiting for every seat to be filled".to_string())
    } else if staying.count() < MINIMUM_SEATS {
        Some(format!("A game needs at least {MINIMUM_SEATS} seats"))
    } else {
        None
    }
}

/// What a move did, for the line under the board.
pub fn describe(record: &MoveRecord, name: &str) -> String {
    match record.kind {
        MoveKind::Place => format!(
            "{name} played {} for {}",
            record.main_word.as_deref().unwrap_or(""),
            record.score_delta
        ),
        MoveKind::Pass => format!("{name} passed"),
        MoveKind::Exchange => format!("{name} exchanged tiles"),
        MoveKind::Resign => format!("{name} resigned"),
        MoveKind::ForceResign => format!("{name} was resigned by the game's creator"),
        MoveKind::Timeout => format!("{name} was retired for exceeding the move time limit"),
        MoveKind::RackAdjustment => {
            format!("{name}'s rack was adjusted by {}", record.score_delta)
        }
    }
}

/// The seat a player may take from the game's row in the list: theirs to
/// answer. `None` where they have two, which are answered in the game's own
/// list of seats.
pub fn only_invitation(seats: &[SeatRow], viewer: Option<&PlayerId>) -> Option<SeatId> {
    let mut invited = seats.iter().filter(|seat| seat.invites(viewer));
    match (invited.next(), invited.next()) {
        (Some(seat), None) => Some(seat.id),
        _ => None,
    }
}

/// Whether the player is a member of the game (GAME-15), who may watch it and
/// chat in it. An invitation gives membership only while it can still be
/// answered.
pub fn is_member(view: &GameView, viewer: Option<&PlayerId>) -> bool {
    viewer == Some(&view.creator)
        || seats_of(view).iter().any(|seat| {
            seat.is_held_by(viewer) || (view.status == GameStatus::Waiting && seat.invites(viewer))
        })
}

/// The messages that take a game off a player's list, or none while they are
/// not done with it: a member may once it is over, and an inactive participant,
/// whose every seat has left it, sooner (DEL-5). A creator hides the game
/// itself, which takes their own seats with it. Anybody else hides each seat
/// they have in it.
pub fn hide_messages(view: &GameView, viewer: &PlayerId) -> Vec<GameMessage> {
    let is_over = view.status.is_over();
    if view.creator == *viewer {
        return if is_over {
            vec![GameMessage::Hide { seat: None }]
        } else {
            Vec::new()
        };
    }
    let theirs: Vec<SeatRow> = seats_of(view)
        .into_iter()
        .filter(|seat| seat.is_held_by(Some(viewer)) || seat.invites(Some(viewer)))
        .collect();
    if !is_over
        && theirs
            .iter()
            .any(|seat| seat.standing != Standing::Departed)
    {
        return Vec::new();
    }
    theirs
        .into_iter()
        .map(|seat| GameMessage::Hide {
            seat: Some(seat.id),
        })
        .collect()
}

/// Whether all the player has in the game is an invitation still to answer.
pub fn is_only_invited(view: &GameView, viewer: Option<&PlayerId>) -> bool {
    let seats = seats_of(view);
    viewer != Some(&view.creator)
        && seats.iter().any(|seat| seat.invites(viewer))
        && !seats.iter().any(|seat| seat.is_held_by(viewer))
}

/// What may be done to a whole game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameButton {
    Start,
    /// *Remove Game* before the start.
    CallOff,
    Abort,
    /// *Remove Game* once the player is done with it.
    Hide,
}

/// The buttons a player is shown for a game (71-07, *Setting up a game*).
pub fn game_buttons(view: &GameView, viewer: &PlayerId) -> Vec<GameButton> {
    match view.status {
        GameStatus::Waiting if view.creator == *viewer => {
            vec![GameButton::Start, GameButton::CallOff]
        }
        GameStatus::Active if view.creator == *viewer => vec![GameButton::Abort],
        _ if hide_messages(view, viewer).is_empty() => Vec::new(),
        _ => vec![GameButton::Hide],
    }
}

/// What a player may do about one seat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeatOffers {
    pub accept: bool,
    pub decline: bool,
    /// The creator takes the seat out, their own included.
    pub remove: bool,
    pub withdraw: bool,
    pub force_resign: bool,
}

pub fn seat_offers(
    seat: &SeatRow,
    status: GameStatus,
    viewer: Option<&PlayerId>,
    is_creator: bool,
) -> SeatOffers {
    let is_theirs = seat.is_held_by(viewer);
    match status {
        GameStatus::Waiting => {
            let is_invited = seat.invites(viewer);
            // The creator adds a seat of their own rather than taking an open one.
            let is_open = viewer.is_some() && !is_creator && seat.standing == Standing::Open;
            SeatOffers {
                accept: is_invited || is_open,
                decline: is_invited,
                remove: is_creator && !seat.is_spent(),
                withdraw: is_theirs && !is_creator,
                force_resign: false,
            }
        }
        GameStatus::Active => SeatOffers {
            force_resign: is_creator && !is_theirs && seat.standing == Standing::Playing,
            ..SeatOffers::default()
        },
        GameStatus::Finished | GameStatus::Aborted => SeatOffers::default(),
    }
}

/// How a game that was ended without a result is named, which the status alone
/// does not say: the start drops every seat that is not then played, so one with
/// none that was played never started (GAME-1).
pub fn aborted_label(seats: &[SeatRow]) -> &'static str {
    let was_played =
        |seat: &SeatRow| matches!(seat.standing, Standing::Playing | Standing::Departed);
    if seats.iter().any(was_played) {
        "Aborted"
    } else {
        "Called off"
    }
}

/// An entry of the chat from the game itself, or `None` for one that is not.
pub fn said_by_the_game(content: &ChatContent) -> Option<String> {
    match content {
        ChatContent::EditionChanged { variant } => {
            Some(format!("Edition changed to {}", edition_label(variant)))
        }
        ChatContent::MoveTimeLimitChanged {
            move_time_limit_seconds,
        } => Some(format!(
            "Time limit changed to {}",
            time_limit_label(*move_time_limit_seconds)
        )),
        ChatContent::Posted { .. } | ChatContent::Unknown => None,
    }
}

// ----- the list -------------------------------------------------------------

/// One game in the player's list.
#[derive(Debug, Clone, PartialEq)]
pub struct GameRow {
    pub id: GameId,
    pub status: GameStatus,
    pub variant: String,
    pub seats: Vec<SeatRow>,
    pub last_activity_at: i64,
    pub relationship: GameRelationship,
    pub last_message_received_at: Option<i64>,
}

/// One seat anybody may take (GAME-10).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenSeatRow {
    pub game: GameId,
    pub seat: SeatId,
    pub creator: String,
    pub variant: String,
    pub seats_filled: u8,
    pub seats_total: u8,
    pub created_at: i64,
}

/// What the games panel lists.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GameList {
    pub games: Vec<GameRow>,
    pub open_seats: Vec<OpenSeatRow>,
}

impl GameList {
    /// The server lists the seats anybody may take apart from the player's
    /// games. One in a game they are already listed in is left out here: it is
    /// in that game's own seats.
    pub fn new(games: &[GameSummaryDto], open_seats: &[OpenSeatDto]) -> Self {
        Self {
            games: games.iter().map(game_row).collect(),
            open_seats: open_seats
                .iter()
                .filter(|open| !games.iter().any(|game| game.id == open.game_id))
                .map(|open| OpenSeatRow {
                    game: GameId(open.game_id.clone()),
                    seat: SeatId(open.seat),
                    creator: open.creator.display_name.clone(),
                    variant: open.variant.clone(),
                    seats_filled: open.seats_filled,
                    seats_total: open.seats_total,
                    created_at: open.created_at,
                })
                .collect(),
        }
    }
}

fn game_row(game: &GameSummaryDto) -> GameRow {
    let people: People = game
        .players
        .iter()
        .map(|p: &PlayerRefDto| {
            (
                PlayerId(p.id.clone()),
                (p.display_name.clone(), p.current_rating),
            )
        })
        .collect();
    let mut seats: Vec<SeatRow> = game
        .seats
        .iter()
        .map(|seat| seat_of_dto(seat, &people))
        .collect();
    seats.sort_by_key(|seat| seat.number);
    GameRow {
        id: GameId(game.id.clone()),
        status: match game.status {
            api::GameStatus::Waiting => GameStatus::Waiting,
            api::GameStatus::Active => GameStatus::Active,
            api::GameStatus::Finished => GameStatus::Finished,
            api::GameStatus::Aborted => GameStatus::Aborted,
        },
        variant: game.variant.clone(),
        seats,
        last_activity_at: game.last_activity_at,
        relationship: game.relationship,
        last_message_received_at: game.last_message_received_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_views::*;
    use game_wire::Departure;

    fn seat(number: u8, holder: Option<&str>, state: SeatState) -> SeatView {
        SeatView {
            id: SeatId(u32::from(number) + 10),
            number,
            player: holder.map(player),
            state,
        }
    }

    fn invited(invitation: Invitation) -> SeatState {
        SeatState::Invited(invitation)
    }

    /// A game before its start, with a seat in each state it can have.
    fn waiting() -> GameView {
        let mut game = view("g", 1);
        game.status = GameStatus::Waiting;
        game.seats = vec![
            seat(0, Some(ALICE), SeatState::Claimed),
            seat(1, Some("greedy"), SeatState::Claimed),
            seat(
                2,
                None,
                invited(Invitation::ByName {
                    addressee: player("bob"),
                }),
            ),
            seat(
                3,
                None,
                invited(Invitation::Email {
                    addressee: None,
                    address: Some("b@example.test".to_string()),
                }),
            ),
            seat(
                4,
                None,
                invited(Invitation::Email {
                    addressee: None,
                    address: None,
                }),
            ),
            seat(5, None, invited(Invitation::Open)),
            seat(6, Some("bob"), SeatState::Declined { address: None }),
            seat(7, None, SeatState::Withdrawn),
            // By its link, which names nobody.
            seat(
                8,
                None,
                SeatState::Declined {
                    address: Some("c@example.test".to_string()),
                },
            ),
        ];
        game.players = [
            (ALICE, "Alice"),
            ("greedy", "greedy-v1 (bot)"),
            ("bob", "Bob"),
        ]
        .iter()
        .map(|(id, name)| game_wire::PlayerRef {
            id: player(id),
            display_name: name.to_string(),
            current_rating: Some(1500.0),
        })
        .collect();
        game
    }

    #[test]
    fn a_seat_shows_who_it_is_for_as_far_as_the_viewer_may_know() {
        let rows = seats_of(&waiting());
        let shown: Vec<(&str, bool, bool)> = rows
            .iter()
            .map(|row| (row.name.as_str(), row.is_bot, row.rating.is_some()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Alice", false, true),
                ("greedy-v1 (bot)", true, true),
                // Who has only been asked is not rated here.
                ("Bob", false, false),
                // Only the creator is sent the address.
                ("b@example.test", false, false),
                ("Invited by email", false, false),
                ("Open seat", false, false),
                ("Bob", false, false),
                // Nor is anybody told whose a closed seat was.
                ("Closed seat", false, false),
                ("c@example.test", false, false),
            ]
        );
        assert_eq!(rows[5].standing, Standing::Open);
        assert_eq!(rows[6].standing, Standing::Declined);
        assert_eq!(rows[7].standing, Standing::Withdrawn);
        assert_eq!(rows[1].unmarked_name(), "greedy-v1");
    }

    #[test]
    fn a_seat_in_play_shows_its_score_and_how_many_tiles_it_holds() {
        let mut game = view("g", 1);
        add(&mut game, record(1, MoveKind::Place, 12));
        game.seats.push(seat(
            2,
            Some("carol"),
            SeatState::Departed {
                score: 5,
                how: Departure::Resigned,
            },
        ));
        let shown: Vec<(i32, Option<u8>)> = seats_of(&game)
            .iter()
            .map(|row| (row.score, row.tiles))
            .collect();
        assert_eq!(shown, [(0, Some(6)), (12, Some(7)), (5, None)]);
    }

    #[test]
    fn seats_are_in_turn_order_and_named_apart() {
        let mut game = view("g", 1);
        game.seats.insert(0, playing(2, ALICE, SeatRack::Hidden(7)));
        let rows = seats_of(&game);
        assert_eq!(rows.iter().map(|r| r.number).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(short_names(&rows), ["alice 1", "bot", "alice 3"]);
    }

    #[test]
    fn the_start_waits_for_every_seat_and_for_enough_of_them() {
        let all = waiting();
        for (name, keep, ready) in [
            ("held and spent", &[0, 1, 6, 7][..], true),
            ("one invited by name", &[0, 2], false),
            ("one invited by email", &[0, 4], false),
            ("one open", &[0, 5], false),
            ("one held and the rest spent", &[0, 6, 7], false),
        ] {
            let seats: Vec<SeatRow> = seats_of(&all)
                .into_iter()
                .filter(|row| keep.contains(&row.number))
                .collect();
            assert_eq!(start_waits_for(&seats).is_none(), ready, "{name}");
        }
    }

    #[test]
    fn a_seat_is_held_or_offered_to_one_player() {
        let mut game = waiting();
        let (alice, bob) = (player(ALICE), player("bob"));
        let rows = seats_of(&game);
        let of = |test: &dyn Fn(&SeatRow) -> bool| -> Vec<u8> {
            rows.iter().filter(|r| test(r)).map(|r| r.number).collect()
        };
        assert_eq!(of(&|r| r.is_held_by(Some(&alice))), [0]);
        // A seat they declined is not one they hold.
        assert_eq!(of(&|r| r.is_held_by(Some(&bob))), [0u8; 0]);
        assert_eq!(of(&|r| r.is_held_by(None)), [0u8; 0]);
        assert_eq!(of(&|r| r.invites(Some(&bob))), [2]);
        // An invitation that names nobody is not a signed-out visitor's.
        assert_eq!(of(&|r| r.invites(None)), [0u8; 0]);

        assert_eq!(only_invitation(&rows, Some(&bob)), Some(SeatId(12)));
        assert_eq!(only_invitation(&rows, Some(&alice)), None);
        game.seats[4].state = invited(Invitation::ByName {
            addressee: bob.clone(),
        });
        assert_eq!(only_invitation(&seats_of(&game), Some(&bob)), None);
    }

    #[test]
    fn a_game_that_is_over_is_hidden_by_every_way_a_player_is_in_it() {
        let mut game = view("g", 1);
        game.status = GameStatus::Finished;
        game.seats.push(playing(2, "bot", SeatRack::Hidden(0)));
        let hide = |seat| GameMessage::Hide { seat };
        assert_eq!(hide_messages(&game, &player(ALICE)), [hide(None)]);
        assert_eq!(
            hide_messages(&game, &player("bot")),
            [hide(Some(SeatId(2))), hide(Some(SeatId(3)))]
        );
        assert_eq!(hide_messages(&game, &player("carol")), []);
    }

    /// DEL-5: a game in play may be hidden by an inactive participant alone.
    #[test]
    fn a_game_in_play_is_hidden_only_by_somebody_who_has_left_it() {
        let left = |number| {
            let departed = SeatState::Departed {
                score: 0,
                how: Departure::Resigned,
            };
            seat(number, Some("carol"), departed)
        };
        let carol = player("carol");
        let mut game = view("g", 1);
        game.seats.push(left(2));
        let hide = GameMessage::Hide {
            seat: Some(SeatId(12)),
        };
        assert_eq!(hide_messages(&game, &carol), [hide]);
        for playing_on in [ALICE, "bot"] {
            assert_eq!(hide_messages(&game, &player(playing_on)), []);
        }
        game.seats.push(playing(3, "carol", SeatRack::Hidden(7)));
        assert_eq!(hide_messages(&game, &carol), [], "one seat still plays");
        game.seats.pop();
        game.creator = carol.clone();
        assert_eq!(
            hide_messages(&game, &carol),
            [],
            "a creator stays to the end"
        );
    }

    /// 71-07's table of buttons, for everybody who may be shown a game.
    #[test]
    fn the_buttons_say_what_may_be_done_to_the_game_now() {
        use GameButton::{Abort, CallOff, Hide, Start};
        let left = |number, who| {
            let state = SeatState::Departed {
                score: 0,
                how: Departure::Resigned,
            };
            seat(number, Some(who), state)
        };
        // Bob is invited, Alice and the bot have joined, and Dan made the game
        // and holds no seat.
        let mut waiting = waiting();
        waiting.creator = player("dan");
        let mut in_play = view("g", 1);
        in_play.creator = player("dan");
        in_play.seats.push(left(2, "carol"));
        let ended = |status, of: &GameView| GameView {
            status,
            ..of.clone()
        };
        let none: &[GameButton] = &[];
        for (game, who, expected) in [
            (&waiting, "dan", &[Start, CallOff][..]),
            (&waiting, ALICE, none),
            (&waiting, "bob", none),
            (&in_play, "dan", &[Abort]),
            (&in_play, ALICE, none),
            (&in_play, "carol", &[Hide]),
            (&ended(GameStatus::Finished, &in_play), "dan", &[Hide]),
            (&ended(GameStatus::Finished, &in_play), ALICE, &[Hide]),
            (&ended(GameStatus::Finished, &in_play), "carol", &[Hide]),
            (&ended(GameStatus::Aborted, &in_play), "dan", &[Hide]),
            (&ended(GameStatus::Aborted, &in_play), ALICE, &[Hide]),
            (&ended(GameStatus::Aborted, &waiting), "dan", &[Hide]),
            (&ended(GameStatus::Aborted, &waiting), ALICE, &[Hide]),
        ] {
            assert_eq!(
                game_buttons(game, &player(who)),
                expected,
                "{who} of a game {:?}",
                game.status
            );
        }
        // The creator's are the same with a seat, and with one that has left.
        for seats in [
            vec![playing(0, "dan", SeatRack::Hidden(7))],
            vec![left(0, "dan")],
        ] {
            in_play.seats = seats;
            assert_eq!(game_buttons(&in_play, &player("dan")), [Abort]);
        }
        waiting.creator = player(ALICE);
        assert_eq!(game_buttons(&waiting, &player(ALICE)), [Start, CallOff]);
    }

    #[test]
    fn a_seat_is_offered_only_what_the_player_may_do_about_it() {
        let game = waiting();
        let rows = seats_of(&game);
        let offered = |status, who: &str, is_creator, of: fn(SeatOffers) -> bool| -> Vec<u8> {
            let who = player(who);
            rows.iter()
                .filter(|row| of(seat_offers(row, status, Some(&who), is_creator)))
                .map(|row| row.number)
                .collect()
        };
        let none = [0u8; 0];
        let waiting = GameStatus::Waiting;
        // Bob is asked by name, and may take the open seat as anybody may.
        assert_eq!(offered(waiting, "bob", false, |o| o.accept), [2, 5]);
        assert_eq!(offered(waiting, "bob", false, |o| o.decline), [2]);
        assert_eq!(offered(waiting, "bob", false, |o| o.withdraw), none);
        assert_eq!(offered(waiting, ALICE, false, |o| o.withdraw), [0]);
        assert_eq!(offered(waiting, ALICE, false, |o| o.remove), none);
        // The creator removes any seat not already spent, their own too.
        assert_eq!(offered(waiting, ALICE, true, |o| o.accept), none);
        assert_eq!(offered(waiting, ALICE, true, |o| o.withdraw), none);
        assert_eq!(
            offered(waiting, ALICE, true, |o| o.remove),
            [0, 1, 2, 3, 4, 5]
        );
        // Called off, nothing is left to answer.
        for who in ["bob", ALICE] {
            for is_creator in [false, true] {
                let any = |o| o != SeatOffers::default();
                assert_eq!(offered(GameStatus::Aborted, who, is_creator, any), none);
            }
        }
        for row in seats_of(&view("g", 1)) {
            let of = |is_creator| {
                seat_offers(&row, GameStatus::Active, Some(&player(ALICE)), is_creator).force_resign
            };
            assert_eq!((of(true), of(false)), (row.number == 1, false));
        }
    }

    #[test]
    fn a_game_that_never_started_was_called_off_and_one_played_was_aborted() {
        let mut played = view("g", 1);
        assert_eq!(aborted_label(&seats_of(&played)), "Aborted");
        for seat in &mut played.seats {
            seat.state = SeatState::Departed {
                score: 3,
                how: Departure::TimedOut,
            };
        }
        assert_eq!(aborted_label(&seats_of(&played)), "Aborted");
        assert_eq!(aborted_label(&seats_of(&waiting())), "Called off");
        assert_eq!(aborted_label(&[]), "Called off");
    }

    #[test]
    fn a_change_of_terms_is_said_in_words_and_nothing_else_is_the_games_own() {
        let edition = ChatContent::EditionChanged {
            variant: "north_american".to_string(),
        };
        let limit = ChatContent::MoveTimeLimitChanged {
            move_time_limit_seconds: 2 * 24 * 3600,
        };
        assert_eq!(
            said_by_the_game(&edition),
            Some(format!(
                "Edition changed to {}",
                edition_label("north_american")
            ))
        );
        assert_eq!(
            said_by_the_game(&limit).as_deref(),
            Some("Time limit changed to 2 days")
        );
        let posted = ChatContent::Posted {
            player: player(ALICE),
            body: "hi".to_string(),
        };
        for entry in [posted, ChatContent::Unknown] {
            assert_eq!(said_by_the_game(&entry), None);
        }
    }

    #[test]
    fn a_player_only_invited_holds_no_seat_and_did_not_make_the_game() {
        let mut game = waiting();
        assert!(is_only_invited(&game, Some(&player("bob"))));
        assert!(!is_only_invited(&game, Some(&player(ALICE))));
        assert!(!is_only_invited(&game, None));
        game.creator = player("bob");
        assert!(!is_only_invited(&game, Some(&player("bob"))));
        game.creator = player("dan");
        game.seats.push(seat(9, Some("bob"), SeatState::Claimed));
        assert!(!is_only_invited(&game, Some(&player("bob"))));
    }

    /// GAME-15's *member*, for each way there is of being one.
    #[test]
    fn a_member_holds_a_seat_made_the_game_or_may_still_answer() {
        let mut game = waiting();
        game.creator = player("dan");
        let is = |game: &GameView, who: &str| is_member(game, Some(&player(who)));
        for (who, expected) in [
            ("dan", true),
            (ALICE, true),
            ("bob", true),
            ("carol", false),
        ] {
            assert_eq!(is(&game, who), expected, "{who}");
        }
        assert!(!is_member(&game, None));
        // An abort cancels his invitation, and he declined the other seat.
        game.status = GameStatus::Aborted;
        assert!(!is(&game, "bob"));
        assert!(is(&game, ALICE));
    }

    #[test]
    fn every_kind_of_move_is_said_in_words() {
        let mut word = record(0, MoveKind::Place, 14);
        word.main_word = Some("CAT".to_string());
        assert_eq!(describe(&word, "Al"), "Al played CAT for 14");
        for (kind, said) in [
            (MoveKind::Pass, "Al passed"),
            (MoveKind::Exchange, "Al exchanged tiles"),
            (MoveKind::Resign, "Al resigned"),
            (
                MoveKind::ForceResign,
                "Al was resigned by the game's creator",
            ),
            (
                MoveKind::Timeout,
                "Al was retired for exceeding the move time limit",
            ),
        ] {
            assert_eq!(describe(&record(0, kind, 0), "Al"), said);
        }
    }

    #[test]
    fn an_open_seat_is_listed_once_and_a_listed_game_reads_as_the_open_one_does() {
        let alice = PlayerRefDto {
            id: ALICE.to_string(),
            display_name: "Alice".to_string(),
            current_rating: None,
        };
        let dto = |id, player_id: Option<&str>, state| SeatDto {
            id,
            number: id as u8,
            player_id: player_id.map(str::to_string),
            state,
            rack: None,
            score: None,
        };
        let game = GameSummaryDto {
            id: "mine".to_string(),
            status: api::GameStatus::Waiting,
            variant: "official".to_string(),
            current_seat: 0,
            seats: vec![
                dto(
                    1,
                    None,
                    SeatStateDto::Invited {
                        invitation: InvitationDto::Open,
                    },
                ),
                dto(0, Some(ALICE), SeatStateDto::Claimed),
            ],
            players: vec![alice.clone()],
            last_activity_at: 0,
            move_time_limit_seconds: 60,
            turn_started_at: 0,
            relationship: GameRelationship::Participant,
            invitation_seat: None,
            last_message_received_at: None,
        };
        let open = |game: &str| OpenSeatDto {
            game_id: game.to_string(),
            seat: 1,
            creator: alice.clone(),
            variant: "official".to_string(),
            seats_filled: 1,
            seats_total: 2,
            created_at: 0,
        };
        let list = GameList::new(&[game], &[open("mine"), open("theirs")]);
        let names: Vec<&str> = list.games[0]
            .seats
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, ["Alice", "Open seat"]);
        let listed: Vec<&str> = list.open_seats.iter().map(|o| o.game.0.as_str()).collect();
        assert_eq!(listed, ["theirs"]);
    }
}
