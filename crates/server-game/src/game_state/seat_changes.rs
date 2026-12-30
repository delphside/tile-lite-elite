//! The seat messages (71-03, *One version, moved in one place*; 71-04): what
//! adding, withdrawing, swapping and hiding a seat do to a game, and the check
//! a start makes of its roster.
//!
//! Each is called only by `apply`, which checks nothing about who sent the
//! message (the Game service does, before `apply`) and moves the version for
//! all of them but a hide. A refusal here has changed nothing.

use api::SeatKind;
use game_wire::{NewSeat, PlayerId, SeatId};

use super::apply::{ApplyError, GameEvent, Resolved, SeatChange};
use super::{GameSession, Invitation, Seat, SeatState};
use api::GameStatus;
use api::settings::MINIMUM_SEATS;

impl GameSession {
    /// A roster can start when at least `MINIMUM_SEATS` seats are left once
    /// the spent ones drop (GAME-3), and none is still pending: an `Invited`
    /// seat might yet be filled, a spent one never will (71-04, *Spent seats,
    /// and the start*).
    pub(super) fn check_can_start(&self) -> Result<(), ApplyError> {
        let staying = self.seats.iter().filter(|seat| !seat.is_spent()).count();
        if staying < MINIMUM_SEATS {
            return Err(ApplyError::TooFewSeats);
        }
        if self.seats.iter().any(Seat::is_pending) {
            return Err(ApplyError::SeatsNotFilled);
        }
        Ok(())
    }

    /// Adds a seat at the end of the roster, with the id after the highest in
    /// the game. An invited seat is `Invited` with its invitation's ID minted
    /// here, once, for the life of the seat; the creator's own and a bot's are
    /// `Claimed` on the spot, and so is a seat by name that names the creator
    /// (#106).
    ///
    /// `resolved` is what a game cannot look up for itself: the account a name
    /// resolves to, and the name as its owner spells it.
    pub(super) fn add_seat(
        &mut self,
        new: NewSeat,
        resolved: Option<Resolved>,
    ) -> Result<GameEvent, ApplyError> {
        if self.status != GameStatus::Waiting {
            return Err(ApplyError::SeatChangeAfterStart(SeatChange::Add));
        }
        let missing = || ApplyError::Unknown("a seat was added without its lookup".to_string());
        let lookup = resolved.ok_or_else(missing)?;
        let creator = self.creator_player_id.clone().map(PlayerId);
        let mut seat = match new {
            NewSeat::Own => Seat::claimed(
                Some(creator.ok_or_else(missing)?),
                lookup.display_name,
                SeatKind::Human,
                None,
            ),
            // The bot's account is `lookup.player`, which holds the seat; the
            // engine it plays is named by `lookup.engine_id` for the old DTOs.
            NewSeat::Bot { .. } => Seat::claimed(
                Some(lookup.player.ok_or_else(missing)?),
                lookup.display_name,
                SeatKind::Engine,
                lookup.engine_id,
            ),
            NewSeat::ByName { .. } => {
                let player = lookup.player.ok_or_else(missing)?;
                // A listed bot's account named by name is that bot's seat,
                // claimed, as a bot seat is (71-04); only a bot has an engine.
                if lookup.engine_id.is_some() {
                    Seat::claimed(
                        Some(player),
                        lookup.display_name,
                        SeatKind::Engine,
                        lookup.engine_id,
                    )
                } else if Some(&player) == creator.as_ref() {
                    Seat::claimed(Some(player), lookup.display_name, SeatKind::Human, None)
                } else {
                    Seat::invited(Invitation::ByName { player }, lookup.display_name)
                }
            }
            NewSeat::ByEmail { email } => {
                Seat::invited(Invitation::ByEmail { email }, lookup.display_name)
            }
            NewSeat::Open => Seat::invited(Invitation::Open, lookup.display_name),
        };
        let id = SeatId(
            self.seats
                .iter()
                .map(|existing| existing.id.0 + 1)
                .max()
                .unwrap_or(0),
        );
        seat.id = id;
        seat.number = self.seats.len() as u8;
        self.seats.push(seat);
        Ok(GameEvent::SeatAdded { seat: id })
    }

    /// Spends a seat: whoever withdraws it, the creator or the seat's own
    /// player, any seat including the creator's own (GAME-8, GAME-9). It stays
    /// in the roster, keeping whoever it names, until the start drops it, and
    /// is never sent again.
    ///
    /// The seat is hidden in the same change, so the game leaves its player's
    /// list at once, whoever sent the withdrawal (DEL-5; #105). The creator's
    /// own seat is the exception: the game stays in their list.
    pub(super) fn withdraw_seat(&mut self, id: SeatId) -> Result<GameEvent, ApplyError> {
        if self.status != GameStatus::Waiting {
            return Err(ApplyError::SeatChangeAfterStart(SeatChange::Withdraw));
        }
        let creator = self.creator_player_id.as_deref();
        let seat = self
            .seats
            .iter_mut()
            .find(|seat| seat.id == id)
            .ok_or(ApplyError::UnknownSeatId(id))?;
        if seat.is_spent() {
            return Err(ApplyError::SeatSpent);
        }
        let creators_own = seat.player.as_ref().map(|player| player.0.as_str()) == creator;
        seat.state = SeatState::Withdrawn;
        if !creators_own {
            seat.hidden_by_player = true;
        }
        Ok(GameEvent::SeatWithdrawn { seat: id })
    }

