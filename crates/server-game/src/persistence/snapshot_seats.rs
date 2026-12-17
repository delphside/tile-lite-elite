//! The seats in `games.snapshot_json`, in both shapes the column holds.
//!
//! **`schema_version`** is a field of the snapshot (71-08, *So that this is the
//! last deletion*), read before anything else. A snapshot with none is the
//! shape written before it existed, which kept a flat `participants` list;
//! version 1 keeps `seats`. A reader has one deserialiser per version it still
//! accepts, and a version it does not know is an error naming the version.
//! Saving always writes the newest.

use api::{GameStatus, SeatKind};
use game_wire::{Departure, PlayerId, SeatId};
use rules_shared::Rack;
use serde::{Deserialize, Serialize};

use crate::game_state::{
    Invitation, InvitationId, MoveRecord, Seat, SeatState, unsent_invitation_id,
};
use crate::persistence::InvitationRecord;

/// The `schema_version` this code writes.
pub(super) const SCHEMA_VERSION: u32 = 1;

/// A seat as `schema_version` 1 stores it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedSeat {
    id: u32,
    number: u8,
    player: Option<String>,
    invitation: Option<PersistedInvitation>,
    state: PersistedSeatState,
    #[serde(default)]
    hidden_by_player: bool,
    #[serde(default)]
    reminder_sent_turn: Option<i64>,
    kind: SeatKind,
    display_name: String,
    #[serde(default)]
    engine_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PersistedInvitation {
    ByName { player: String },
    ByEmail { email: String },
    Open,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PersistedSeatState {
    Invited {
        id: String,
        #[serde(default)]
        addressee: Option<String>,
    },
    Claimed,
    Declined,
    Withdrawn,
    Playing {
        rack: Rack,
        score: i32,
    },
    Departed {
        score: i32,
        how: PersistedDeparture,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PersistedDeparture {
    Resigned,
    ForceResigned,
    TimedOut,
}

impl From<PersistedDeparture> for Departure {
    fn from(how: PersistedDeparture) -> Self {
        match how {
            PersistedDeparture::Resigned => Departure::Resigned,
            PersistedDeparture::ForceResigned => Departure::ForceResigned,
            PersistedDeparture::TimedOut => Departure::TimedOut,
        }
    }
}

impl From<Departure> for PersistedDeparture {
    fn from(how: Departure) -> Self {
        match how {
            Departure::Resigned => PersistedDeparture::Resigned,
            Departure::ForceResigned => PersistedDeparture::ForceResigned,
            Departure::TimedOut => PersistedDeparture::TimedOut,
        }
    }
}

impl From<&Seat> for PersistedSeat {
    fn from(seat: &Seat) -> Self {
        Self {
            id: seat.id.0,
            number: seat.number,
            player: seat.player.as_ref().map(|player| player.0.clone()),
            invitation: seat.invitation.as_ref().map(|invitation| match invitation {
                Invitation::ByName { player } => PersistedInvitation::ByName {
                    player: player.0.clone(),
                },
                Invitation::ByEmail { email } => PersistedInvitation::ByEmail {
                    email: email.clone(),
                },
                Invitation::Open => PersistedInvitation::Open,
            }),
            state: match &seat.state {
                SeatState::Invited { id, addressee } => PersistedSeatState::Invited {
                    id: id.0.clone(),
                    addressee: addressee.as_ref().map(|player| player.0.clone()),
                },
                SeatState::Claimed => PersistedSeatState::Claimed,
                SeatState::Declined => PersistedSeatState::Declined,
                SeatState::Withdrawn => PersistedSeatState::Withdrawn,
                SeatState::Playing { rack, score } => PersistedSeatState::Playing {
                    rack: *rack,
                    score: *score,
                },
                SeatState::Departed { score, how } => PersistedSeatState::Departed {
                    score: *score,
                    how: (*how).into(),
                },
            },
            hidden_by_player: seat.hidden_by_player,
            reminder_sent_turn: seat.reminder_sent_turn,
            kind: seat.kind.clone(),
            display_name: seat.display_name.clone(),
            engine_id: seat.engine_id.clone(),
        }
    }
}

impl From<PersistedSeat> for Seat {
    fn from(seat: PersistedSeat) -> Self {
        Self {
            id: SeatId(seat.id),
            number: seat.number,
            player: seat.player.map(PlayerId),
            invitation: seat.invitation.map(|invitation| match invitation {
                PersistedInvitation::ByName { player } => Invitation::ByName {
                    player: PlayerId(player),
                },
                PersistedInvitation::ByEmail { email } => Invitation::ByEmail { email },
                PersistedInvitation::Open => Invitation::Open,
            }),
            state: match seat.state {
                PersistedSeatState::Invited { id, addressee } => SeatState::Invited {
                    id: InvitationId(id),
                    addressee: addressee.map(PlayerId),
                },
                PersistedSeatState::Claimed => SeatState::Claimed,
                PersistedSeatState::Declined => SeatState::Declined,
                PersistedSeatState::Withdrawn => SeatState::Withdrawn,
                PersistedSeatState::Playing { rack, score } => SeatState::Playing { rack, score },
                PersistedSeatState::Departed { score, how } => SeatState::Departed {
                    score,
                    how: how.into(),
                },
            },
            hidden_by_player: seat.hidden_by_player,
            reminder_sent_turn: seat.reminder_sent_turn,
            kind: seat.kind,
            display_name: seat.display_name,
            engine_id: seat.engine_id,
        }
    }
}

/// A seat as the snapshot held it before `schema_version` existed: one flat
/// record, whatever the seat's state, with `resigned` for a seat that left.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct LegacyParticipant {
    seat_number: u8,
    kind: SeatKind,
    display_name: String,
    player_id: Option<String>,
    engine_id: Option<String>,
    score: i32,
    rack: Rack,
    resigned: bool,
    #[serde(default)]
    removed_by_player: bool,
    #[serde(default)]
    invited_email: Option<String>,
    #[serde(default)]
    reminder_sent_turn: Option<i64>,
}

/// What a legacy snapshot says about the game, which the seats' states are
/// read against.
pub(super) struct LegacyGame<'a> {
    pub game_id: &'a str,
    pub status: GameStatus,
    /// `turn_number` as the old code wrote it: 1 or more once the game had
    /// started, its start having made it 1. The code today leaves it at 0 until
    /// the first turn, but it writes no snapshot of this shape.
    pub turn: i64,
    pub moves: &'a [MoveRecord],
    /// The game's `game_invitations` rows, which say what the old snapshot
    /// did not: who a named seat was for, and how each unclaimed seat's
    /// invitation ended.
    pub invitations: &'a [InvitationRecord],
    /// The display name of each player a `rejected` row names, by player ID,
    /// for the one check a row needs before it is believed ([`seats_from_legacy`]).
    pub player_names: &'a std::collections::HashMap<String, String>,
}

/// Reads the old flat seats into the model. The old seat said less than the
/// new one does, so where it did not say, this chooses what the game as a
/// whole implies:
///
/// - **Seat ids** are the old seat numbers, which were the only name a seat
///   had.
/// - **A game not started**: a seat with a player, or an engine, is `Claimed`;
///   a human seat with none is read from its latest `game_invitations` row
///   (keyed by the seat's number, which is the id given here):
///   - *pending*: `Invited`, under the row's ID, `ByName` and addressed to the
///     row's player where it names one, otherwise `ByEmail` where it kept the
///     address and `Open`. A pending row is always live, so it wins over any
///     other row of the seat;
///   - *rejected*: `Declined`, naming the player who said no, but only where
///     the row's player is called what the seat is. A row is keyed by the
///     seat's number, and the old code removed a seat by deleting it and
///     shifting the rest down while a rejected row stayed where it was, so a
///     row can describe a seat that is gone and be found under another's
///     number;
///   - *cancelled*: ignored. The old code wrote it only when a seat was
///     removed, so it describes a seat that no longer exists, whatever now
///     holds its number;
///   - otherwise (no row, or one that does not belong to the seat), a seat the
///     creator staged and never sent: `Invited` as a pending one, `ByEmail`
///     where it kept the address and `Open` otherwise, under an ID derived
///     from the game and the seat.
/// - **A game started**: a seat that left is `Departed`, how it left read from
///   the move that recorded it (no such move: resigned); any other is
///   `Playing`. An aborted game's seats all carried `resigned`, which said
///   nothing about each one, so there only a seat with an exit move on record
///   is `Departed`.
pub(super) fn seats_from_legacy(game: &LegacyGame<'_>, old: Vec<LegacyParticipant>) -> Vec<Seat> {
    let started = game.turn >= 1;
    old.into_iter()
        .enumerate()
        .map(|(index, p)| {
            let exit = game
                .moves
                .iter()
                .rev()
                .find(|record| {
                    record.seat_number == p.seat_number
                        && matches!(
                            record.move_type.as_str(),
                            "resign" | "force_resign" | "timeout"
                        )
                })
                .map(|record| match record.move_type.as_str() {
                    "timeout" => Departure::TimedOut,
                    "force_resign" => Departure::ForceResigned,
                    _ => Departure::Resigned,
                });
            let has_left = if game.status == GameStatus::Aborted {
                exit.is_some()
            } else {
                p.resigned
            };
            let unclaimed_human = p.kind == SeatKind::Human && p.player_id.is_none();
            let kept_address = p
                .invited_email
                .clone()
                .map(|email| Invitation::ByEmail { email });
            let seat_rows = || {
                game.invitations
                    .iter()
                    .filter(|row| row.seat_id == SeatId(index as u32))
            };
            let pending_row = seat_rows()
                .filter(|row| row.status == "pending")
                .max_by_key(|row| row.created_at);
            let declined_row = seat_rows()
                .filter(|row| row.status == "rejected")
                .filter(|row| {
                    row.invited_player_id
                        .as_ref()
                        .and_then(|player| game.player_names.get(player))
                        .is_some_and(|name| {
                            crate::display_name::fold_display_name(name)
                                == crate::display_name::fold_display_name(&p.display_name)
                        })
                })
                .max_by_key(|row| row.created_at);
            let latest_row = pending_row.or(declined_row);
            let (state, invitation, player) = if !started && unclaimed_human {
                let row_player = latest_row
                    .and_then(|row| row.invited_player_id.clone())
                    .map(PlayerId);
                let unnamed = || match &p.invited_email {
                    Some(email) => Invitation::ByEmail {
                        email: email.clone(),
                    },
                    None => Invitation::Open,
                };
                match latest_row.map(|row| row.status.as_str()) {
                    Some("rejected") => (SeatState::Declined, Some(unnamed()), row_player),
                    Some("pending") => match row_player {
                        Some(named) => (
                            SeatState::Invited {
                                id: InvitationId(latest_row.expect("a row").id.clone()),
                                addressee: Some(named.clone()),
                            },
                            Some(Invitation::ByName {
                                player: named.clone(),
                            }),
                            Some(named),
                        ),
                        None => (
                            SeatState::Invited {
                                id: InvitationId(latest_row.expect("a row").id.clone()),
                                addressee: None,
                            },
                            Some(unnamed()),
                            None,
                        ),
                    },
                    _ => (
                        SeatState::Invited {
                            id: unsent_invitation_id(game.game_id, SeatId(index as u32)),
                            addressee: None,
                        },
                        Some(unnamed()),
                        None,
                    ),
                }
            } else if !started {
                (
                    SeatState::Claimed,
                    kept_address,
                    p.player_id.clone().map(PlayerId),
                )
            } else if has_left {
                (
                    SeatState::Departed {
                        score: p.score,
                        how: exit.unwrap_or(Departure::Resigned),
                    },
                    kept_address,
                    p.player_id.clone().map(PlayerId),
                )
            } else {
                (
                    SeatState::Playing {
                        rack: p.rack,
                        score: p.score,
                    },
                    kept_address,
                    p.player_id.clone().map(PlayerId),
                )
            };
            // A decline hides the seat from its player now, as it did not then.
            let hidden_by_player = p.removed_by_player || matches!(state, SeatState::Declined);
            Seat {
                id: SeatId(index as u32),
                number: p.seat_number,
                player,
                invitation,
                state,
                hidden_by_player,
                reminder_sent_turn: p.reminder_sent_turn,
                kind: p.kind,
                display_name: p.display_name,
                engine_id: p.engine_id,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    //! Both shapes of the seats in a snapshot, and the versions around them.

    use super::*;
    use crate::game_state::{GameCommand, GameSession};
    use crate::persistence::{
        session_from_snapshot_json, session_from_snapshot_json_with, snapshot_json,
    };
    use game_wire::GameMessage;
    use rules_shared::VariantRules;
    use serde_json::{Value, json};

    const NOW: i64 = 1_800_000_000;

    fn game_with_every_kind_of_seat() -> GameSession {
        let mut game = GameSession::new(
            "snap".to_string(),
            vec![
                Seat::claimed(
                    Some(PlayerId("alice".into())),
                    "Alice".into(),
                    SeatKind::Human,
                    None,
                ),
                Seat::invited(Invitation::Open, "Open seat".into()),
                Seat::invited(
                    Invitation::ByEmail {
                        email: "e@example.com".into(),
                    },
                    "Eve".into(),
                ),
                Seat::invited(
                    Invitation::ByName {
                        player: PlayerId("bob".into()),
                    },
                    "Bob".into(),
                ),
                Seat::claimed(
                    None,
                    "Greedy".into(),
                    SeatKind::Engine,
                    Some("greedy-v1".into()),
                ),
            ],
            Some("alice".to_string()),
            3,
            VariantRules::official(),
            3600,
        );
        let sender = PlayerId("alice".into());
        let withdraw = |game: &mut GameSession, seat| {
            game.apply(
                GameCommand::sent_by(sender.clone(), GameMessage::SeatWithdrawn { seat }),
                NOW,
            )
            .unwrap();
        };
        withdraw(&mut game, SeatId(2));
        game.seats_mut()[3].state = SeatState::Declined;
        game
    }

    fn seats_of(json: &str) -> Vec<Seat> {
        session_from_snapshot_json(json).unwrap().seats().to_vec()
    }

    #[test]
    fn a_session_with_every_state_of_seat_round_trips_through_the_newest_version() {
        let game = game_with_every_kind_of_seat();
        let json = snapshot_json(&game);
        assert_eq!(
            serde_json::from_str::<Value>(&json).unwrap()["schema_version"],
            1
        );
        let loaded = session_from_snapshot_json(&json).unwrap();
        assert_eq!(loaded.seats(), game.seats());
        assert_eq!(loaded.version(), game.version());
        // Saved again, it says the same.
        assert_eq!(snapshot_json(&loaded), json);
    }

    #[test]
    fn a_started_game_round_trips_its_playing_and_departed_seats() {
        let mut game = GameSession::new(
            "snap2".to_string(),
            ["alice", "bob", "carol"]
                .iter()
                .map(|p| {
                    Seat::claimed(
                        Some(PlayerId(p.to_string())),
                        p.to_string(),
                        SeatKind::Human,
                        None,
                    )
                })
                .collect(),
            Some("alice".to_string()),
            3,
            VariantRules::official(),
            3600,
        );
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Resign { seat: 2 }),
            NOW,
        )
        .unwrap();
        let loaded = session_from_snapshot_json(&snapshot_json(&game)).unwrap();
        assert_eq!(loaded.seats(), game.seats());
        assert!(matches!(
            loaded.seats()[2].state,
            SeatState::Departed {
                how: Departure::Resigned,
                ..
            }
        ));
        assert!(loaded.seats()[0].is_playing());
    }

    /// The seats as the code wrote them before `schema_version`: what an old
    /// database holds. Built by hand from that shape's fields, on top of a
    /// snapshot of the same game.
    fn old_shape(game: &GameSession, participants: Value) -> String {
        let mut value: Value = serde_json::from_str(&snapshot_json(game)).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("schema_version");
        object.remove("seats");
        object.insert("participants".to_string(), participants);
        // The old code's start made `turn_number` 1, which is how the loader
        // reads a game as started; the code today leaves a started game's
        // `turn` at 0 until the first turn is taken.
        if game.started_at.is_some() {
            object.insert("turn_number".to_string(), json!(game.turn() + 1));
        }
        value.to_string()
    }

    fn old_participant(number: u8, kind: &str, player: Option<&str>, resigned: bool) -> Value {
        json!({
            "seat_number": number, "kind": kind, "display_name": format!("Seat {number}"),
            "player_id": player, "engine_id": null, "score": 12,
            "rack": {"counts": vec![0u8; 26], "blanks": 0}, "resigned": resigned,
        })
    }

    #[test]
    fn a_snapshot_with_no_schema_version_loads_a_waiting_game_as_the_old_code_wrote_it() {
        let game = GameSession::new(
            "old1".to_string(),
            vec![Seat::claimed(None, "x".into(), SeatKind::Human, None); 3],
            Some("alice".to_string()),
            3,
            VariantRules::official(),
            3600,
        );
        let mut email = old_participant(2, "human", None, false);
        email["invited_email"] = json!("e@example.com");
        email["removed_by_player"] = json!(true);
        let json = old_shape(
            &game,
            json!([
                old_participant(0, "human", Some("alice"), false),
                old_participant(1, "human", None, false),
                email,
            ]),
        );

        let seats = seats_of(&json);

        assert_eq!(seats.len(), 3);
        assert_eq!(
            seats.iter().map(|s| (s.id, s.number)).collect::<Vec<_>>(),
            vec![(SeatId(0), 0), (SeatId(1), 1), (SeatId(2), 2)]
        );
        assert_eq!(seats[0].state, SeatState::Claimed);
        assert_eq!(seats[0].holder(), Some("alice"));
        assert!(matches!(
            seats[1].state,
            SeatState::Invited {
                addressee: None,
                ..
            }
        ));
        assert_eq!(seats[1].invitation, Some(Invitation::Open));
        assert_eq!(seats[2].invited_email(), Some("e@example.com"));
        assert!(seats[2].hidden_by_player);
        // Its invitation ID is stable across loads, so a load changes nothing.
        assert_eq!(seats_of(&json), seats);
        // And the loaded game is a game: it saves in the newest shape.
        let again = snapshot_json(&session_from_snapshot_json(&json).unwrap());
        assert_eq!(
            serde_json::from_str::<Value>(&again).unwrap()["schema_version"],
            1
        );
    }

    #[test]
    fn a_snapshot_with_no_schema_version_loads_a_game_in_play_with_how_each_seat_left() {
        let mut game = GameSession::new(
            "old2".to_string(),
            vec![Seat::claimed(None, "x".into(), SeatKind::Human, None); 4],
            Some("alice".to_string()),
            3,
            VariantRules::official(),
            3600,
        );
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        for (seat, kind) in [(1u8, "resign"), (2, "timeout")] {
            game.moves.push(crate::game_state::MoveRecord {
                move_number: seat as i64,
                seat_number: seat,
                move_type: kind.to_string(),
                main_word: None,
                score_delta: 0,
                description: String::new(),
                positions: vec![],
                elapsed_us: None,
            });
        }
        let json = old_shape(
            &game,
            json!([
                old_participant(0, "human", Some("alice"), false),
                old_participant(1, "human", Some("bob"), true),
                old_participant(2, "human", Some("carol"), true),
                old_participant(3, "engine", None, false),
            ]),
        );

        let seats = seats_of(&json);

        assert!(matches!(
            seats[0].state,
            SeatState::Playing { score: 12, .. }
        ));
        assert_eq!(
            seats[1].state,
            SeatState::Departed {
                score: 12,
                how: Departure::Resigned
            }
        );
        assert_eq!(
            seats[2].state,
            SeatState::Departed {
                score: 12,
                how: Departure::TimedOut
            }
        );
        assert!(seats[3].is_playing(), "an engine's seat is in play");
        assert_eq!(seats[3].holder(), None);
    }

    #[test]
    fn an_old_aborted_games_seats_are_not_all_read_as_departed() {
        let mut game = GameSession::new(
            "old3".to_string(),
            vec![Seat::claimed(None, "x".into(), SeatKind::Human, None); 2],
            Some("alice".to_string()),
            3,
            VariantRules::official(),
            3600,
        );
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Abort),
            NOW,
        )
        .unwrap();
        // The old abort marked every seat resigned, whoever had left.
        let json = old_shape(
            &game,
            json!([
                old_participant(0, "human", Some("alice"), true),
                old_participant(1, "human", Some("bob"), true),
            ]),
        );
        let seats = seats_of(&json);
        assert!(seats.iter().all(Seat::is_playing), "{seats:?}");
    }

    fn row(
        id: &str,
        seat: u32,
        status: &str,
        player: Option<&str>,
        created_at: i64,
    ) -> InvitationRecord {
        InvitationRecord {
            id: id.to_string(),
            game_id: "old3".to_string(),
            invited_player_id: player.map(str::to_string),
            inviting_player_id: "alice".to_string(),
            seat_id: SeatId(seat),
            status: status.to_string(),
            created_at,
            responded_at: None,
            invited_email: None,
        }
    }

    fn names_of(names: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
        names
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect()
    }

    /// Three waiting seats of an old game: its creator's, and two nobody holds.
    fn old_game_with_two_unclaimed_seats() -> String {
        let game = GameSession::new(
            "old3".to_string(),
            vec![Seat::claimed(None, "x".into(), SeatKind::Human, None); 3],
            Some("alice".to_string()),
            3,
            VariantRules::official(),
            3600,
        );
        old_shape(
            &game,
            json!([
                old_participant(0, "human", Some("alice"), false),
                old_participant(1, "human", None, false),
                old_participant(2, "human", None, false),
            ]),
        )
    }

    /// The old code removed a seat by deleting it and shifting the seats after
    /// it down, cancelling the removed seat's row where it was and leaving the
    /// rest alone; the rows of the seats that shifted moved with them.
    #[test]
    fn a_removed_seats_cancelled_row_does_not_describe_the_seat_that_took_its_number() {
        // Bob's seat was 1 and Carol's 2; Bob's was removed, so Carol's seat is
        // now 1 and her row with it, beside Bob's cancelled one.
        let json = old_game_with_two_unclaimed_seats();
        let rows = [
            row("bob", 1, "cancelled", Some("bob"), 10),
            row("carol", 1, "pending", Some("carol"), 11),
        ];
        let seats = session_from_snapshot_json_with(&json, &rows, &names_of(&[]))
            .unwrap()
            .seats()
            .to_vec();
        assert_eq!(
            seats[1].state,
            SeatState::Invited {
                id: InvitationId("carol".into()),
                addressee: Some(PlayerId("carol".into())),
            },
            "a pending row is live, whatever else is under the number"
        );

        // Cancelled alone, and a seat added later at the number: a seat nobody
        // has been sent anything for, not a withdrawn one naming Bob.
        let seats = session_from_snapshot_json_with(&json, &rows[..1], &names_of(&[]))
            .unwrap()
            .seats()
            .to_vec();
        assert_eq!(
            seats[1].pending_invitation(),
            Some(&InvitationId("old3-seat-1".into()))
        );
        assert_eq!(seats[1].player, None);
        assert!(!seats[1].is_spent());
    }

    #[test]
    fn a_rejected_row_is_believed_only_for_the_seat_called_what_its_player_is() {
        let json = old_game_with_two_unclaimed_seats();
        // Dave said no at seat 2 and his seat was removed; a seat added later
        // at number 2 is called "Seat 2".
        let rows = [row("no", 2, "rejected", Some("dave"), 10)];

        let stale =
            session_from_snapshot_json_with(&json, &rows, &names_of(&[("dave", "Dave")])).unwrap();
        assert_eq!(
            stale.seats()[2].state,
            SeatState::Invited {
                id: InvitationId("old3-seat-2".into()),
                addressee: None,
            }
        );
        assert_eq!(stale.seats()[2].player, None, "it does not name Dave");

        let genuine =
            session_from_snapshot_json_with(&json, &rows, &names_of(&[("dave", "seat 2")]))
                .unwrap();
        assert_eq!(genuine.seats()[2].state, SeatState::Declined);
        assert!(
            genuine.seats()[2].hidden_by_player,
            "a declined seat is hidden from its player, as a decline hides it now"
        );
        assert_eq!(genuine.seats()[2].player, Some(PlayerId("dave".into())));

        // A player nobody could name (the account is gone) is not believed.
        let unknown = session_from_snapshot_json_with(&json, &rows, &names_of(&[])).unwrap();
        assert!(!unknown.seats()[2].is_spent());
    }

    /// 71-08: an old database's seats are read against the rows keyed by the
    /// seat's old number, which is the id the seat is given, so no row is
    /// rewritten and none is lost.
    #[test]
    fn an_old_waiting_game_reads_each_unclaimed_seat_from_its_latest_invitation_row() {
        let game = GameSession::new(
            "old3".to_string(),
            vec![Seat::claimed(None, "x".into(), SeatKind::Human, None); 6],
            Some("alice".to_string()),
            3,
            VariantRules::official(),
            3600,
        );
        let mut email = old_participant(2, "human", None, false);
        email["invited_email"] = json!("e@example.com");
        let json = old_shape(
            &game,
            json!([
                old_participant(0, "human", Some("alice"), false),
                old_participant(1, "human", None, false),
                email,
                old_participant(3, "human", None, false),
                old_participant(4, "human", None, false),
                old_participant(5, "human", None, false),
            ]),
        );
        let rows = [
            row("named", 1, "pending", Some("bob"), 10),
            row("emailed", 2, "pending", None, 10),
            // Said no, then was sent again: the latest row is the live one.
            row("said-no", 3, "rejected", Some("carol"), 10),
            row("again", 3, "pending", Some("carol"), 20),
            row("withdrawn", 4, "cancelled", None, 10),
            // Seat 5 was staged and never sent: no row.
        ];

        let seats =
            session_from_snapshot_json_with(&json, &rows, &names_of(&[("carol", "Seat 3")]))
                .unwrap()
                .seats()
                .to_vec();

        assert_eq!(
            seats[1].state,
            SeatState::Invited {
                id: InvitationId("named".into()),
                addressee: Some(PlayerId("bob".into())),
            }
        );
        assert_eq!(
            seats[1].invitation,
            Some(Invitation::ByName {
                player: PlayerId("bob".into())
            })
        );
        assert_eq!(seats[1].player, Some(PlayerId("bob".into())));
        assert_eq!(
            seats[2].state,
            SeatState::Invited {
                id: InvitationId("emailed".into()),
                addressee: None,
            }
        );
        assert_eq!(seats[2].invited_email(), Some("e@example.com"));
        assert_eq!(
            seats[3].pending_invitation(),
            Some(&InvitationId("again".into()))
        );
        assert_eq!(seats[3].player, Some(PlayerId("carol".into())));
        // A cancelled row is the record of a seat that was removed, and says
        // nothing of the seat now at its number.
        assert_eq!(
            seats[4].pending_invitation(),
            Some(&InvitationId("old3-seat-4".into()))
        );
        assert!(!seats[4].is_spent());
        assert_eq!(
            seats[5].pending_invitation(),
            Some(&InvitationId("old3-seat-5".into())),
            "a seat never sent keeps the ID derived for it"
        );
        assert_eq!(seats[5].invitation, Some(Invitation::Open));

        // A rejected row alone spends the seat and keeps who said no.
        let declined = session_from_snapshot_json_with(
            &json,
            &[rows[2].clone()],
            &names_of(&[("carol", "Seat 3")]),
        )
        .unwrap();
        assert_eq!(declined.seats()[3].state, SeatState::Declined);
        assert_eq!(declined.seats()[3].player, Some(PlayerId("carol".into())));
        assert_eq!(declined.seats()[3].holder(), None);
    }

    /// Rows say nothing about a game in play, or about a snapshot that already
    /// holds each seat's invitation.
    #[test]
    fn the_rows_are_not_read_for_a_game_in_play_or_a_newer_snapshot() {
        let game = game_with_every_kind_of_seat();
        let json = snapshot_json(&game);
        let rows = [row("x", 1, "rejected", Some("bob"), 1)];
        let loaded = session_from_snapshot_json_with(&json, &rows, &names_of(&[])).unwrap();
        assert_eq!(loaded.seats(), game.seats());
    }

    #[test]
    fn a_schema_version_this_server_does_not_know_is_an_error_naming_it() {
        let game = game_with_every_kind_of_seat();
        let mut value: Value = serde_json::from_str(&snapshot_json(&game)).unwrap();
        value["schema_version"] = json!(7);
        let error = session_from_snapshot_json(&value.to_string()).unwrap_err();
        assert!(error.to_string().contains("schema_version 7"), "{error}");
    }
}
