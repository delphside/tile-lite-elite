//! The invitation messages (71-03, *One version, moved in one place*; 71-04,
//! *Who may accept*): what accepting, declining and passing an invitation do
//! to a game.
//!
//! Each is called only by `apply`. They decide who wins a race for a seat, in
//! the one place that can, under the game's lock (71-04, principle 8), so the
//! rows of `game_invitations` only record what happened. A refusal here has
//! changed nothing.

use game_wire::{PlayerId, SeatId};

use super::apply::{ApplyError, GameEvent, Resolved, SeatChange};
use super::{GameSession, Invitation, InvitationId, Seat, SeatState};
use api::GameStatus;

impl GameSession {
    /// The checks an answer to an invitation makes before it looks at the
    /// seat: the abort first, so a seat already declined or withdrawn, or a
    /// link already claimed, still says the game was aborted (71-04), then the
    /// start.
    fn check_invitations_open(&self) -> Result<(), ApplyError> {
        match self.status {
            GameStatus::Waiting => Ok(()),
            GameStatus::Aborted => Err(ApplyError::GameAborted),
            GameStatus::Active | GameStatus::Finished => {
                Err(ApplyError::SeatChangeAfterStart(SeatChange::Invitation))
            }
        }
    }

    fn seat_mut(&mut self, id: SeatId) -> Result<&mut Seat, ApplyError> {
        self.seats
            .iter_mut()
            .find(|seat| seat.id == id)
            .ok_or(ApplyError::UnknownSeatId(id))
    }

    /// `sender` takes the seat: its addressee, or anybody for an open seat
    /// (GAME-10). The seat holds them from now on and shows the name they
    /// give, which `resolved` carries because a game holds no accounts.
    ///
    /// An emailed link nobody has claimed has no addressee and is nobody's to
    /// accept: the link is claimed first (`InvitationPassed`), and passing
    /// never accepts for the player (INV-5).
    pub(super) fn accept_invitation(
        &mut self,
        id: SeatId,
        sender: Option<&PlayerId>,
        resolved: Option<Resolved>,
    ) -> Result<GameEvent, ApplyError> {
        self.check_invitations_open()?;
        let seat = self.seat_mut(id)?;
        let player = match &seat.state {
            SeatState::Invited { addressee, .. } => {
                let sender = sender.ok_or(ApplyError::NotYourInvitation)?;
                match (addressee, &seat.invitation) {
                    (Some(addressee), _) if addressee != sender => {
                        return Err(ApplyError::NotYourInvitation);
                    }
                    (Some(_), _) | (None, Some(Invitation::Open)) => sender.clone(),
                    (None, _) => return Err(ApplyError::NotYourInvitation),
                }
            }
            SeatState::Declined | SeatState::Withdrawn => return Err(ApplyError::SeatSpent),
            _ => return Err(ApplyError::InvitationNotAvailable),
        };
        seat.player = Some(player);
        seat.state = SeatState::Claimed;
        if let Some(name) = resolved
            .map(|lookup| lookup.display_name)
            .filter(|name| !name.is_empty())
        {
            seat.display_name = name;
        }
        Ok(GameEvent::InvitationAccepted { seat: id })
    }

    /// The seat's addressee says no. The seat is spent for good (GAME-9) and
    /// keeps their name. An open seat has no addressee, so nobody may decline
    /// it.
    pub(super) fn decline_invitation(
        &mut self,
        id: SeatId,
        sender: Option<&PlayerId>,
    ) -> Result<GameEvent, ApplyError> {
        self.check_invitations_open()?;
        let seat = self.seat_mut(id)?;
        let addressee = match &seat.state {
            SeatState::Invited { addressee, .. } => match (addressee, sender) {
                (Some(addressee), Some(sender)) if addressee == sender => addressee.clone(),
                _ => return Err(ApplyError::NotYourInvitation),
            },
            SeatState::Declined | SeatState::Withdrawn => return Err(ApplyError::SeatSpent),
            _ => return Err(ApplyError::InvitationNotAvailable),
        };
        seat.player = Some(addressee);
        seat.state = SeatState::Declined;
        Ok(GameEvent::InvitationDeclined { seat: id })
    }

