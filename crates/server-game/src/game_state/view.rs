//! **The game as one viewer may see it** (71-05, *The interface layer*):
//! [`GameSession::view_for`] builds `game-wire`'s [`GameView`], the one place
//! the server decides what a viewer is shown. It only leaves things out: a
//! `GameView` has no place for the bag, another seat's rack, an invitation's
//! ID, or an address the viewer may not read.
//!
//! The rules, each proved in `app/tests_event_stream.rs`:
//!
//! - **Racks**: a seat's tiles to its holder alone, to a holder of two seats
//!   for both; every other rack is [`SeatRack::Hidden`] with its count, which
//!   is public.
//! - **Chat**: to whoever may post it ([`GameSession::may_chat`], GAME-12): the
//!   creator, the addressee of an invited seat while the game is not over and
//!   the player of a seat that is claimed, playing or departed; nobody else.
//! - **Invitations**: as [`Seat::invitation_seen_by`] says: a seat by name to
//!   everybody, an email seat's addressee to that account alone and its typed
//!   address to the creator alone, for a declined seat too, an open seat
//!   neither.
//! - **Players**: [`GameView::players`] names only the accounts the view
//!   itself shows, so an addressee kept from the viewer is not named either.
//!
//! The viewer is an account, or nobody. A viewer who is neither a participant,
//! the creator nor the addressee of an invited seat is shown what the creator
//! who holds no seat is shown; callers refuse such a viewer before they ask
//! ([`resolve_viewer_access`]), and the event stream does
//! ([`super::super::app`]'s `updates_for`).

use std::collections::HashMap;

use game_wire::{
    ChatContent as ViewChatContent, ChatMessage, FinalBonus, GameId, GameStatus, GameView,
    MoveKind, MoveRecord, PlayerId, PlayerRef, SeatRack, SeatState as ViewSeatState, SeatView,
    Variant,
};
use rules_shared::Position;

use super::{ChatContent, GameSession, SeatState, ViewerAccess, resolve_viewer_access};

/// Who a view is built for: an account. A bot's seat is held by the bot's
/// account, so a bot is shown what any account holding that seat is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Viewer {
    Account(PlayerId),
}

impl From<&PlayerId> for Viewer {
    fn from(account: &PlayerId) -> Self {
        Viewer::Account(account.clone())
    }
}

impl Viewer {
    /// The viewer's tier in `game` as it now stands; `Rejected` where the
    /// account has no place in it.
    pub fn access(&self, game: &GameSession) -> ViewerAccess {
        match self {
            Viewer::Account(account) => resolve_viewer_access(game, Some(account.0.as_str())),
        }
    }
}

/// What a game shows of each account it mentions: the display name and the
/// rating, looked up when a view is built and never copied into the game
/// (71-05, *The interface layer*). The caller reads them from Accounts and
/// Ratings.
#[derive(Debug, Clone, Default)]
pub struct PlayerLookup(HashMap<PlayerId, PlayerRef>);

impl PlayerLookup {
    pub fn insert(&mut self, player: PlayerRef) {
        self.0.insert(player.id.clone(), player);
    }

    fn get(&self, id: &PlayerId) -> Option<&PlayerRef> {
        self.0.get(id)
    }
}

impl GameSession {
    /// Every account the game mentions, for the caller that builds a
    /// [`PlayerLookup`]: the creator, each seat's player, each invitation's
    /// addressee and each chat message's author. A superset of what any one
    /// view shows.
    pub fn mentioned_players(&self) -> Vec<PlayerId> {
        let mut mentioned: Vec<PlayerId> = Vec::new();
        let mut add = |id: &PlayerId| {
            if !mentioned.contains(id) {
                mentioned.push(id.clone());
            }
        };
        if let Some(creator) = &self.creator_player_id {
            add(&PlayerId(creator.clone()));
        }
        for seat in &self.seats {
            if let Some(player) = &seat.player {
                add(player);
            }
            if let SeatState::Invited {
                addressee: Some(addressee),
                ..
            } = &seat.state
            {
                add(addressee);
            }
        }
        for message in &self.messages {
            if let ChatContent::Posted { player_id, .. } = &message.content {
                add(&PlayerId(player_id.clone()));
            }
        }
        mentioned
    }

    /// The game as `viewer` may see it. `None` where the game's variant is one
    /// this build does not know, which no game the server loads has.
    ///
    /// The viewer's tier is resolved here, from the game as it now stands,
    /// not carried from when a stream opened: the start renumbers the seats,
    /// and a viewer's tier follows their seat.
    pub fn view_for(&self, viewer: Option<&PlayerId>, players: &PlayerLookup) -> Option<GameView> {
        self.view_as(viewer.map(Viewer::from).as_ref(), players)
    }