    /// Swaps two seats' places, and with them the turn order that the start
    /// will keep, whatever their state (GAME-9). Ids stay with their seats,
    /// numbers follow the places. Swapping a seat with itself changes nothing.
    pub(super) fn swap_seats(
        &mut self,
        a: SeatId,
        b: SeatId,
    ) -> Result<Option<GameEvent>, ApplyError> {
        if self.status != GameStatus::Waiting {
            return Err(ApplyError::SeatChangeAfterStart(SeatChange::Reorder));
        }
        let place = |id: SeatId| {
            self.seats
                .iter()
                .position(|seat| seat.id == id)
                .ok_or(ApplyError::UnknownSeatId(id))
        };
        let (first, second) = (place(a)?, place(b)?);
        if first == second {
            return Ok(None);
        }
        self.seats.swap(first, second);
        for (index, seat) in self.seats.iter_mut().enumerate() {
            seat.number = index as u8;
        }
        Ok(Some(GameEvent::SeatsSwapped { a, b }))
    }

    /// Detach a deleted account from this game: unclaim any seats it held,
    /// and clear `creator_player_id` if it created the game. Issued by the server
    /// when an account is deleted (`SystemMessage::AccountDeleted`).
    ///
    /// A seat that was held or was waiting on the account becomes `Withdrawn`
    /// and names nobody, which is what "unclaimed" means now that a seat is
    /// never put back; a seat already spent keeps its state and loses the name.
    /// DEL-2 refuses a deletion while any seat names the account, so these
    /// branches cover only a seat that came to name it between that check and
    /// the delete.
    ///
    /// **A seat in play, or one that has left, keeps its player** (71-04: every
    /// state from `Claimed` on names one). The account may go, but the seat
    /// keeps the ID it was played under, so a game in play has no seat nobody
    /// holds, and the result a finished one shows still says whose it was.
    ///
    /// **Clearing the creator matters.** `caller_may_manage_game` matches
    /// `caller_player_id == Some(creator_id)`, so a creator id pointing at a
    /// deleted account can never be matched again — the game could never be
    /// started, aborted, or have its seats changed. `caller_may_manage_game`
    /// already handles a creatorless game deliberately, falling back to "any
    /// claimed-seat owner", so clearing it puts the game onto that path
    /// instead of into a dead end.
    ///
    /// Games are kept rather than deleted: other players' history is not the
    /// deleted account's to destroy.
    ///
    /// Returns whether anything changed, so `apply` moves the version and the
    /// caller only persists and broadcasts the games that did.
    pub(super) fn release_player(&mut self, player_id: &str) -> bool {
        let mut changed = false;
        for seat in &mut self.seats {
            if matches!(
                seat.state,
                SeatState::Playing { .. } | SeatState::Departed { .. }
            ) {
                // DEL-2 refuses an account's deletion while any game has a seat
                // that names it, so a seat in play or departed never names an
                // account being deleted; nothing here writes an id back.
                debug_assert!(
                    seat.player.as_ref().is_none_or(|p| p.0 != player_id),
                    "an account was deleted while it held a seat in play (DEL-2)"
                );
                continue;
            }
            let names_them = seat.player.as_ref().is_some_and(|p| p.0 == player_id);
            let addressed = matches!(
                &seat.state,
                SeatState::Invited { addressee: Some(a), .. } if a.0 == player_id
            );
            if !names_them && !addressed {
                continue;
            }
            seat.player = None;
            // The invitation named the deleted account, so it names nobody now;
            // an address is not an account and stays.
            if matches!(&seat.invitation, Some(Invitation::ByName { player }) if player.0 == player_id)
            {
                seat.invitation = None;
            }
            if matches!(seat.state, SeatState::Claimed | SeatState::Invited { .. }) {
                seat.state = SeatState::Withdrawn;
            }
            changed = true;
        }
        if self.creator_player_id.as_deref() == Some(player_id) {
            self.creator_player_id = None;
            changed = true;
        }
        changed
    }

