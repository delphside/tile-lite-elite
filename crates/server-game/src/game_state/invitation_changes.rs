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
use super::{GameSession, Invitation, Seat, SeatState};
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
        sender: &PlayerId,
        resolved: Option<Resolved>,
    ) -> Result<GameEvent, ApplyError> {
        self.check_invitations_open()?;
        let seat = self.seat_mut(id)?;
        let player = match &seat.state {
            SeatState::Invited { addressee, .. } => match (addressee, &seat.invitation) {
                (Some(addressee), _) if addressee != sender => {
                    return Err(ApplyError::NotYourInvitation);
                }
                (Some(_), _) | (None, Some(Invitation::Open)) => sender.clone(),
                (None, _) => return Err(ApplyError::NotYourInvitation),
            },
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
        sender: &PlayerId,
    ) -> Result<GameEvent, ApplyError> {
        self.check_invitations_open()?;
        let seat = self.seat_mut(id)?;
        let addressee = match &seat.state {
            SeatState::Invited { addressee, .. } => match addressee {
                Some(addressee) if addressee == sender => addressee.clone(),
                _ => return Err(ApplyError::NotYourInvitation),
            },
            SeatState::Declined | SeatState::Withdrawn => return Err(ApplyError::SeatSpent),
            _ => return Err(ApplyError::InvitationNotAvailable),
        };
        seat.player = Some(addressee);
        seat.state = SeatState::Declined;
        // The game leaves the addressee's list in the same change (DEL-5).
        seat.hidden_by_player = true;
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
                GameCommand::sent_by(player("alice"), GameMessage::SeatAdded { seat })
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
        sender: &str,
        message: GameMessage,
    ) -> Result<Applied, ApplyError> {
        game.apply(GameCommand::sent_by(player(sender), message), NOW)
    }

    fn accept(game: &mut GameSession, who: &str, seat: SeatId) -> Result<Applied, ApplyError> {
        send(game, who, GameMessage::InvitationAccepted { seat })
    }

    fn decline(game: &mut GameSession, who: &str, seat: SeatId) -> Result<Applied, ApplyError> {
        send(game, who, GameMessage::InvitationDeclined { seat })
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
            "bob",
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
            GameCommand::sent_by(player("bob"), GameMessage::InvitationAccepted { seat: id })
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
        send(&mut game, "alice", GameMessage::SeatWithdrawn { seat: id }).unwrap();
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
            "alice",
            GameMessage::SeatWithdrawn { seat: spent },
        )
        .unwrap();
        send(&mut game, "alice", GameMessage::Abort).unwrap();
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
        send(&mut game, "alice", GameMessage::Start).unwrap();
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
        assert!(seat.hidden_by_player, "the game leaves their list (DEL-5)");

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
            "alice",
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

        let applied = send(&mut game, "alice", GameMessage::KeepRequested).unwrap();

        assert_eq!(applied.event, Some(GameEvent::KeepRequested));
        assert_eq!(applied.info, None);
        assert_eq!((applied.version, game.turn()), (version + 1, turn));
    }

    #[test]
    fn a_keep_after_the_start_succeeds_with_nothing_applied() {
        let mut game = creators_game();
        let id = open(&mut game);
        accept(&mut game, "bob", id).unwrap();
        send(&mut game, "alice", GameMessage::Start).unwrap();
        let before = snapshot(&game);

        let applied = send(&mut game, "alice", GameMessage::KeepRequested).unwrap();

        assert_eq!(applied.event, None, "no log row, nothing published");
        assert_eq!(applied.info, Some(InfoReason::GameAlreadyStarted));
        assert_eq!(applied.version, game.version());
        assert_eq!(before, picture(&game), "no version moves");
    }

    /// The game never started, so it is not told it did.
    #[test]
    fn a_keep_on_an_aborted_game_is_refused() {
        let mut game = creators_game();
        let id = open(&mut game);
        accept(&mut game, "bob", id).unwrap();
        send(&mut game, "alice", GameMessage::Abort).unwrap();
        let before = snapshot(&game);

        let refusal = send(&mut game, "alice", GameMessage::KeepRequested).unwrap_err();

        assert_eq!(refusal, ApplyError::GameAborted);
        assert_eq!(before, picture(&game));
    }

    #[test]
    fn a_keep_on_a_finished_game_succeeds_with_nothing_applied() {
        let mut game = creators_game();
        let id = open(&mut game);
        accept(&mut game, "bob", id).unwrap();
        send(&mut game, "alice", GameMessage::Start).unwrap();
        send(&mut game, "alice", GameMessage::Resign { seat: 0 }).unwrap();
        assert_eq!(game.status, GameStatus::Finished);
        let before = snapshot(&game);

        let applied = send(&mut game, "alice", GameMessage::KeepRequested).unwrap();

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

    // ---- the sweep of WP A's acceptance, the second half ---------------------

    /// GAME-9 (71-test-wp-a): a seat that is declined or withdrawn stays spent
    /// (accept, decline and withdraw on it are each refused and change
    /// nothing), and inviting the same player again, after the spend or beside
    /// a seat still `Invited`, adds a new seat with a new invitation ID, so the
    /// first keeps its own.
    #[test]
    fn a_spent_seat_stays_spent_and_inviting_the_player_again_adds_a_new_seat() {
        for how in ["declined", "withdrawn"] {
            let mut game = creators_game();
            let first = named(&mut game, "bob");
            let first_invitation = game
                .seat(first)
                .unwrap()
                .pending_invitation()
                .cloned()
                .expect("an invited seat has its invitation");
            let spent = if how == "declined" {
                decline(&mut game, "bob", first).unwrap();
                SeatState::Declined
            } else {
                send(
                    &mut game,
                    "alice",
                    GameMessage::SeatWithdrawn { seat: first },
                )
                .unwrap();
                SeatState::Withdrawn
            };
            assert_eq!(game.seat(first).unwrap().state, spent, "{how}");
            let before = snapshot(&game);
            let tries = [
                ("accept", accept(&mut game, "bob", first)),
                ("decline", decline(&mut game, "bob", first)),
                (
                    "withdraw by the creator",
                    send(
                        &mut game,
                        "alice",
                        GameMessage::SeatWithdrawn { seat: first },
                    ),
                ),
                (
                    "withdraw by its player",
                    send(&mut game, "bob", GameMessage::SeatWithdrawn { seat: first }),
                ),
            ];
            for (what, result) in tries {
                assert_eq!(
                    result.unwrap_err(),
                    ApplyError::SeatSpent,
                    "{how}: {what} of a spent seat"
                );
            }
            assert_eq!(snapshot(&game), before, "{how}: a refusal changes nothing");

            // The same player again: a new seat, its own invitation.
            let second = named(&mut game, "bob");
            assert_ne!(second, first, "{how}: a new seat, not the old one");
            let invitation = game.seat(second).unwrap().pending_invitation().cloned();
            assert!(invitation.is_some() && invitation.as_ref() != Some(&first_invitation));
            assert!(matches!(
                game.seat(second).unwrap().state,
                SeatState::Invited { .. }
            ));
            assert_eq!(game.seat(first).unwrap().state, spent, "{how}: still spent");

            // And beside a seat still `Invited`: a third, with another ID.
            let third = named(&mut game, "bob");
            let ids: Vec<_> = [second, third]
                .iter()
                .map(|id| game.seat(*id).unwrap().pending_invitation().cloned())
                .collect();
            assert!(
                ids[0].is_some() && ids[1].is_some() && ids[0] != ids[1],
                "{how}"
            );
            accept(&mut game, "bob", second).unwrap();
            assert!(
                matches!(game.seat(third).unwrap().state, SeatState::Invited { .. }),
                "{how}: answering one invitation leaves the other as it was"
            );
            assert_eq!(
                game.seat(third).unwrap().pending_invitation().cloned(),
                ids[1]
            );
        }
    }

    /// 71-04 and 71-functional's *Once a game has left Waiting*: adding,
    /// accepting, declining, claiming, withdrawing and swapping a seat are each
    /// refused with `GameNotWaiting`, an accept, decline or claim on an
    /// `Aborted` game with `GameAborted`, and each succeeds on a `Waiting` game.
    #[test]
    fn once_a_game_has_left_waiting_every_seat_message_is_refused_and_each_succeeds_while_it_waits()
    {
        use api::Reason;
        let messages = |seat: SeatId| -> Vec<(&'static str, GameCommand)> {
            vec![
                (
                    "add",
                    GameCommand::sent_by(
                        player("alice"),
                        GameMessage::SeatAdded {
                            seat: NewSeat::Open,
                        },
                    )
                    .resolving(Resolved {
                        display_name: "Open seat".into(),
                        ..Resolved::default()
                    }),
                ),
                (
                    "accept",
                    GameCommand::sent_by(player("carol"), GameMessage::InvitationAccepted { seat }),
                ),
                (
                    "decline",
                    GameCommand::sent_by(player("bob"), GameMessage::InvitationDeclined { seat }),
                ),
                (
                    "claim",
                    GameCommand::System(SystemMessage::InvitationPassed {
                        seat,
                        to: player("carol"),
                    }),
                ),
                (
                    "withdraw",
                    GameCommand::sent_by(player("alice"), GameMessage::SeatWithdrawn { seat }),
                ),
                (
                    "swap",
                    GameCommand::sent_by(
                        player("alice"),
                        GameMessage::SeatsSwapped {
                            a: SeatId(0),
                            b: seat,
                        },
                    ),
                ),
            ]
        };

        // On a Waiting game each succeeds.
        let mut waiting = creators_game();
        let bob_seat = open(&mut waiting);
        accept(&mut waiting, "bob", bob_seat).expect("accept an open seat");
        let carol_seat = named(&mut waiting, "carol");
        decline(&mut waiting, "carol", carol_seat).expect("decline");
        let dave_seat = named(&mut waiting, "dave");
        send(
            &mut waiting,
            "alice",
            GameMessage::SeatWithdrawn { seat: dave_seat },
        )
        .expect("withdraw");
        let link = emailed(&mut waiting);
        pass(&mut waiting, link, "erin").expect("claim");
        send(
            &mut waiting,
            "alice",
            GameMessage::SeatsSwapped {
                a: SeatId(0),
                b: bob_seat,
            },
        )
        .expect("swap");
        // (the first of the six, an add, is the open seat above)

        // Once it has left Waiting, each is refused and changes nothing.
        let under_way = || {
            let mut game = creators_game();
            let seat = open(&mut game);
            accept(&mut game, "bob", seat).unwrap();
            send(&mut game, "alice", GameMessage::Start).unwrap();
            (game, seat)
        };
        let finished = || {
            let (mut game, seat) = under_way();
            send(&mut game, "alice", GameMessage::Resign { seat: 0 }).unwrap();
            assert_eq!(game.status, GameStatus::Finished);
            (game, seat)
        };
        let aborted = || {
            let mut game = creators_game();
            let seat = open(&mut game);
            accept(&mut game, "bob", seat).unwrap();
            send(&mut game, "alice", GameMessage::Abort).unwrap();
            (game, seat)
        };
        type Make<'a> = &'a dyn Fn() -> (GameSession, SeatId);
        let states: [(&str, Make); 3] = [
            ("Active", &under_way),
            ("Finished", &finished),
            ("Aborted", &aborted),
        ];
        for (state, make) in states {
            let (mut game, seat) = make();
            for (what, command) in messages(seat) {
                let before = snapshot(&game);
                let error = game
                    .apply(command, NOW)
                    .expect_err(&format!("{what} on a game {state}"));
                let wanted = match (state, what) {
                    ("Aborted", "accept" | "decline" | "claim") => Reason::GameAborted,
                    _ => Reason::GameNotWaiting,
                };
                assert_eq!(
                    crate::game_state::Refusal::from(error).reason,
                    wanted,
                    "{what} on a game {state}"
                );
                assert_eq!(snapshot(&game), before, "{what} on a game {state}");
            }
        }
    }

    /// GAME-12 (71-03's chat table): who may post in each state of a game, and
    /// how long a message may be, in characters.
    #[test]
    fn who_may_chat_in_each_state_of_a_game_and_how_long_a_message_may_be() {
        let chat = |game: &mut GameSession, who: &str, body: &str| {
            send(game, who, GameMessage::ChatPosted { body: body.into() })
        };

        // Alice sits; Bob holds a seat (`Claimed`), Carol is invited and has
        // not answered, Dave declined, Erin was withdrawn. The creator is Alice
        // or, holding no seat, Zed.
        let waiting = |creator: &str| {
            let sender = creator.to_string();
            let mut game = GameSession::new(
                "chat".to_string(),
                vec![Seat::claimed(
                    Some(player("alice")),
                    "Alice".to_string(),
                    SeatKind::Human,
                    None,
                )],
                Some(sender.clone()),
                7,
                VariantRules::official(),
                3600,
            );
            let add = |game: &mut GameSession, seat: NewSeat, who: Option<&str>| {
                let applied = game
                    .apply(
                        GameCommand::sent_by(player(&sender), GameMessage::SeatAdded { seat })
                            .resolving(Resolved {
                                player: who.map(player),
                                display_name: who.unwrap_or("Open seat").into(),
                                engine_id: None,
                            }),
                        NOW,
                    )
                    .unwrap();
                match applied.event {
                    Some(GameEvent::SeatAdded { seat }) => seat,
                    other => panic!("{other:?}"),
                }
            };
            let bob = add(&mut game, NewSeat::Open, None);
            accept(&mut game, "bob", bob).unwrap();
            let by_name = |who: &str| NewSeat::ByName {
                display_name: who.into(),
            };
            let _carol = add(&mut game, by_name("carol"), Some("carol"));
            let dave = add(&mut game, by_name("dave"), Some("dave"));
            decline(&mut game, "dave", dave).unwrap();
            let erin = add(&mut game, by_name("erin"), Some("erin"));
            send(
                &mut game,
                &sender,
                GameMessage::SeatWithdrawn { seat: erin },
            )
            .unwrap();
            game
        };

        // Waiting, and aborted from Waiting.
        for creator in ["alice", "zed"] {
            for aborted in [false, true] {
                let mut game = waiting(creator);
                if aborted {
                    send(&mut game, creator, GameMessage::Abort).unwrap();
                }
                let state = if aborted {
                    "aborted from Waiting"
                } else {
                    "Waiting"
                };
                // The abort cancels Carol's invitation (GAME-1), so she is no
                // longer an unanswered invitee.
                let invitees: &[&str] = if aborted { &[] } else { &["carol"] };
                for who in [creator, "alice", "bob"].iter().chain(invitees) {
                    chat(&mut game, who, "hello")
                        .unwrap_or_else(|error| panic!("{who} in a game {state}: {error:?}"));
                }
                let refused: &[&str] = if aborted {
                    &["carol", "dave", "erin", "mallory"]
                } else {
                    &["dave", "erin", "mallory"]
                };
                for who in refused {
                    assert_eq!(
                        chat(&mut game, who, "hello").unwrap_err(),
                        ApplyError::NotSeated,
                        "{who} in a game {state}"
                    );
                }
                if !aborted {
                    // Given a new `Invited` seat in the game, a decliner posts.
                    named(&mut game, "dave");
                    chat(&mut game, "dave", "back again").expect("a new invitation");
                }
            }
        }

        // Active, Finished, and aborted from Active: the seats that played, or
        // left, post; the seats the start dropped, and strangers, do not.
        let mut active = waiting("alice");
        let carol_seat = active
            .seats()
            .iter()
            .find(|seat| seat.player.as_ref() == Some(&player("carol")))
            .map(|seat| seat.id)
            .unwrap();
        accept(&mut active, "carol", carol_seat).unwrap();
        send(&mut active, "alice", GameMessage::Start).unwrap();
        send(&mut active, "carol", GameMessage::Resign { seat: 2 }).unwrap();
        let mut aborted = active.clone();
        send(&mut aborted, "alice", GameMessage::Abort).unwrap();
        let mut finished = active.clone();
        send(&mut finished, "bob", GameMessage::Resign { seat: 1 }).unwrap();
        assert_eq!(finished.status, GameStatus::Finished);
        for (state, mut game) in [
            ("Active", active),
            ("Finished", finished),
            ("Aborted", aborted),
        ] {
            for who in ["alice", "bob", "carol"] {
                chat(&mut game, who, "gg")
                    .unwrap_or_else(|error| panic!("{who} in a game {state}: {error:?}"));
            }
            for who in ["dave", "erin", "mallory"] {
                assert_eq!(
                    chat(&mut game, who, "gg").unwrap_err(),
                    ApplyError::NotSeated,
                    "{who} in a game {state}"
                );
            }
        }

        // 1,000 characters are accepted, 1,001 and a blank message are not.
        let mut game = waiting("alice");
        let thousand = "é".repeat(1_000);
        chat(&mut game, "alice", &thousand).expect("1,000 characters, 2,000 bytes");
        assert_eq!(
            chat(&mut game, "alice", &"é".repeat(1_001)).unwrap_err(),
            ApplyError::ChatTooLong { length: 1_001 }
        );
        for blank in ["", "   ", "\n\t "] {
            assert_eq!(
                chat(&mut game, "alice", blank).unwrap_err(),
                ApplyError::ChatEmpty,
                "{blank:?}"
            );
        }
    }
}
