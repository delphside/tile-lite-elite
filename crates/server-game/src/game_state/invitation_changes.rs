//! The answers to an invitation (71-03, *One version, moved in one place*;
//! 71-04, *Who may accept*): what accepting and declining one, by message or
//! by its emailed link, do to a game.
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
    /// seat: the abort first, so a seat already held, declined or withdrawn
    /// still says the game was aborted (71-04), then the start.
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
    /// An emailed seat with no addressee is nobody's to accept by message: its
    /// link accepts it ([`Self::accept_by_link`]).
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
        take(seat, player, resolved.map(|lookup| lookup.display_name));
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

    /// The link's holder, signed in as `by`, takes an emailed seat that is
    /// still `Invited` and addressed to nobody else (INV-2, INV-3). `None`
    /// where `by` already holds the seat of a waiting game: nothing changes.
    pub(super) fn accept_by_link(
        &mut self,
        id: SeatId,
        by: &PlayerId,
        display_name: String,
    ) -> Result<Option<GameEvent>, ApplyError> {
        self.check_invitations_open()?;
        let seat = self.seat_mut(id)?;
        if seat.holder() == Some(by.0.as_str()) {
            return Ok(None);
        }
        match (&seat.invitation, &seat.state) {
            (Some(Invitation::ByEmail { .. }), SeatState::Invited { addressee, .. })
                if addressee.as_ref().is_none_or(|addressee| addressee == by) => {}
            _ => return Err(ApplyError::InvitationNotAvailable),
        }
        take(seat, by.clone(), Some(display_name));
        Ok(Some(GameEvent::InvitationAccepted { seat: id }))
    }

    /// The link's holder says no, with no account, so the spent seat names
    /// nobody and keeps its own name. Only an emailed seat still `Invited` and
    /// addressed to nobody: one associated with an account is that player's to
    /// answer (INV-4, INV-5).
    pub(super) fn decline_by_link(&mut self, id: SeatId) -> Result<GameEvent, ApplyError> {
        self.check_invitations_open()?;
        let seat = self.seat_mut(id)?;
        match (&seat.invitation, &seat.state) {
            (
                Some(Invitation::ByEmail { .. }),
                SeatState::Invited {
                    addressee: None, ..
                },
            ) => {}
            _ => return Err(ApplyError::InvitationNotAvailable),
        }
        seat.state = SeatState::Declined;
        Ok(GameEvent::InvitationDeclined { seat: id })
    }
}