    /// Hides the game from one player's list: a flag on their seat, or on the
    /// game for its creator (DEL-5). A member may hide it once the game is
    /// over; before that, a player whose seat is declined or withdrawn, or an
    /// inactive participant (GAME-15), may. An active participant (the
    /// creator, or a player who still holds a Claimed or Playing seat) hides a
    /// departed seat only once the game is over. The creator's hide once the
    /// game is over, with their own seat or with none, marks the game as well
    /// and hides each of their own seats, so it leaves their list; before it
    /// is over a creator's hide of a spent seat hides only that seat. It
    /// changes nobody's view, so no counter moves.
    pub(super) fn hide(
        &mut self,
        seat: Option<SeatId>,
        sender: &PlayerId,
    ) -> Result<GameEvent, ApplyError> {
        let over = matches!(self.status, GameStatus::Finished | GameStatus::Aborted);
        let by_creator = self.creator_player_id.as_deref() == Some(sender.0.as_str());
        let active = by_creator
            || self.seats.iter().any(|held| {
                held.player.as_ref() == Some(sender)
                    && matches!(held.state, SeatState::Claimed | SeatState::Playing { .. })
            });
        if let Some(id) = seat {
            let held = self
                .seats
                .iter_mut()
                .find(|held| held.id == id)
                .ok_or(ApplyError::UnknownSeatId(id))?;
            // A departed seat is an inactive participant's, who may hide the
            // game sooner (DEL-5). An active participant (GAME-15) hides only
            // once the game is over.
            let finished_with = match held.state {
                SeatState::Declined | SeatState::Withdrawn => true,
                SeatState::Departed { .. } => !active,
                _ => false,
            };
            if !over && !finished_with {
                return Err(ApplyError::GameNotOver);
            }
            held.hidden_by_player = true;
        } else if !over {
            return Err(ApplyError::GameNotOver);
        }
        if over && (seat.is_none() || by_creator) {
            self.removed_by_creator = true;
        }
        if over && by_creator {
            // Every seat the creator holds or is named on goes with the game,
            // so none of them keeps it on their list.
            for held in &mut self.seats {
                if held.player.as_ref() == Some(sender) {
                    held.hidden_by_player = true;
                }
            }
        }
        Ok(GameEvent::SeatHidden { seat })
    }
}

#[cfg(test)]
mod tests {
    //! The seat model's rules (71-04, 71-03's table): each message's happy
    //! path, its refusals, what it does to `version` and `turn`, and that a
    //! refusal changes nothing. Written from the documents' rules, not the
    //! code.

    use super::*;
    use crate::game_state::{Applied, GameCommand, SystemMessage};
    use api::{GameStatus, SeatKind};
    use game_wire::GameMessage;
    use rules_shared::VariantRules;

    const NOW: i64 = 1_800_000_000;

    fn alice() -> PlayerId {
        PlayerId("alice".to_string())
    }

    /// Alice, the creator, holding seat 0, alone: a roster to add to.
    fn creators_game() -> GameSession {
        GameSession::new(
            "seats".to_string(),
            vec![Seat::claimed(
                Some(alice()),
                "Alice".to_string(),
                SeatKind::Human,
                None,
            )],
            Some("alice".to_string()),
            7,
            VariantRules::official(),
            3600,
        )
    }

    fn send_as(
        game: &mut GameSession,
        sender: &str,
        message: GameMessage,
    ) -> Result<Applied, ApplyError> {
        game.apply(
            GameCommand::sent_by(PlayerId(sender.to_string()), message),
            NOW,
        )
    }

    fn lookup(name: &str) -> Resolved {
        Resolved {
            display_name: name.to_string(),
            ..Resolved::default()
        }
    }

    fn add(game: &mut GameSession, seat: NewSeat, lookup: Resolved) -> Result<Applied, ApplyError> {
        game.apply(
            GameCommand::sent_by(alice(), GameMessage::SeatAdded { seat }).resolving(lookup),
            NOW,
        )
    }

    fn add_open(game: &mut GameSession) -> SeatId {
        match add(game, NewSeat::Open, lookup("Open seat")).unwrap().event {
            Some(GameEvent::SeatAdded { seat }) => seat,
            other => panic!("expected SeatAdded, got {other:?}"),
        }
    }

    fn add_named(game: &mut GameSession, player: &str) -> SeatId {
        let resolved = Resolved {
            player: Some(PlayerId(player.to_string())),
            display_name: player.to_string(),
            engine_id: None,
        };
        let seat = NewSeat::ByName {
            display_name: player.to_string(),
        };
        match add(game, seat, resolved).unwrap().event {
            Some(GameEvent::SeatAdded { seat }) => seat,
            other => panic!("expected SeatAdded, got {other:?}"),
        }
    }

    /// A seat taken the way a player takes it: accepted through `apply`, under
    /// the name the player gives.
    fn claim(game: &mut GameSession, number: u8, player: &str) {
        let id = game.seats()[number as usize].id;
        game.apply(
            GameCommand::sent_by(
                PlayerId(player.to_string()),
                GameMessage::InvitationAccepted { seat: id },
            )
            .resolving(lookup(player)),
            NOW,
        )
        .expect("the seat is open to this player");
    }

    /// Everything a refusal must leave alone, seats included.
    fn picture(game: &GameSession) -> (i64, i64, GameStatus, Vec<Seat>, usize) {
        (
            game.version(),
            game.turn(),
            game.status,
            game.seats().to_vec(),
            game.moves.len(),
        )
    }

    fn refused(game: &mut GameSession, command: GameCommand, why: ApplyError) {
        let before = picture(game);
        assert_eq!(game.apply(command, NOW).unwrap_err(), why);
        assert_eq!(picture(game), before, "a refusal changes nothing");
    }