    /// [`view_for`](Self::view_for) for any kind of viewer: what a bot's seat
    /// is shown is what an account in that seat would be.
    pub fn view_as(&self, viewer: Option<&Viewer>, players: &PlayerLookup) -> Option<GameView> {
        let variant = Variant::new(&self.variant)?;
        let viewer = viewer.map(|Viewer::Account(account)| account);
        let viewer_is_creator = viewer
            .is_some_and(|viewer| self.creator_player_id.as_deref() == Some(viewer.0.as_str()));

        let seats: Vec<SeatView> = self
            .seats
            .iter()
            .map(|seat| SeatView {
                id: seat.id,
                number: seat.number,
                // A seat the account holds, or one named for it by name, shows
                // it. A declined or withdrawn email seat keeps the addressee on
                // the seat for the game's own sake, and shows it to that
                // account alone: until accepted, the creator sees the address
                // and never the account behind it (INV-6).
                player: seat.player.clone().filter(|player| {
                    seat.holder().is_some()
                        || matches!(seat.invitation, Some(super::Invitation::ByName { .. }))
                        || viewer.is_some_and(|viewer| viewer == player)
                }),
                state: match &seat.state {
                    SeatState::Invited { .. } => ViewSeatState::Invited(
                        seat.invitation_seen_by(viewer, viewer_is_creator)
                            // A seat with no recorded way of being filled is
                            // shown as one anybody may take, which names nobody.
                            .unwrap_or(game_wire::Invitation::Open),
                    ),
                    SeatState::Claimed => ViewSeatState::Claimed,
                    SeatState::Declined => ViewSeatState::Declined {
                        address: seat
                            .invited_email()
                            .filter(|_| viewer_is_creator)
                            .map(str::to_string),
                    },
                    SeatState::Withdrawn => ViewSeatState::Withdrawn,
                    SeatState::Playing { rack, score } => ViewSeatState::Playing {
                        rack: if viewer.is_some() && seat.holder() == viewer.map(|v| v.0.as_str()) {
                            SeatRack::Visible(*rack)
                        } else {
                            SeatRack::Hidden(rack.count())
                        },
                        score: *score,
                    },
                    SeatState::Departed { score, how } => ViewSeatState::Departed {
                        score: *score,
                        how: *how,
                    },
                },
            })
            .collect();

        // Chat is read by whoever may post it (GAME-12).
        let may_chat = viewer.is_some_and(|viewer| self.may_chat(viewer));
        let messages: Vec<ChatMessage> = if may_chat {
            self.messages
                .iter()
                .map(|record| ChatMessage {
                    id: record.id.clone(),
                    created_at: record.created_at,
                    content: match &record.content {
                        ChatContent::Posted {
                            player_id, body, ..
                        } => ViewChatContent::Posted {
                            player: PlayerId(player_id.clone()),
                            body: body.clone(),
                        },
                        ChatContent::EditionChanged { variant } => {
                            ViewChatContent::EditionChanged {
                                variant: variant.clone(),
                            }
                        }
                        ChatContent::MoveTimeLimitChanged {
                            move_time_limit_seconds,
                        } => ViewChatContent::MoveTimeLimitChanged {
                            move_time_limit_seconds: *move_time_limit_seconds,
                        },
                    },
                })
                .collect()
        } else {
            Vec::new()
        };

        let creator = PlayerId(self.creator_player_id.clone().unwrap_or_default());

        let mut shown: Vec<PlayerId> = Vec::new();
        let mut show = |id: &PlayerId| {
            if !shown.contains(id) {
                shown.push(id.clone());
            }
        };
        if !creator.0.is_empty() {
            show(&creator);
        }
        for seat in &seats {
            if let Some(player) = &seat.player {
                show(player);
            }
            if let ViewSeatState::Invited(invitation) = &seat.state {
                match invitation {
                    game_wire::Invitation::ByName { addressee } => show(addressee),
                    game_wire::Invitation::Email {
                        addressee: Some(addressee),
                        ..
                    } => show(addressee),
                    game_wire::Invitation::Email {
                        addressee: None, ..
                    }
                    | game_wire::Invitation::Open => {}
                }
            }
        }
        for message in &messages {
            if let ViewChatContent::Posted { player, .. } = &message.content {
                show(player);
            }
        }
        let players = shown
            .iter()
            .filter_map(|id| players.get(id).cloned())
            .collect();

        Some(GameView {
            game_id: GameId(self.id.clone()),
            version: self.version,
            turn: self.turn,
            status: match self.status {
                api::GameStatus::Waiting => GameStatus::Waiting,
                api::GameStatus::Active => GameStatus::Active,
                api::GameStatus::Finished => GameStatus::Finished,
                api::GameStatus::Aborted => GameStatus::Aborted,
            },
            creator,
            variant,
            language: self.language.clone(),
            board_layout: self.board_layout.clone(),
            current_seat: self.current_seat,
            winner_seat: self.winner_seat,
            final_bonus: match (self.final_bonus_seat, self.final_bonus_points) {
                (Some(seat), Some(points)) => Some(FinalBonus { seat, points }),
                _ => None,
            },
            bag_count: u16::try_from(self.bag.len()).unwrap_or(u16::MAX),
            move_time_limit_seconds: self.move_time_limit_seconds,
            turn_started_at: self.turn_started_at,
            seats,
            board: self.state.board,
            moves: self.moves.iter().filter_map(move_record_for_view).collect(),
            messages,
            players,
        })
    }
}

/// One move of the history as the wire has it. A record that is not a turn of
/// play (the abort, whoever made it, which the game's status and the log
/// already say) has no kind on the wire and is left out.
fn move_record_for_view(record: &super::MoveRecord) -> Option<MoveRecord> {
    let kind = match record.move_type.as_str() {
        "place" => MoveKind::Place,
        "pass" => MoveKind::Pass,
        "exchange" => MoveKind::Exchange,
        "resign" => MoveKind::Resign,
        "force_resign" => MoveKind::ForceResign,
        "timeout" => MoveKind::Timeout,
        "rack_adjustment" => MoveKind::RackAdjustment,
        _ => return None,
    };
    Some(MoveRecord {
        number: record.move_number,
        seat: record.seat_number,
        kind,
        main_word: record.main_word.clone(),
        score_delta: record.score_delta,
        positions: record
            .positions
            .iter()
            .map(|p| Position::new(p.x, p.y))
            .collect(),
        elapsed_us: record.elapsed_us,
    })
}