/// The seat is `player`'s from now on, under the name they give; an empty one
/// leaves the seat's.
fn take(seat: &mut Seat, player: PlayerId, name: Option<String>) {
    seat.player = Some(player);
    seat.state = SeatState::Claimed;
    if let Some(name) = name.filter(|name| !name.is_empty()) {
        seat.display_name = name;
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

    fn link_accept(game: &mut GameSession, who: &str, seat: SeatId) -> Result<Applied, ApplyError> {
        game.apply(accepting_by_link(seat, who), NOW)
    }

    fn link_decline(game: &mut GameSession, seat: SeatId) -> Result<Applied, ApplyError> {
        game.apply(
            GameCommand::System(SystemMessage::LinkDeclined { seat }),
            NOW,
        )
    }

    fn accepting_by_link(seat: SeatId, who: &str) -> GameCommand {
        GameCommand::System(SystemMessage::LinkAccepted {
            seat,
            by: player(who),
            display_name: format!("{who} now"),
        })
    }

    /// Names the seat's addressee, as a verified address is to (INV-2); no
    /// command does yet (#439).
    fn address(game: &mut GameSession, seat: SeatId, to: &str) {
        let held = game
            .seats_mut()
            .iter_mut()
            .find(|held| held.id == seat)
            .unwrap();
        match &mut held.state {
            SeatState::Invited { addressee, .. } => *addressee = Some(player(to)),
            other => panic!("only an invited seat has an addressee: {other:?}"),
        }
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
    fn an_emailed_seat_with_no_addressee_is_nobodys_to_accept_by_message() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        let before = snapshot(&game);

        let by_message = accept(&mut game, "bob", id);
        refused(by_message, &game, &before, ApplyError::NotYourInvitation);

        address(&mut game, id, "bob");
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
        let declined_named = named(&mut game, "carol");
        decline(&mut game, "carol", declined_named).unwrap();
        let declined_link = emailed(&mut game);
        link_decline(&mut game, declined_link).unwrap();
        let accepted_link = emailed(&mut game);
        link_accept(&mut game, "dave", accepted_link).unwrap();
        let emailed_seat = emailed(&mut game);
        send(&mut game, "alice", GameMessage::Abort).unwrap();
        let before = snapshot(&game);

        for seat in [
            open_seat,
            named_seat,
            emailed_seat,
            spent,
            declined_named,
            declined_link,
            accepted_link,
            SeatId(99),
        ] {
            let accepted = accept(&mut game, "mallory", seat);
            refused(accepted, &game, &before, ApplyError::GameAborted);
            let declined = decline(&mut game, "mallory", seat);
            refused(declined, &game, &before, ApplyError::GameAborted);
            let accepted = link_accept(&mut game, "mallory", seat);
            refused(accepted, &game, &before, ApplyError::GameAborted);
            let declined = link_decline(&mut game, seat);
            refused(declined, &game, &before, ApplyError::GameAborted);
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
        let by_link = link_accept(&mut game, "carol", id);
        refused(by_link, &game, &before, why.clone());
        let by_link = link_decline(&mut game, id);
        refused(by_link, &game, &before, why);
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
        address(&mut game, emailed_seat, "carol");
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

        // The addressee of an emailed seat may decline it.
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

    // ---- by the emailed link ------------------------------------------------

    #[test]
    fn the_link_gives_the_seat_to_its_holder_in_one_change() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        let invitation = game.seat(id).unwrap().invitation.clone();
        let (version, turn) = (game.version(), game.turn());

        let applied = link_accept(&mut game, "bob", id).unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::InvitationAccepted { seat: id })
        );
        assert!(applied.event.unwrap().is_activity());
        assert_eq!((applied.version, game.turn()), (version + 1, turn));
        let seat = game.seat(id).unwrap();
        assert_eq!(seat.state, SeatState::Claimed);
        assert_eq!(seat.holder(), Some("bob"));
        assert_eq!(seat.display_name, "bob now");
        assert_eq!(seat.invitation, invitation, "one invitation for life");

        // The holder following it again changes nothing.
        let before = snapshot(&game);
        let again = link_accept(&mut game, "bob", id).unwrap();
        assert_eq!((again.event, again.version), (None, before.0));
        assert_eq!(picture(&game), before);

        // INV-3: it is answered once.
        let other = link_accept(&mut game, "carol", id);
        refused(other, &game, &before, ApplyError::InvitationNotAvailable);
        let declined = link_decline(&mut game, id);
        refused(declined, &game, &before, ApplyError::InvitationNotAvailable);
    }

    #[test]
    fn a_links_decline_spends_the_seat_and_names_nobody() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        let (version, turn) = (game.version(), game.turn());

        let applied = link_decline(&mut game, id).unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::InvitationDeclined { seat: id })
        );
        assert!(applied.event.unwrap().is_activity());
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        let seat = game.seat(id).unwrap();
        assert_eq!(seat.state, SeatState::Declined);
        assert_eq!(seat.player, None);
        assert_eq!(seat.display_name, "Eve", "it keeps its name");
        assert!(!seat.hidden_by_player, "there is no list to take it off");

        let before = snapshot(&game);
        let again = link_decline(&mut game, id);
        refused(again, &game, &before, ApplyError::InvitationNotAvailable);
        let accepting = link_accept(&mut game, "bob", id);
        refused(
            accepting,
            &game,
            &before,
            ApplyError::InvitationNotAvailable,
        );

        // The start drops it.
        let other = open(&mut game);
        accept(&mut game, "bob", other).unwrap();
        send(&mut game, "alice", GameMessage::Start).unwrap();
        assert!(game.seat(id).is_none());
    }

    #[test]
    fn a_link_gives_nothing_but_an_emailed_seat_still_invited() {
        let mut game = creators_game();
        let by_name = named(&mut game, "bob");
        let open_seat = open(&mut game);
        let held = emailed(&mut game);
        link_accept(&mut game, "carol", held).unwrap();
        let spent = emailed(&mut game);
        send(
            &mut game,
            "alice",
            GameMessage::SeatWithdrawn { seat: spent },
        )
        .unwrap();
        let before = snapshot(&game);
        let why = ApplyError::InvitationNotAvailable;

        for (seat, who) in [
            (by_name, "bob"),
            (by_name, "dave"),
            (open_seat, "dave"),
            (held, "dave"),
            (spent, "dave"),
        ] {
            let accepted = link_accept(&mut game, who, seat);
            refused(accepted, &game, &before, why.clone());
            let declined = link_decline(&mut game, seat);
            refused(declined, &game, &before, why.clone());
        }
        // A decline of a held seat is refused, though its holder follows it.
        let declined = link_decline(&mut game, held);
        refused(declined, &game, &before, why);
    }

    /// INV-4 and INV-5: an emailed seat with an addressee is theirs to answer.
    #[test]
    fn an_addressed_seats_link_is_its_addressees_alone_to_accept() {
        let mut game = creators_game();
        let id = emailed(&mut game);
        address(&mut game, id, "bob");
        let before = snapshot(&game);

        let other = link_accept(&mut game, "carol", id);
        refused(other, &game, &before, ApplyError::InvitationNotAvailable);
        let declined = link_decline(&mut game, id);
        refused(declined, &game, &before, ApplyError::InvitationNotAvailable);

        link_accept(&mut game, "bob", id).unwrap();
        assert_eq!(game.seat(id).unwrap().holder(), Some("bob"));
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
        address(&mut game, id, "bob");
        let address = Some("e@example.com".to_string());

        assert_eq!(
            seen(&game, id, Some("alice"), true),
            Some(game_wire::Invitation::Email {
                addressee: None,
                address: address.clone()
            }),
            "the creator sees the address they typed, and not the account behind it"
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
    /// accepting, declining (each by message or by link), withdrawing and
    /// swapping a seat are each refused with `GameNotWaiting`, an accept or a
    /// decline on an `Aborted` game with `GameAborted`, and each succeeds on a `Waiting` game.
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
                ("link accept", accepting_by_link(seat, "carol")),
                (
                    "link decline",
                    GameCommand::System(SystemMessage::LinkDeclined { seat }),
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
        link_accept(&mut waiting, "erin", link).expect("accept by link");
        let other_link = emailed(&mut waiting);
        link_decline(&mut waiting, other_link).expect("decline by link");
        send(
            &mut waiting,
            "alice",
            GameMessage::SeatsSwapped {
                a: SeatId(0),
                b: bob_seat,
            },
        )
        .expect("swap");
        // (the first of the seven, an add, is the open seat above)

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
                    ("Aborted", "accept" | "decline" | "link accept" | "link decline") => {
                        Reason::GameAborted
                    }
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