    fn player(message: GameMessage) -> GameCommand {
        GameCommand::sent_by(alice(), message)
    }

    // ---- adding a seat -----------------------------------------------------

    #[test]
    fn adding_an_open_seat_appends_an_invited_seat_and_moves_the_version_only() {
        let mut game = creators_game();
        let (version, turn) = (game.version(), game.turn());

        let applied = add(&mut game, NewSeat::Open, lookup("Open seat")).unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::SeatAdded { seat: SeatId(1) })
        );
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        assert_eq!(applied.version, version + 1);
        let added = &game.seats()[1];
        assert_eq!((added.id, added.number), (SeatId(1), 1));
        assert_eq!(added.invitation, Some(Invitation::Open));
        assert!(matches!(
            added.state,
            SeatState::Invited {
                addressee: None,
                ..
            }
        ));
        assert_eq!(added.holder(), None);
    }

    #[test]
    fn a_seat_by_name_knows_its_player_and_is_addressed_to_them() {
        let mut game = creators_game();
        let id = add_named(&mut game, "bob");

        let seat = game.seat(id).unwrap();
        assert_eq!(seat.player, Some(PlayerId("bob".into())));
        assert_eq!(
            seat.invitation,
            Some(Invitation::ByName {
                player: PlayerId("bob".into())
            })
        );
        assert!(matches!(
            &seat.state,
            SeatState::Invited { addressee: Some(a), .. } if a.0 == "bob"
        ));
        assert_eq!(seat.holder(), None, "invited is not held");
    }

    #[test]
    fn a_seat_by_email_keeps_the_address_and_names_nobody() {
        let mut game = creators_game();
        add(
            &mut game,
            NewSeat::ByEmail {
                email: "carol@example.com".into(),
            },
            lookup("Carol"),
        )
        .unwrap();
        let seat = &game.seats()[1];
        assert_eq!(seat.invited_email(), Some("carol@example.com"));
        assert_eq!(seat.player, None);
    }

    #[test]
    fn inviting_yourself_by_name_is_your_own_seat() {
        let mut game = creators_game();
        let resolved = Resolved {
            player: Some(alice()),
            display_name: "Alice".to_string(),
            engine_id: None,
        };
        add(
            &mut game,
            NewSeat::ByName {
                display_name: "alice".to_string(),
            },
            resolved,
        )
        .unwrap();
        let seat = &game.seats()[1];
        assert_eq!(seat.state, SeatState::Claimed);
        assert_eq!(seat.invitation, None);
        assert_eq!(seat.holder(), Some("alice"));
    }

    #[test]
    fn the_creators_own_seat_and_a_bots_are_claimed_on_the_spot() {
        let mut game = creators_game();
        add(&mut game, NewSeat::Own, lookup("Alice")).unwrap();
        let bot = Resolved {
            player: Some(PlayerId("greedy-bot".into())),
            display_name: "Greedy".to_string(),
            engine_id: Some("greedy-v1".to_string()),
        };
        add(
            &mut game,
            NewSeat::Bot {
                player: PlayerId("greedy-bot".into()),
            },
            bot,
        )
        .unwrap();
        assert_eq!(game.seats()[1].state, SeatState::Claimed);
        assert_eq!(game.seats()[1].holder(), Some("alice"));
        assert_eq!(game.seats()[2].state, SeatState::Claimed);
        assert_eq!(game.seats()[2].kind, SeatKind::Engine);
        assert_eq!(
            game.seats()[2].holder(),
            Some("greedy-bot"),
            "the bot's account holds its seat"
        );
        assert_eq!(game.seats()[2].engine_id.as_deref(), Some("greedy-v1"));
        assert_eq!(game.seats()[2].invitation, None);
    }

    #[test]
    fn a_seat_id_is_one_more_than_the_highest_and_never_reused() {
        let mut game = creators_game();
        let first = add_open(&mut game);
        let second = add_open(&mut game);
        assert_eq!((first, second), (SeatId(1), SeatId(2)));
        // A withdrawn seat stays in the roster, so its id is not free.
        send_as(
            &mut game,
            "alice",
            GameMessage::SeatWithdrawn { seat: second },
        )
        .unwrap();
        assert_eq!(add_open(&mut game), SeatId(3));
    }

    #[test]
    fn each_invited_seat_gets_its_own_invitation_id() {
        let mut game = creators_game();
        let a = add_open(&mut game);
        let b = add_open(&mut game);
        let id_of =
            |game: &GameSession, seat| game.seat(seat).unwrap().pending_invitation().cloned();
        assert_ne!(id_of(&game, a), id_of(&game, b));
        assert!(id_of(&game, a).is_some());
    }

    #[test]
    fn adding_a_seat_is_refused_after_the_start_and_without_its_lookup() {
        let mut game = creators_game();
        add_open(&mut game);
        let no_lookup = GameCommand::sent_by(
            alice(),
            GameMessage::SeatAdded {
                seat: NewSeat::Open,
            },
        );
        let before = picture(&game);
        assert!(matches!(
            game.apply(no_lookup, NOW).unwrap_err(),
            ApplyError::Unknown(_)
        ));
        assert_eq!(picture(&game), before);
        let nameless = GameCommand::sent_by(
            alice(),
            GameMessage::SeatAdded {
                seat: NewSeat::ByName {
                    display_name: "x".into(),
                },
            },
        )
        .resolving(lookup("x"));
        assert!(matches!(
            game.apply(nameless, NOW).unwrap_err(),
            ApplyError::Unknown(_)
        ));

        // Claim the open seat in the fixture's way so the game can start.
        claim(&mut game, 1, "bob");
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        refused(
            &mut game,
            GameCommand::sent_by(
                alice(),
                GameMessage::SeatAdded {
                    seat: NewSeat::Open,
                },
            )
            .resolving(lookup("late")),
            ApplyError::SeatChangeAfterStart(SeatChange::Add),
        );
    }

    // ---- withdrawing a seat ------------------------------------------------

    #[test]
    fn the_creator_withdrawing_a_seat_spends_it_keeps_its_name_and_hides_it() {
        let mut game = creators_game();
        let id = add_named(&mut game, "bob");
        let (version, turn) = (game.version(), game.turn());

        let applied = send_as(&mut game, "alice", GameMessage::SeatWithdrawn { seat: id }).unwrap();

        assert_eq!(applied.event, Some(GameEvent::SeatWithdrawn { seat: id }));
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        let seat = game.seat(id).expect("a spent seat is kept");
        assert_eq!(seat.state, SeatState::Withdrawn);
        assert_eq!(
            seat.player,
            Some(PlayerId("bob".into())),
            "it names who it named"
        );
        assert_eq!(seat.holder(), None);
        assert!(
            seat.hidden_by_player,
            "the creator's withdrawal takes the game off the player's list (DEL-5)"
        );
        assert_eq!(game.seats().len(), 2);
    }

    #[test]
    fn the_creator_may_withdraw_their_own_seat_and_it_does_not_hide_the_game() {
        let mut game = creators_game();
        add_open(&mut game);
        send_as(
            &mut game,
            "alice",
            GameMessage::SeatWithdrawn { seat: SeatId(0) },
        )
        .unwrap();
        assert_eq!(game.seats()[0].state, SeatState::Withdrawn);
        assert!(!game.seats()[0].hidden_by_player);
    }

    #[test]
    fn a_player_withdrawing_their_own_seat_hides_the_game_in_the_same_change() {
        let mut game = creators_game();
        let id = add_open(&mut game);
        claim(&mut game, 1, "bob");
        let version = game.version();

        send_as(&mut game, "bob", GameMessage::SeatWithdrawn { seat: id }).unwrap();

        let seat = game.seat(id).unwrap();
        assert_eq!(seat.state, SeatState::Withdrawn);
        assert!(seat.hidden_by_player, "#105");
        assert_eq!(game.version(), version + 1, "one change, one version");
    }

    #[test]
    fn a_spent_seat_stays_spent_and_an_unknown_seat_is_refused() {
        let mut game = creators_game();
        let id = add_open(&mut game);
        send_as(&mut game, "alice", GameMessage::SeatWithdrawn { seat: id }).unwrap();
        refused(
            &mut game,
            player(GameMessage::SeatWithdrawn { seat: id }),
            ApplyError::SeatSpent,
        );
        refused(
            &mut game,
            player(GameMessage::SeatWithdrawn { seat: SeatId(40) }),
            ApplyError::UnknownSeatId(SeatId(40)),
        );
        let mut declined = creators_game();
        let seat = add_open(&mut declined);
        declined.seats_mut()[1].state = SeatState::Declined;
        refused(
            &mut declined,
            player(GameMessage::SeatWithdrawn { seat }),
            ApplyError::SeatSpent,
        );
    }

    #[test]
    fn withdrawing_is_refused_after_the_start() {
        let mut game = started_pair();
        refused(
            &mut game,
            player(GameMessage::SeatWithdrawn { seat: SeatId(1) }),
            ApplyError::SeatChangeAfterStart(SeatChange::Withdraw),
        );
    }

    // ---- swapping seats ----------------------------------------------------

    #[test]
    fn a_swap_moves_the_places_and_numbers_and_leaves_the_ids_with_their_seats() {
        let mut game = creators_game();
        let open = add_open(&mut game);
        let named = add_named(&mut game, "bob");
        let (version, turn) = (game.version(), game.turn());

        // An invited seat swaps like any other: GAME-9, whatever the state.
        let applied = send_as(
            &mut game,
            "alice",
            GameMessage::SeatsSwapped {
                a: SeatId(0),
                b: named,
            },
        )
        .unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::SeatsSwapped {
                a: SeatId(0),
                b: named
            })
        );
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        let order: Vec<_> = game.seats().iter().map(|s| (s.id, s.number)).collect();
        assert_eq!(order, vec![(named, 0), (open, 1), (SeatId(0), 2)]);
    }

    #[test]
    fn swapping_twice_restores_the_order_and_moves_the_version_twice() {
        let mut game = creators_game();
        let b = add_open(&mut game);
        let version = game.version();
        for _ in 0..2 {
            send_as(
                &mut game,
                "alice",
                GameMessage::SeatsSwapped { a: SeatId(0), b },
            )
            .unwrap();
        }
        assert_eq!(game.seats()[0].id, SeatId(0));
        assert_eq!(game.version(), version + 2);
    }

    #[test]
    fn swapping_a_seat_with_itself_changes_nothing_and_says_nothing() {
        let mut game = creators_game();
        add_open(&mut game);
        let before = picture(&game);
        let applied = send_as(
            &mut game,
            "alice",
            GameMessage::SeatsSwapped {
                a: SeatId(1),
                b: SeatId(1),
            },
        )
        .unwrap();
        assert_eq!((applied.event, applied.info), (None, None));
        assert_eq!(applied.version, before.0);
        assert_eq!(picture(&game), before);
    }

    #[test]
    fn a_swap_is_refused_for_an_unknown_seat_and_after_the_start() {
        let mut game = creators_game();
        add_open(&mut game);
        refused(
            &mut game,
            player(GameMessage::SeatsSwapped {
                a: SeatId(0),
                b: SeatId(9),
            }),
            ApplyError::UnknownSeatId(SeatId(9)),
        );
        let mut started = started_pair();
        refused(
            &mut started,
            player(GameMessage::SeatsSwapped {
                a: SeatId(0),
                b: SeatId(1),
            }),
            ApplyError::SeatChangeAfterStart(SeatChange::Reorder),
        );
    }

    // ---- hiding ------------------------------------------------------------

    #[test]
    fn hiding_a_finished_game_marks_the_seat_and_moves_no_counter() {
        let mut game = started_pair();
        send_as(&mut game, "alice", GameMessage::Abort).unwrap();
        let (version, turn) = (game.version(), game.turn());

        let applied = send_as(
            &mut game,
            "bob",
            GameMessage::Hide {
                seat: Some(SeatId(1)),
            },
        )
        .unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::SeatHidden {
                seat: Some(SeatId(1))
            })
        );
        assert_eq!(applied.version, version, "nobody else is shown anything");
        assert_eq!((game.version(), game.turn()), (version, turn));
        assert!(game.seats()[1].hidden_by_player);
        assert!(!game.seats()[0].hidden_by_player, "only the one seat");
    }

    #[test]
    fn a_creator_with_no_seat_hides_on_the_game_once_it_is_over() {
        let mut game = started_pair();
        refused(
            &mut game,
            player(GameMessage::Hide { seat: None }),
            ApplyError::GameNotOver,
        );
        send_as(&mut game, "alice", GameMessage::Abort).unwrap();
        send_as(&mut game, "alice", GameMessage::Hide { seat: None }).unwrap();
        assert!(game.removed_by_creator());
    }

    #[test]
    fn a_creator_hiding_with_no_seat_also_hides_their_own_spent_seat() {
        let mut game = creators_game();
        send_as(
            &mut game,
            "alice",
            GameMessage::SeatWithdrawn { seat: SeatId(0) },
        )
        .unwrap();
        send_as(&mut game, "alice", GameMessage::Abort).unwrap();
        send_as(&mut game, "alice", GameMessage::Hide { seat: None }).unwrap();
        assert!(game.removed_by_creator());
        assert!(game.seat(SeatId(0)).unwrap().hidden_by_player);
    }

    /// DEL-5, GAME-15: the creator is an active participant even when their
    /// seat has departed, so hides the game only once it is over; another
    /// player whose seat departed is inactive and hides it sooner.
    #[test]
    fn a_creator_whose_seat_departed_hides_only_once_the_game_is_over() {
        let mut game = creators_game();
        for (number, name) in [(1, "bob"), (2, "carol"), (3, "dan")] {
            add_open(&mut game);
            claim(&mut game, number, name);
        }
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        for (name, seat) in [("alice", 0), ("bob", 1)] {
            send_as(&mut game, name, GameMessage::Resign { seat }).unwrap();
        }
        assert_eq!(game.status, GameStatus::Active, "two are still playing");

        // Bob is an inactive participant: he hides it sooner. Alice is the
        // creator, so does not.
        send_as(
            &mut game,
            "bob",
            GameMessage::Hide {
                seat: Some(SeatId(1)),
            },
        )
        .unwrap();
        refused(
            &mut game,
            player(GameMessage::Hide {
                seat: Some(SeatId(0)),
            }),
            ApplyError::GameNotOver,
        );
        assert!(!game.seats()[0].hidden_by_player);

        send_as(&mut game, "carol", GameMessage::Resign { seat: 2 }).unwrap();
        assert_eq!(game.status, GameStatus::Finished);
        send_as(
            &mut game,
            "alice",
            GameMessage::Hide {
                seat: Some(SeatId(0)),
            },
        )
        .unwrap();
        assert!(game.seats()[0].hidden_by_player);
    }

    /// DEL-5, GAME-15: a player who resigned one seat but still holds another
    /// is an active participant, so hides the resigned seat only once the game
    /// is over.
    #[test]
    fn a_player_holding_two_seats_hides_a_departed_one_only_once_the_game_is_over() {
        let mut game = creators_game();
        for (number, name) in [(1, "bob"), (2, "bob"), (3, "carol")] {
            add_open(&mut game);
            claim(&mut game, number, name);
        }
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        send_as(&mut game, "bob", GameMessage::Resign { seat: 1 }).unwrap();
        assert_eq!(game.status, GameStatus::Active);

        let hide = || GameMessage::Hide {
            seat: Some(SeatId(1)),
        };
        let before = picture(&game);
        assert_eq!(
            send_as(&mut game, "bob", hide()).unwrap_err(),
            ApplyError::GameNotOver
        );
        assert_eq!(picture(&game), before, "a refusal changes nothing");

        send_as(&mut game, "alice", GameMessage::Resign { seat: 0 }).unwrap();
        send_as(&mut game, "carol", GameMessage::Resign { seat: 3 }).unwrap();
        assert_eq!(game.status, GameStatus::Finished);
        send_as(&mut game, "bob", hide()).unwrap();
        assert!(game.seats()[1].hidden_by_player);
    }

    #[test]
    fn a_player_still_playing_cannot_hide_but_one_who_withdrew_or_left_can() {
        let mut game = started_pair();
        refused(
            &mut game,
            player(GameMessage::Hide {
                seat: Some(SeatId(1)),
            }),
            ApplyError::GameNotOver,
        );
        refused(
            &mut game,
            player(GameMessage::Hide {
                seat: Some(SeatId(7)),
            }),
            ApplyError::UnknownSeatId(SeatId(7)),
        );

        let mut waiting = creators_game();
        let id = add_open(&mut waiting);
        refused(
            &mut waiting,
            player(GameMessage::Hide { seat: Some(id) }),
            ApplyError::GameNotOver,
        );
        send_as(
            &mut waiting,
            "alice",
            GameMessage::SeatWithdrawn { seat: id },
        )
        .unwrap();
        send_as(&mut waiting, "alice", GameMessage::Hide { seat: Some(id) }).unwrap();
        assert!(waiting.seat(id).unwrap().hidden_by_player);
    }

    // ---- the start ---------------------------------------------------------

    /// Alice (0), a spent seat (1), Bob (2) and Carol (3), claimed.
    fn roster_with_a_spent_seat() -> GameSession {
        let mut game = creators_game();
        for name in ["gone", "bob", "carol"] {
            add_named(&mut game, name);
        }
        for (number, name) in [(1, "gone"), (2, "bob"), (3, "carol")] {
            if name != "gone" {
                claim(&mut game, number, name);
            }
        }
        send_as(
            &mut game,
            "alice",
            GameMessage::SeatWithdrawn { seat: SeatId(1) },
        )
        .unwrap();
        game
    }

    fn started_pair() -> GameSession {
        let mut game = creators_game();
        add_open(&mut game);
        claim(&mut game, 1, "bob");
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        game
    }

    #[test]
    fn the_start_drops_the_spent_seats_renumbers_the_rest_and_keeps_every_id() {
        let mut game = roster_with_a_spent_seat();
        let (version, turn) = (game.version(), game.turn());

        let applied = game
            .apply(
                GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
                NOW,
            )
            .unwrap();

        assert_eq!(applied.event, Some(GameEvent::Started));
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        let order: Vec<_> = game.seats().iter().map(|s| (s.id, s.number)).collect();
        assert_eq!(order, vec![(SeatId(0), 0), (SeatId(2), 1), (SeatId(3), 2)]);
        assert!(game.seat(SeatId(1)).is_none(), "the spent seat is gone");
        assert!(game.seats().iter().all(|seat| seat.is_playing()));
        assert!(game.seats().iter().all(|seat| seat.rack().count() > 0));
        assert_eq!(game.seats()[1].holder(), Some("bob"));
    }

    #[test]
    fn the_turn_order_after_the_start_is_the_swapped_order() {
        let mut game = creators_game();
        let b = add_open(&mut game);
        claim(&mut game, 1, "bob");
        send_as(
            &mut game,
            "alice",
            GameMessage::SeatsSwapped { a: SeatId(0), b },
        )
        .unwrap();
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        assert_eq!(game.current_seat, 0);
        assert_eq!(game.seats()[0].holder(), Some("bob"));
    }

    #[test]
    fn a_start_is_refused_while_a_seat_is_pending_and_changes_nothing() {
        let mut game = creators_game();
        add_open(&mut game);
        refused(
            &mut game,
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            ApplyError::SeatsNotFilled,
        );
        // Answered, the start goes through.
        claim(&mut game, 1, "bob");
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
    }

    #[test]
    fn a_start_is_refused_when_the_spent_seats_leave_fewer_than_two() {
        let mut game = creators_game();
        let id = add_open(&mut game);
        send_as(&mut game, "alice", GameMessage::SeatWithdrawn { seat: id }).unwrap();
        // GAME-3 is checked after the drop: two seats were there, one is left.
        refused(
            &mut game,
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            ApplyError::TooFewSeats,
        );
        // And before the pending check: one seat left, another pending.
        let mut one_and_pending = creators_game();
        add_open(&mut one_and_pending);
        let spent = add_open(&mut one_and_pending);
        send_as(
            &mut one_and_pending,
            "alice",
            GameMessage::SeatWithdrawn { seat: spent },
        )
        .unwrap();
        send_as(
            &mut one_and_pending,
            "alice",
            GameMessage::SeatWithdrawn { seat: SeatId(0) },
        )
        .unwrap();
        refused(
            &mut one_and_pending,
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            ApplyError::TooFewSeats,
        );
    }

    #[test]
    fn exactly_two_seats_left_after_the_drop_is_enough() {
        let mut game = roster_with_a_spent_seat();
        send_as(
            &mut game,
            "alice",
            GameMessage::SeatWithdrawn { seat: SeatId(3) },
        )
        .unwrap();
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        assert_eq!(game.seats().len(), 2);
    }

    // ---- ending a game before the start ------------------------------------

    #[test]
    fn an_admin_abort_before_the_start_aborts_the_game() {
        let mut game = creators_game();
        add_open(&mut game);
        let (version, turn) = (game.version(), game.turn());

        let applied = game
            .apply(GameCommand::System(SystemMessage::AdminAbort), NOW)
            .unwrap();

        assert_eq!(applied.event, Some(GameEvent::Aborted));
        assert_eq!(applied.finished, None, "an abort settles no ratings");
        assert_eq!(game.status, GameStatus::Aborted);
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        assert_eq!(game.moves.last().unwrap().move_type, "abort");
        assert_eq!(
            game.moves.last().unwrap().description,
            "Game aborted by an administrator",
            "told apart from the creator's own abort"
        );
        // Over is over.
        let again = game.apply(GameCommand::System(SystemMessage::AdminAbort), NOW);
        assert_eq!(again.unwrap_err(), ApplyError::GameOver);
    }

    #[test]
    fn an_abort_leaves_every_seat_as_it_stands() {
        let mut game = creators_game();
        add_open(&mut game);
        let before: Vec<_> = game.seats().iter().map(|s| s.state.clone()).collect();
        send_as(&mut game, "alice", GameMessage::Abort).unwrap();
        let after: Vec<_> = game.seats().iter().map(|s| s.state.clone()).collect();
        assert_eq!(before, after, "GAME-1: seats are frozen, not changed");
        assert!(game.admin_participants().iter().all(|p| p.resigned));
    }

    // ---- the account behind a seat goes ------------------------------------

    #[test]
    fn releasing_a_held_or_addressed_seat_spends_it_and_forgets_the_name() {
        let mut game = creators_game();
        let named = add_named(&mut game, "bob");
        let before = game.version();
        let changed = game
            .apply(
                GameCommand::System(SystemMessage::AccountDeleted {
                    player: PlayerId("bob".into()),
                }),
                NOW,
            )
            .unwrap()
            .event
            .is_some();
        assert!(changed);
        let seat = game.seat(named).unwrap();
        assert_eq!(
            (seat.player.clone(), seat.state.clone()),
            (None, SeatState::Withdrawn)
        );
        assert_eq!(
            seat.invitation, None,
            "an invitation by name names nobody once the account is gone"
        );
        // A version moved, once; a second deletion changes nothing.
        assert_eq!(game.version(), before + 1);
        let again = game
            .apply(
                GameCommand::System(SystemMessage::AccountDeleted {
                    player: PlayerId("bob".into()),
                }),
                NOW,
            )
            .unwrap();
        assert_eq!((again.event, game.version()), (None, before + 1));
    }

    /// DEL-2 refuses an account's deletion while any seat names it, so an
    /// account that goes never names a seat in play or departed, and the game
    /// asserts it: reaching this is a defect in the deletion's check, and the
    /// seat is left as it is (71-04: it keeps who it was played under).
    #[test]
    #[should_panic(expected = "DEL-2")]
    fn an_account_that_holds_a_seat_in_play_or_departed_cannot_be_released() {
        let mut game = creators_game();
        add_named(&mut game, "bob");
        add_named(&mut game, "carol");
        // Bob and Carol take their seats, then the game starts.
        for who in ["bob", "carol"] {
            let seat = game
                .seats()
                .iter()
                .find(|seat| seat.player.as_ref() == Some(&PlayerId(who.into())))
                .unwrap()
                .id;
            game.apply(
                GameCommand::sent_by(
                    PlayerId(who.into()),
                    GameMessage::InvitationAccepted { seat },
                ),
                NOW,
            )
            .unwrap();
        }
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Start),
            NOW,
        )
        .unwrap();
        let carols = game.seats()[2].id;
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Resign { seat: 2 }),
            NOW,
        )
        .unwrap();
        assert!(matches!(
            game.seat(carols).unwrap().state,
            SeatState::Departed { .. }
        ));

        // Carol's seat is departed: the assertion fires.
        let _ = game.apply(
            GameCommand::System(SystemMessage::AccountDeleted {
                player: PlayerId("carol".into()),
            }),
            NOW,
        );
    }
}