    /// A link followed or an address verified names `to` as the seat's
    /// addressee (INV-2, INV-3). `None` where `to` already is, or already holds
    /// the seat: a second claim by the same account changes nothing. Refused
    /// where the seat has another addressee, which is how the second of two
    /// claims at once loses, or is held or spent.
    pub(super) fn pass_invitation(
        &mut self,
        id: SeatId,
        to: &PlayerId,
    ) -> Result<Option<GameEvent>, ApplyError> {
        self.check_invitations_open()?;
        let seat = self.seat_mut(id)?;
        match &mut seat.state {
            SeatState::Invited { addressee, .. } => match addressee {
                Some(existing) if existing == to => Ok(None),
                Some(_) => Err(ApplyError::InvitationNotAvailable),
                // An open seat has no link to claim: anyone may take it, so it
                // is accepted directly and never locked to somebody by a pass
                // (71-04, *Who may accept*).
                None if matches!(seat.invitation, Some(Invitation::Open)) => {
                    Err(ApplyError::InvitationNotAvailable)
                }
                None => {
                    *addressee = Some(to.clone());
                    Ok(Some(GameEvent::InvitationPassed { seat: id }))
                }
            },
            SeatState::Claimed if seat.player.as_ref() == Some(to) => Ok(None),
            _ => Err(ApplyError::InvitationNotAvailable),
        }
    }

    /// The creator sends a legacy seat's invitation: the seat takes the ID the
    /// row and the link will carry, in place of the one derived for a seat
    /// nothing was sent for. Refused for any other seat, which has an ID that
    /// is already the one it was sent under.
    pub(super) fn mark_invitation_sent(
        &mut self,
        id: SeatId,
        invitation: InvitationId,
    ) -> Result<GameEvent, ApplyError> {
        self.check_invitations_open()?;
        let game_id = self.id.clone();
        let seat = self.seat_mut(id)?;
        if !seat.is_unsent(&game_id) {
            return Err(ApplyError::InvitationNotAvailable);
        }
        if let SeatState::Invited { id: held, .. } = &mut seat.state {
            *held = invitation;
        }
        Ok(GameEvent::InvitationSent { seat: id })
    }
}

#[cfg(test)]
mod tests {
    //! The invitation messages' rules (71-03, 71-04), written from the
    //! documents: who may take a seat, the order a refusal is made in, what an
    //! answer does to the counters, and what a viewer may see of an invitation.

    use super::*;
    use crate::game_state::{Applied, GameCommand, SystemMessage};
    use api::SeatKind;
    use api::game::InfoReason;
    use game_wire::{GameMessage, NewSeat};
    use rules_shared::VariantRules;

    const NOW: i64 = 1_800_000_000;

    fn player(name: &str) -> PlayerId {
        PlayerId(name.to_string())
    }

