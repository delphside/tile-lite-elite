//! What a creator may do to a whole game before it starts: change its edition
//! or its time per move, and call it off.
//!
//! Each is called only by `apply`, as the seat messages are
//! (`seat_changes.rs`): who sent the message is checked before it, and a
//! refusal here has changed nothing.

use api::GameStatus;
use api::settings::{MAX_MOVE_TIME_LIMIT_SECONDS, MIN_MOVE_TIME_LIMIT_SECONDS};
use game_wire::PlayerId;
use rules_shared::VariantRules;

use super::apply::{ApplyError, BeforeStart, GameEvent};
use super::{ChatContent, GameSession, lay_out};

/// The rules of the edition a new game asks for. An edition no longer offered
/// is refused, though games already in it play on.
pub(crate) fn offered_edition(variant: &str) -> Result<VariantRules, ApplyError> {
    VariantRules::by_name(variant).ok_or_else(|| ApplyError::UnknownEdition {
        variant: variant.to_string(),
    })
}

/// The time per move as asked for, where TIME-2 allows it. Refused rather than
/// clamped: a caller asking for ten seconds has misunderstood the feature, and
/// silently substituting an hour hides that from them.
pub(crate) fn allowed_move_time_limit(requested: u64) -> Result<u64, ApplyError> {
    if (MIN_MOVE_TIME_LIMIT_SECONDS..=MAX_MOVE_TIME_LIMIT_SECONDS).contains(&requested) {
        Ok(requested)
    } else {
        Err(ApplyError::MoveTimeLimitOutOfRange { requested })
    }
}

impl GameSession {
    fn check_terms_are_open(&self) -> Result<(), ApplyError> {
        if self.status == GameStatus::Waiting {
            Ok(())
        } else {
            Err(ApplyError::AfterStart(BeforeStart::Terms))
        }
    }

    /// A game changed to an edition is the game that would have been created
    /// in it: its board, and its bag shuffled by the seed it already has.
    /// `None` where the game is already in that edition.
    pub(super) fn change_edition(
        &mut self,
        variant: String,
        now: i64,
    ) -> Result<Option<GameEvent>, ApplyError> {
        self.check_terms_are_open()?;
        let rules = offered_edition(&variant)?;
        if self.variant == rules.name {
            return Ok(None);
        }
        let (board, bag) = lay_out(&rules, self.random_seed);
        self.variant = rules.name.clone();
        self.language = rules.language.clone();
        self.board_layout = rules.name.clone();
        *self.state = board;
        self.bag = bag;
        self.rules = rules;
        self.add_to_chat(
            ChatContent::EditionChanged {
                variant: self.variant.clone(),
            },
            now,
        );
        Ok(Some(GameEvent::EditionChanged {
            variant: self.variant.clone(),
        }))
    }

    /// `None` where that is already the time per move.
    pub(super) fn change_move_time_limit(
        &mut self,
        requested: u64,
        now: i64,
    ) -> Result<Option<GameEvent>, ApplyError> {
        self.check_terms_are_open()?;
        let move_time_limit_seconds = allowed_move_time_limit(requested)?;
        if self.move_time_limit_seconds == move_time_limit_seconds {
            return Ok(None);
        }
        self.move_time_limit_seconds = move_time_limit_seconds;
        self.add_to_chat(
            ChatContent::MoveTimeLimitChanged {
                move_time_limit_seconds,
            },
            now,
        );
        Ok(Some(GameEvent::MoveTimeLimitChanged {
            move_time_limit_seconds,
        }))
    }