    fn creators_game() -> GameSession {
        GameSession::new(
            "invitations".to_string(),
            vec![Seat::claimed(
                Some(player("alice")),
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

    fn add(game: &mut GameSession, seat: NewSeat, resolved: Resolved) -> SeatId {
        let applied = game
            .apply(
                GameCommand::sent_by(Some(player("alice")), GameMessage::SeatAdded { seat })
                    .resolving(resolved),
                NOW,
            )
            .unwrap();
        match applied.event {
            Some(GameEvent::SeatAdded { seat }) => seat,
            other => panic!("expected SeatAdded, got {other:?}"),
        }
    }

    fn open(game: &mut GameSession) -> SeatId {
        add(
            game,
            NewSeat::Open,
            Resolved {
                display_name: "Open seat".into(),
                ..Resolved::default()
            },
        )
    }

    fn named(game: &mut GameSession, who: &str) -> SeatId {
        add(
            game,
            NewSeat::ByName {
                display_name: who.into(),
            },
            Resolved {
                player: Some(player(who)),
                display_name: who.into(),
                engine_id: None,
            },
        )
    }

    fn emailed(game: &mut GameSession) -> SeatId {
        add(
            game,
            NewSeat::ByEmail {
                email: "e@example.com".into(),
            },
            Resolved {
                display_name: "Eve".into(),
                ..Resolved::default()
            },
        )
    }

    fn send(
        game: &mut GameSession,
        sender: Option<&str>,
        message: GameMessage,
    ) -> Result<Applied, ApplyError> {
        game.apply(GameCommand::sent_by(sender.map(player), message), NOW)
    }

    fn accept(game: &mut GameSession, who: &str, seat: SeatId) -> Result<Applied, ApplyError> {
        send(game, Some(who), GameMessage::InvitationAccepted { seat })
    }

    fn decline(game: &mut GameSession, who: &str, seat: SeatId) -> Result<Applied, ApplyError> {
        send(game, Some(who), GameMessage::InvitationDeclined { seat })
    }

    fn pass(game: &mut GameSession, seat: SeatId, to: &str) -> Result<Applied, ApplyError> {
        game.apply(
            GameCommand::System(SystemMessage::InvitationPassed {
                seat,
                to: player(to),
            }),
            NOW,
        )
    }

    fn picture(game: &GameSession) -> Picture {
        (
            game.version(),
            game.turn(),
            game.status,
            game.seats().to_vec(),
        )
    }

    type Picture = (i64, i64, GameStatus, Vec<Seat>);

    /// A refusal changes nothing and moves no counter.
    fn refused(
        result: Result<Applied, ApplyError>,
        game: &GameSession,
        before: &Picture,
        why: ApplyError,
    ) {
        assert_eq!(result.unwrap_err(), why);
        assert_eq!(&picture(game), before, "a refusal changes nothing");
    }

    fn snapshot(game: &GameSession) -> Picture {
        picture(game)
    }

    // ---- accepting ---------------------------------------------------------

    #[test]
    fn anybody_may_take_an_open_seat_and_it_shows_the_name_they_give() {
        let mut game = creators_game();
        let id = open(&mut game);
        let (version, turn) = (game.version(), game.turn());

        let applied = send(
            &mut game,
            Some("bob"),
            GameMessage::InvitationAccepted { seat: id },
        );
        // No lookup was handed over: the seat keeps its name.
        let applied = applied.unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::InvitationAccepted { seat: id })
        );
        assert_eq!(applied.info, None);
        assert_eq!(
            (applied.version, game.version()),
            (version + 1, version + 1)
        );
        assert_eq!(game.turn(), turn, "an invitation answered is not a turn");
        let seat = game.seat(id).unwrap();
        assert_eq!(seat.state, SeatState::Claimed);
        assert_eq!(seat.holder(), Some("bob"));
        assert_eq!(seat.display_name, "Open seat");
    }

    #[test]
    fn the_name_the_game_service_looked_up_replaces_the_placeholder() {
        let mut game = creators_game();
        let id = open(&mut game);
        game.apply(
            GameCommand::sent_by(
                Some(player("bob")),
                GameMessage::InvitationAccepted { seat: id },
            )
            .resolving(Resolved {
                display_name: "Bob".into(),
                ..Resolved::default()
            }),
            NOW,
        )
        .unwrap();
        assert_eq!(game.seat(id).unwrap().display_name, "Bob");
    }

    #[test]
    fn a_seat_by_name_is_the_addressees_alone_to_accept() {
        let mut game = creators_game();
        let id = named(&mut game, "bob");
        let before = snapshot(&game);

        let wrong = accept(&mut game, "mallory", id);
        refused(wrong, &game, &before, ApplyError::NotYourInvitation);
        let nobody = send(
            &mut game,
            None,
            GameMessage::InvitationAccepted { seat: id },
        );
        refused(nobody, &game, &before, ApplyError::NotYourInvitation);

        accept(&mut game, "bob", id).unwrap();
        assert_eq!(game.seat(id).unwrap().holder(), Some("bob"));
    }

    #[test]
    fn an_emailed_link_is_nobodys_to_accept_until_it_is_claimed() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        let before = snapshot(&game);

        let unclaimed = accept(&mut game, "bob", id);
        refused(unclaimed, &game, &before, ApplyError::NotYourInvitation);

        // INV-2, INV-5: the pass names bob and accepts nothing for him.
        pass(&mut game, id, "bob").unwrap();
        assert!(game.seat(id).unwrap().is_pending());
        let other = accept(&mut game, "carol", id);
        assert_eq!(other.unwrap_err(), ApplyError::NotYourInvitation);

        accept(&mut game, "bob", id).unwrap();
        assert_eq!(game.seat(id).unwrap().holder(), Some("bob"));
    }

    #[test]
    fn a_seat_can_be_taken_once_and_the_second_taker_is_told_it_is_gone() {
        let mut game = creators_game();
        let id = open(&mut game);
        accept(&mut game, "bob", id).unwrap();
        let before = snapshot(&game);

        let second = accept(&mut game, "carol", id);
        refused(second, &game, &before, ApplyError::InvitationNotAvailable);
        let by_holder = accept(&mut game, "bob", id);
        refused(
            by_holder,
            &game,
            &before,
            ApplyError::InvitationNotAvailable,
        );
    }

    #[test]
    fn a_spent_seat_cannot_be_accepted() {
        let mut game = creators_game();
        let id = named(&mut game, "bob");
        send(
            &mut game,
            Some("alice"),
            GameMessage::SeatWithdrawn { seat: id },
        )
        .unwrap();
        let before = snapshot(&game);
        let refusal = accept(&mut game, "bob", id);
        refused(refusal, &game, &before, ApplyError::SeatSpent);
    }

    #[test]
    fn an_unknown_seat_is_refused() {
        let mut game = creators_game();
        let before = snapshot(&game);
        let refusal = accept(&mut game, "bob", SeatId(9));
        refused(
            refusal,
            &game,
            &before,
            ApplyError::UnknownSeatId(SeatId(9)),
        );
    }

    /// 71-04, *An invitation to an aborted game says the game was aborted*:
    /// the abort is checked first, whatever else is true of the seat.
    #[test]
    fn an_aborted_game_says_so_before_anything_else_about_the_invitation() {
        let mut game = creators_game();
        let open_seat = open(&mut game);
        let named_seat = named(&mut game, "bob");
        let spent = open(&mut game);
        send(
            &mut game,
            Some("alice"),
            GameMessage::SeatWithdrawn { seat: spent },
        )
        .unwrap();
        send(&mut game, Some("alice"), GameMessage::Abort).unwrap();
        let before = snapshot(&game);

        for seat in [open_seat, named_seat, spent, SeatId(99)] {
            let accepted = accept(&mut game, "mallory", seat);
            refused(accepted, &game, &before, ApplyError::GameAborted);
            let declined = decline(&mut game, "mallory", seat);
            refused(declined, &game, &before, ApplyError::GameAborted);
            let passed = pass(&mut game, seat, "mallory");
            refused(passed, &game, &before, ApplyError::GameAborted);
        }
    }

    #[test]
    fn a_game_under_way_is_not_waiting_for_an_answer() {
        let mut game = creators_game();
        let id = open(&mut game);
        accept(&mut game, "bob", id).unwrap();
        send(&mut game, Some("alice"), GameMessage::Start).unwrap();
        let before = snapshot(&game);
        let why = ApplyError::SeatChangeAfterStart(SeatChange::Invitation);

        let accepted = accept(&mut game, "carol", id);
        refused(accepted, &game, &before, why.clone());
        let declined = decline(&mut game, "bob", id);
        refused(declined, &game, &before, why.clone());
        let passed = pass(&mut game, id, "carol");
        refused(passed, &game, &before, why);
    }

    // ---- declining ---------------------------------------------------------

    #[test]
    fn the_addressee_declining_spends_the_seat_and_it_keeps_their_name() {
        let mut game = creators_game();
        let id = named(&mut game, "bob");
        let (version, turn) = (game.version(), game.turn());

        let applied = decline(&mut game, "bob", id).unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::InvitationDeclined { seat: id })
        );
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        let seat = game.seat(id).unwrap();
        assert_eq!(seat.state, SeatState::Declined);
        assert!(seat.is_spent());
        assert_eq!(seat.player, Some(player("bob")), "who said no is kept");
        assert_eq!(seat.holder(), None, "and holds nothing");

        // Declined is terminal (GAME-9).
        let before = snapshot(&game);
        let again = decline(&mut game, "bob", id);
        refused(again, &game, &before, ApplyError::SeatSpent);
        let accepting = accept(&mut game, "bob", id);
        refused(accepting, &game, &before, ApplyError::SeatSpent);
    }

    #[test]
    fn only_the_addressee_may_decline_so_an_open_seat_cannot_be_declined() {
        let mut game = creators_game();
        let by_name = named(&mut game, "bob");
        let open_seat = open(&mut game);
        let emailed_seat = emailed(&mut game);
        pass(&mut game, emailed_seat, "carol").unwrap();
        let before = snapshot(&game);

        let stranger = decline(&mut game, "mallory", by_name);
        refused(stranger, &game, &before, ApplyError::NotYourInvitation);
        let nobody_for_open = decline(&mut game, "mallory", open_seat);
        refused(
            nobody_for_open,
            &game,
            &before,
            ApplyError::NotYourInvitation,
        );
        let no_sender = send(
            &mut game,
            None,
            GameMessage::InvitationDeclined { seat: by_name },
        );
        refused(no_sender, &game, &before, ApplyError::NotYourInvitation);

        // The player a link was passed to may decline it.
        decline(&mut game, "carol", emailed_seat).unwrap();
        assert_eq!(
            game.seat(emailed_seat).unwrap().player,
            Some(player("carol"))
        );
    }

    #[test]
    fn a_seat_already_held_cannot_be_declined() {
        let mut game = creators_game();
        let id = open(&mut game);
        accept(&mut game, "bob", id).unwrap();
        let before = snapshot(&game);
        let refusal = decline(&mut game, "bob", id);
        refused(refusal, &game, &before, ApplyError::InvitationNotAvailable);
    }

    // ---- passing -----------------------------------------------------------

    #[test]
    fn passing_names_the_addressee_and_moves_the_version_only() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        let invitation = game.seat(id).unwrap().invitation.clone();
        let invitation_id = game.seat(id).unwrap().pending_invitation().cloned();
        let (version, turn) = (game.version(), game.turn());

        let applied = pass(&mut game, id, "bob").unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::InvitationPassed { seat: id })
        );
        assert_eq!((applied.version, game.turn()), (version + 1, turn));
        let seat = game.seat(id).unwrap();
        assert_eq!(
            seat.state,
            SeatState::Invited {
                id: invitation_id.clone().unwrap(),
                addressee: Some(player("bob"))
            },
            "still invited, now with an addressee"
        );
        assert_eq!(seat.invitation, invitation, "one invitation for life");
        assert_eq!(seat.pending_invitation(), invitation_id.as_ref());
        assert_eq!(seat.holder(), None, "passing accepts nothing (INV-5)");
    }

    #[test]
    fn of_two_claims_the_second_finds_an_addressee_and_is_refused() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        pass(&mut game, id, "bob").unwrap();
        let before = snapshot(&game);

        let second = pass(&mut game, id, "carol");
        refused(second, &game, &before, ApplyError::InvitationNotAvailable);
    }

    #[test]
    fn a_claim_by_the_account_it_passed_to_succeeds_and_applies_nothing() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        pass(&mut game, id, "bob").unwrap();
        let before = snapshot(&game);

        let again = pass(&mut game, id, "bob").unwrap();
        assert_eq!(again.event, None);
        assert_eq!(again.info, None);
        assert_eq!(again.version, game.version());
        assert_eq!(before, picture(&game), "INV-8: nothing is applied");

        // Nor is it refused once bob has taken the seat.
        accept(&mut game, "bob", id).unwrap();
        let version = game.version();
        let after = pass(&mut game, id, "bob").unwrap();
        assert_eq!((after.event, after.version), (None, version));
    }

    #[test]
    fn a_named_seat_already_has_its_addressee_so_nobody_else_can_claim_it() {
        let mut game = creators_game();
        let id = named(&mut game, "bob");
        let before = snapshot(&game);
        let stranger = pass(&mut game, id, "mallory");
        refused(stranger, &game, &before, ApplyError::InvitationNotAvailable);
        assert_eq!(pass(&mut game, id, "bob").unwrap().event, None);
    }

    #[test]
    fn a_spent_or_held_seat_cannot_be_claimed() {
        let mut game = creators_game();
        let held = open(&mut game);
        accept(&mut game, "bob", held).unwrap();
        let spent = emailed(&mut game);
        send(
            &mut game,
            Some("alice"),
            GameMessage::SeatWithdrawn { seat: spent },
        )
        .unwrap();
        let before = snapshot(&game);

        let held_seat = pass(&mut game, held, "carol");
        refused(
            held_seat,
            &game,
            &before,
            ApplyError::InvitationNotAvailable,
        );
        let spent_seat = pass(&mut game, spent, "carol");
        refused(
            spent_seat,
            &game,
            &before,
            ApplyError::InvitationNotAvailable,
        );
    }

    // ---- a keep ------------------------------------------------------------

    #[test]
    fn a_keep_on_a_waiting_game_moves_the_version_only() {
        let mut game = creators_game();
        let (version, turn) = (game.version(), game.turn());

        let applied = send(&mut game, Some("alice"), GameMessage::KeepRequested).unwrap();

        assert_eq!(applied.event, Some(GameEvent::KeepRequested));
        assert_eq!(applied.info, None);
        assert_eq!((applied.version, game.turn()), (version + 1, turn));
    }

    #[test]
    fn a_keep_after_the_start_succeeds_with_nothing_applied() {
        for end in [None, Some(GameMessage::Abort)] {
            let mut game = creators_game();
            let id = open(&mut game);
            accept(&mut game, "bob", id).unwrap();
            match end {
                None => {
                    send(&mut game, Some("alice"), GameMessage::Start).unwrap();
                }
                Some(message) => {
                    send(&mut game, Some("alice"), message).unwrap();
                }
            }
            let before = snapshot(&game);

            let applied = send(&mut game, Some("alice"), GameMessage::KeepRequested).unwrap();

            assert_eq!(applied.event, None, "no log row, nothing published");
            assert_eq!(applied.info, Some(InfoReason::GameAlreadyStarted));
            assert_eq!(applied.version, game.version());
            assert_eq!(before, picture(&game), "no version moves");
        }
    }

    #[test]
    fn a_keep_on_a_finished_game_succeeds_with_nothing_applied() {
        let mut game = creators_game();
        let id = open(&mut game);
        accept(&mut game, "bob", id).unwrap();
        send(&mut game, Some("alice"), GameMessage::Start).unwrap();
        send(&mut game, Some("alice"), GameMessage::Resign { seat: 0 }).unwrap();
        assert_eq!(game.status, GameStatus::Finished);
        let before = snapshot(&game);

        let applied = send(&mut game, Some("alice"), GameMessage::KeepRequested).unwrap();

        assert_eq!(applied.event, None);
        assert_eq!(applied.info, Some(InfoReason::GameAlreadyStarted));
        assert_eq!(before, picture(&game));
    }

    // ---- what a viewer may see ---------------------------------------------

    fn seen(
        game: &GameSession,
        seat: SeatId,
        viewer: Option<&str>,
        creator: bool,
    ) -> Option<game_wire::Invitation> {
        let viewer = viewer.map(player);
        game.seat(seat)
            .unwrap()
            .invitation_seen_by(viewer.as_ref(), creator)
    }

    #[test]
    fn a_seat_by_name_shows_its_player_to_everybody() {
        let mut game = creators_game();
        let id = named(&mut game, "bob");
        let shown = Some(game_wire::Invitation::ByName {
            addressee: player("bob"),
        });
        for (viewer, creator) in [
            (Some("alice"), true),
            (Some("bob"), false),
            (Some("carol"), false),
            (None, false),
        ] {
            assert_eq!(seen(&game, id, viewer, creator), shown);
        }
    }

    #[test]
    fn a_seat_by_email_shows_the_address_to_the_creator_and_the_addressee_to_the_addressee() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        pass(&mut game, id, "bob").unwrap();
        let address = Some("e@example.com".to_string());

        assert_eq!(
            seen(&game, id, Some("alice"), true),
            Some(game_wire::Invitation::Email {
                addressee: None,
                address: address.clone()
            }),
            "the creator sees the address they typed, and not who it passed to"
        );
        assert_eq!(
            seen(&game, id, Some("bob"), false),
            Some(game_wire::Invitation::Email {
                addressee: Some(player("bob")),
                address: None
            }),
            "the addressee sees themselves"
        );
        for (viewer, creator) in [(Some("carol"), false), (None, false)] {
            assert_eq!(
                seen(&game, id, viewer, creator),
                Some(game_wire::Invitation::Email {
                    addressee: None,
                    address: None
                }),
                "everybody else sees an invited seat and nothing more"
            );
        }
    }

    #[test]
    fn an_open_seat_shows_nothing_and_a_seat_not_invited_shows_no_invitation() {
        let mut game = creators_game();
        let id = open(&mut game);
        for (viewer, creator) in [(Some("alice"), true), (Some("bob"), false), (None, false)] {
            assert_eq!(
                seen(&game, id, viewer, creator),
                Some(game_wire::Invitation::Open)
            );
        }
        accept(&mut game, "bob", id).unwrap();
        assert_eq!(seen(&game, id, Some("alice"), true), None);
        assert_eq!(seen(&game, SeatId(0), Some("alice"), true), None);
    }

    /// 71-04, *Who may accept*: anybody may take an open seat, so it is accepted
    /// directly and no pass locks it to one account.
    #[test]
    fn a_pass_on_an_open_seat_is_refused_and_the_seat_stays_open_to_all() {
        let mut game = creators_game();
        let seat = open(&mut game);
        let before = picture(&game);

        assert_eq!(
            pass(&mut game, seat, "bob").unwrap_err(),
            ApplyError::InvitationNotAvailable
        );

        assert_eq!(picture(&game), before, "a refusal changes nothing");
        accept(&mut game, "carol", seat).expect("anybody takes an open seat");
    }

    /// A seat nothing was sent for takes the ID the invitation is sent under,
    /// once; any other seat has one already.
    #[test]
    fn sending_a_staged_seat_replaces_its_derived_id_once() {
        let mut game = creators_game();
        let seat = open(&mut game);
        let derived = crate::game_state::unsent_invitation_id(&game.id, seat);
        if let SeatState::Invited { id, .. } = &mut game.seats_mut()[1].state {
            *id = derived.clone();
        }
        assert!(game.seat(seat).unwrap().is_unsent(&game.id));
        let sent = |game: &mut GameSession, to: InvitationId| {
            game.apply(
                GameCommand::System(SystemMessage::InvitationSent {
                    seat,
                    invitation: to,
                }),
                NOW,
            )
        };
        let version = game.version();

        let applied = sent(&mut game, InvitationId("minted".into())).unwrap();

        assert_eq!(applied.event, Some(GameEvent::InvitationSent { seat }));
        assert_eq!(game.version(), version + 1);
        assert_eq!(
            game.seat(seat).unwrap().pending_invitation(),
            Some(&InvitationId("minted".into()))
        );
        assert!(!game.seat(seat).unwrap().is_unsent(&game.id));
        assert_eq!(
            sent(&mut game, InvitationId("again".into())).unwrap_err(),
            ApplyError::InvitationNotAvailable,
            "a seat already sent keeps the ID it was sent under"
        );
    }
}