    /// Ends the game and takes it off its creator's list in one change, so
    /// neither can happen without the other. Everybody else who had joined
    /// keeps it until they remove it.
    pub(super) fn call_off(
        &mut self,
        creator: &PlayerId,
        now: i64,
    ) -> Result<GameEvent, ApplyError> {
        match self.status {
            GameStatus::Waiting => {}
            GameStatus::Active => return Err(ApplyError::AfterStart(BeforeStart::CallOff)),
            GameStatus::Finished | GameStatus::Aborted => return Err(ApplyError::GameOver),
        }
        self.abort_game(now, "Game called off by the creator")?;
        self.hide(None, creator)?;
        Ok(GameEvent::Aborted)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{InvitationId, Seat, SeatState};
    use super::*;
    use crate::game_state::{GameCommand, Refusal, Resolved, SystemMessage};
    use api::settings::DEFAULT_MOVE_TIME_LIMIT_SECONDS;
    use api::{Reason, SeatKind};
    use game_wire::{GameMessage, NewSeat, SeatId};

    const NOW: i64 = 1_800_000_000;
    const SEED: u64 = 7;

    fn edition(name: &str) -> VariantRules {
        VariantRules::by_name(name).unwrap()
    }

    /// Alice's game, with herself and Bob seated, in the edition named.
    fn waiting_in(variant: &str) -> GameSession {
        let seat = |player: &str| {
            Seat::claimed(
                Some(PlayerId(player.to_string())),
                player.to_string(),
                SeatKind::Human,
                None,
            )
        };
        GameSession::new(
            "game".to_string(),
            vec![seat("alice"), seat("bob")],
            Some("alice".to_string()),
            SEED,
            edition(variant),
            DEFAULT_MOVE_TIME_LIMIT_SECONDS,
        )
    }

    fn send(game: &mut GameSession, message: GameMessage) -> Result<Option<GameEvent>, ApplyError> {
        game.apply(
            GameCommand::sent_by(PlayerId("alice".to_string()), message),
            NOW,
        )
        .map(|applied| applied.event)
    }

    fn to_edition(name: &str) -> GameMessage {
        GameMessage::EditionChanged {
            variant: name.to_string(),
        }
    }

    fn to_limit(move_time_limit_seconds: u64) -> GameMessage {
        GameMessage::MoveTimeLimitChanged {
            move_time_limit_seconds,
        }
    }

    /// Everything of a game that an edition decides.
    fn laid_out(game: &GameSession) -> impl PartialEq + std::fmt::Debug + use<> {
        (
            game.variant.clone(),
            game.language.clone(),
            game.board_layout.clone(),
            format!("{:?}", game.rules),
            format!("{:?}", game.state()),
            game.bag().to_vec(),
        )
    }

    /// A game changed to an edition is the one that would have been created in
    /// it, from every edition to every other, and so is what its start deals.
    #[test]
    fn a_game_changed_to_an_edition_is_the_game_created_in_it() {
        for from in VariantRules::EDITION_NAMES {
            for to in VariantRules::EDITION_NAMES.iter().filter(|to| *to != from) {
                let mut changed = waiting_in(from);
                let mut created = waiting_in(to);
                assert_ne!(laid_out(&changed), laid_out(&created), "{from} to {to}");
                assert_eq!(
                    send(&mut changed, to_edition(to)).unwrap(),
                    Some(GameEvent::EditionChanged {
                        variant: to.to_string()
                    })
                );
                assert_eq!(laid_out(&changed), laid_out(&created), "{from} to {to}");
                for game in [&mut changed, &mut created] {
                    send(game, GameMessage::Start).unwrap();
                }
                assert_eq!(changed.seats(), created.seats(), "{from} to {to}: the deal");
                assert_eq!(laid_out(&changed), laid_out(&created), "{from} to {to}");
            }
        }
    }

    #[test]
    fn a_change_of_terms_leaves_everybody_seated() {
        let mut game = waiting_in("official");
        let seats = game.seats().to_vec();
        send(&mut game, to_edition("german")).unwrap();
        send(&mut game, to_limit(MIN_MOVE_TIME_LIMIT_SECONDS)).unwrap();
        assert_eq!(game.seats(), seats);
        assert_eq!(game.status, GameStatus::Waiting);
        // Neither term moves the other.
        assert_eq!(game.variant, "german");
        assert_eq!(game.move_time_limit_seconds, MIN_MOVE_TIME_LIMIT_SECONDS);
    }

    #[test]
    fn the_same_value_changes_nothing() {
        let mut game = waiting_in("official");
        let before = game.version();
        assert_eq!(send(&mut game, to_edition("official")), Ok(None));
        assert_eq!(
            send(&mut game, to_limit(DEFAULT_MOVE_TIME_LIMIT_SECONDS)),
            Ok(None)
        );
        assert_eq!(game.version(), before);
        assert!(game.messages.is_empty(), "and the chat says nothing");
    }

    /// TIME-2's limits, each with the value either side of it.
    #[test]
    fn the_time_per_move_keeps_to_its_limits() {
        let (least, most) = (MIN_MOVE_TIME_LIMIT_SECONDS, MAX_MOVE_TIME_LIMIT_SECONDS);
        for allowed in [least, most] {
            let mut game = waiting_in("official");
            send(&mut game, to_limit(allowed)).unwrap();
            assert_eq!(game.move_time_limit_seconds, allowed);
        }
        for (refused, limit) in [
            (0, least),
            (least - 1, least),
            (most + 1, most),
            (u64::MAX, most),
        ] {
            let mut game = waiting_in("official");
            let refusal = Refusal::from(send(&mut game, to_limit(refused)).unwrap_err());
            assert_eq!(refusal.reason, Reason::MoveTimeLimitOutOfRange);
            let violation = refusal.violation.expect("the limit is stated");
            assert_eq!((violation.value, violation.limit), (refused, limit));
            assert_eq!(
                game.move_time_limit_seconds,
                DEFAULT_MOVE_TIME_LIMIT_SECONDS
            );
        }
    }

    /// An edition no longer offered is refused as an unknown one is, though a
    /// game already in it plays on.
    #[test]
    fn an_edition_not_offered_is_refused() {
        for name in VariantRules::RETIRED_EDITION_NAMES
            .iter()
            .chain(&["", "klingon"])
        {
            let mut game = waiting_in("official");
            let refusal = Refusal::from(send(&mut game, to_edition(name)).unwrap_err());
            assert_eq!(refusal.reason, Reason::UnknownVariant, "{name:?}");
            assert_eq!(game.variant, "official");
        }
    }

    #[test]
    fn the_terms_are_fixed_once_the_game_starts_and_after_it() {
        let started = || {
            let mut game = waiting_in("official");
            send(&mut game, GameMessage::Start).unwrap();
            game
        };
        let mut aborted = started();
        send(&mut aborted, GameMessage::Abort).unwrap();
        let mut called_off = waiting_in("official");
        send(&mut called_off, GameMessage::CallOff).unwrap();
        for mut game in [started(), aborted, called_off] {
            // The value it has too, and one that no game may have.
            for message in [
                to_edition("german"),
                to_edition("official"),
                to_edition("klingon"),
                to_limit(MIN_MOVE_TIME_LIMIT_SECONDS),
                to_limit(0),
            ] {
                let refusal = Refusal::from(send(&mut game, message).unwrap_err());
                assert_eq!(refusal.reason, Reason::GameNotWaiting, "{:?}", game.status);
            }
            assert_eq!(game.variant, "official");
        }
    }

    /// The one change ends the game and hides it from its creator, by every
    /// seat they hold, and from nobody else.
    #[test]
    fn calling_a_game_off_ends_it_and_takes_it_off_the_creators_list_alone() {
        let mut game = waiting_in("official");
        game.apply(
            GameCommand::sent_by(
                PlayerId("alice".to_string()),
                GameMessage::SeatAdded { seat: NewSeat::Own },
            )
            .resolving(Resolved {
                display_name: "Alice".to_string(),
                ..Resolved::default()
            }),
            NOW,
        )
        .unwrap();
        let version = game.version();
        assert_eq!(
            send(&mut game, GameMessage::CallOff).unwrap(),
            Some(GameEvent::Aborted)
        );
        assert_eq!(game.version(), version + 1, "one change");
        assert_eq!(game.status, GameStatus::Aborted);
        assert_eq!(game.ended_at, Some(NOW));
        assert_eq!(game.started_at, None);
        assert!(game.removed_by_creator());
        let hidden: Vec<bool> = game.seats().iter().map(|s| s.hidden_by_player).collect();
        assert_eq!(hidden, [true, false, true], "Alice's two seats, not Bob's");
        assert!(
            game.seats()
                .iter()
                .all(|seat| matches!(seat.state, SeatState::Claimed))
        );
    }

    #[test]
    fn a_creator_with_no_seat_calls_a_game_off_their_list() {
        let mut game = waiting_in("official");
        send(&mut game, GameMessage::SeatWithdrawn { seat: SeatId(0) }).unwrap();
        send(&mut game, GameMessage::CallOff).unwrap();
        assert!(game.removed_by_creator());
    }

    /// A tab left open before the start says *Remove Game*, and pressing it
    /// there must not end the game that has started since.
    #[test]
    fn a_game_in_play_is_aborted_and_never_called_off() {
        let mut game = waiting_in("official");
        let refusal = Refusal::from(send(&mut game, GameMessage::Abort).unwrap_err());
        assert_eq!(refusal.reason, Reason::GameNotActive);
        assert_eq!(game.status, GameStatus::Waiting);

        send(&mut game, GameMessage::Start).unwrap();
        let refusal = Refusal::from(send(&mut game, GameMessage::CallOff).unwrap_err());
        assert_eq!(refusal.reason, Reason::GameNotWaiting);
        assert_eq!(game.status, GameStatus::Active);

        send(&mut game, GameMessage::Abort).unwrap();
        let refusal = Refusal::from(send(&mut game, GameMessage::CallOff).unwrap_err());
        assert_eq!(refusal.reason, Reason::GameAlreadyEnded);
    }

    #[test]
    fn an_administrator_ends_a_waiting_game_and_leaves_it_on_the_creators_list() {
        let mut game = waiting_in("official");
        game.seats[1].state = SeatState::Invited {
            id: InvitationId("inv".to_string()),
            addressee: Some(PlayerId("bob".to_string())),
        };
        game.apply(GameCommand::System(SystemMessage::AdminAbort), NOW)
            .unwrap();
        assert_eq!(game.status, GameStatus::Aborted);
        assert!(!game.removed_by_creator());
        assert!(game.seats().iter().all(|seat| !seat.hidden_by_player));
    }
}
