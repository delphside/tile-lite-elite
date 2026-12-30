//! **`POST /games/{game_id}/messages`** (71-05, *The interface layer*): the one
//! route a client changes a game with, taking a [`GameMessageDto`] and
//! answering 200 with an [`AcceptedDto`]: the game as the caller may see it
//! once the change was saved, and, where the message changed nothing, the
//! reason (a keep or a second start after the start).
//!
//! The route does what a game cannot, in this order:
//!
//! 1. signs the caller in (401 without a session);
//! 2. for a message that needs a lookup, finds the game (404) and checks the
//!    caller may send it ([`authorise`]) *before* the lookup is made, so a
//!    caller who may not add a seat is never told whether a name exists;
//! 3. looks up what the message needs and a game holds no accounts for
//!    ([`resolve`]): the account a name resolves to, the caller's own name for a
//!    seat they take or a chat they post;
//! 4. under the game's lock, converts the message with the game's own rules
//!    (`WireError` is 400 `MOVE_REFUSED`, naming the value) and checks the
//!    caller against 71-03's table of who may send it ([`authorise`]) again, as
//!    the game now stands;
//! 5. submits it through the Game service, which applies, saves, logs with the
//!    caller as the row's actor and publishes it; and
//! 6. settles what only an account's records can: a new seat's invitation is
//!    sent, an answered or withdrawn seat's invitation row is brought up to
//!    date. The change is saved by then, so a failure here is logged and the
//!    change stands.
//!
//! A refusal is an `ApiProblem` with the reason and sentence it has always had
//! (4.4.3); the Game service's 503 and `Retry-After` pass through unchanged.
//! Who may accept or decline an invitation, and chat, is decided in `apply`,
//! under the lock, so there is one winner of a seat (71-04, principle 8).

use api::game::{AcceptedDto, GameMessageDto, NewSeatDto};
use game_wire::{WireError, accepted_to_dto, message_from_dto};

use super::*;

pub(crate) async fn post_game_message(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(message): Json<GameMessageDto>,
) -> Result<Json<AcceptedDto>, ApiProblem> {
    let caller = require_session(&state, &headers, "Sign in to play this game").await?;
    let sender = PlayerId(caller.clone());

    expire_overdue_turn(&state, &game_id).await;

    // A message with a lookup to make is checked against the game first: the
    // game is found (404) and the caller may send it, before a name is looked up
    // for them (4.4.3). The check under the lock below is the one that counts.
    if needs_lookup(&message) {
        let game = state
            .read_saved_game(&game_id)
            .await?
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
        let message = message_from_dto(message.clone(), &game.rules).map_err(wire_problem)?;
        authorise(&game, &headers, &sender, &message)?;
    }
    let resolved = resolve(&state, &caller, &message).await?;

    let mut followup = Followup::Nothing;
    let accepted = submit_with(&state, &game_id, |game| {
        let message = message_from_dto(message, &game.rules).map_err(wire_problem)?;
        authorise(game, &headers, &sender, &message)?;
        followup = Followup::of(game, &sender, &message);
        let mut command = GameCommand::sent_by(sender.clone(), message);
        if let Some(resolved) = resolved {
            command = command.resolving(resolved);
        }
        Ok(Submission::new(command).with_snapshot())
    })
    .await?;

    if accepted.applied.event.is_some() {
        followup.settle(&state, &game_id, &caller, &accepted).await;
    }
    let told = accepted.told_to(&state, &Viewer::Account(sender)).await?;
    Ok(Json(accepted_to_dto(&told)))
}

/// A message the game's rules cannot hold: what the wire's conversion names.
/// Every one is about a move or an exchange, so every one is `MOVE_REFUSED`.
fn wire_problem(error: WireError) -> ApiProblem {
    ApiProblem::new(Reason::MoveRefused, error.to_string())
}

/// Whether the message needs something looked up before the game's lock is
/// taken ([`resolve`]).
fn needs_lookup(message: &GameMessageDto) -> bool {
    matches!(
        message,
        GameMessageDto::SeatAdded { .. }
            | GameMessageDto::InvitationAccepted { .. }
            | GameMessageDto::ChatPosted { .. }
    )
}

/// What a message that adds a seat or takes one needs, looked up before the
/// game's lock is taken: the account a name resolves to, in the spelling its
/// owner gave it, and the names a seat is shown under until a seat is shown by
/// its player (#268).
///
/// An unknown name is refused, as creating a game refuses one: typing a partial
/// name must not leave a seat named "st" in the roster.
async fn resolve(
    state: &AppState,
    caller: &str,
    message: &GameMessageDto,
) -> Result<Option<Resolved>, ApiProblem> {
    let named = |display_name: String| Resolved {
        display_name,
        ..Resolved::default()
    };
    Ok(match message {
        GameMessageDto::SeatAdded { seat } => Some(match seat {
            NewSeatDto::Own => named(callers_name(state, caller).await?),
            // A bot's seat names a bot the server runs (71-06b), as one made at
            // creation does: by its account's id, its key or its engine's id.
            // Its engine is the one it plays, and the seat shows the engine's
            // name.
            NewSeatDto::Bot { player_id } => {
                let bot = state.bot_list.find_for_seat(player_id).ok_or_else(|| {
                    ApiProblem::new(
                        Reason::PlayerNotFound,
                        format!("No bot named '{player_id}' is run here"),
                    )
                })?;
                Resolved {
                    player: Some(bot.account.clone()),
                    display_name: super::games::bot_seat_name(state, bot),
                    engine_id: Some(bot.engine_id.clone()),
                }
            }
            NewSeatDto::ByName { display_name } => {
                let player = persistence::get_player_by_name(&state.db, display_name)
                    .await
                    .map_err(ApiProblem::from_sqlx)?
                    .ok_or_else(|| {
                        ApiProblem::new(
                            Reason::PlayerNotFound,
                            format!("No player named '{display_name}'"),
                        )
                    })?;
                // A listed bot's account is that bot's seat, resolved as a bot
                // seat is: `add_seat` seats whoever carries an engine as it.
                if let Some(bot) = super::games::bot_named_by_name(state, &player, display_name)? {
                    return Ok(Some(Resolved {
                        player: Some(bot.account.clone()),
                        display_name: super::games::bot_seat_name(state, bot),
                        engine_id: Some(bot.engine_id.clone()),
                    }));
                }
                Resolved {
                    player: Some(PlayerId(player.id)),
                    display_name: player.display_name,
                    engine_id: None,
                }
            }
            // The wire carries no label for these, and a seat's name is shown
            // to everybody: an address must not become one.
            NewSeatDto::ByEmail { .. } => named("Invited player".to_string()),
            NewSeatDto::Open => named("Open seat".to_string()),
        }),
        // The seat shows the name of whoever takes it, not the one it was
        // added under.
        GameMessageDto::InvitationAccepted { .. } => {
            Some(named(callers_name(state, caller).await?))
        }
        // The name recorded with a chat message: a creator who holds no seat
        // and an invited seat's addressee have no seat of their own to read it
        // from.
        GameMessageDto::ChatPosted { .. } => Some(named(callers_name(state, caller).await?)),
        _ => None,
    })
}

pub(crate) async fn callers_name(state: &AppState, caller: &str) -> Result<String, ApiProblem> {
    persistence::get_player_by_id(&state.db, caller)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .map(|player| player.display_name)
        .ok_or_else(|| ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired"))
}

/// **Who may send what** (71-03: "The caller's role is checked before `apply`,
/// for all but three messages"), for the messages a route can tell from the game as it stands. The
/// rest is decided in `apply`: an invitation's addressee (so one caller wins a
/// race for a seat), and who may chat.
///
/// 403 for the caller who is signed in and not allowed, as everywhere (#379).
fn authorise(
    game: &GameSession,
    headers: &HeaderMap,
    caller: &PlayerId,
    message: &GameMessage,
) -> Result<(), ApiProblem> {
    let creator_only = |what: &str| {
        if caller_may_manage_game(game, Some(&caller.0)) {
            Ok(())
        } else {
            Err(ApiProblem::new(
                Reason::NotGameCreator,
                format!("Only the game's creator can {what}"),
            ))
        }
    };
    match message {
        GameMessage::Place { seat, .. }
        | GameMessage::Pass { seat }
        | GameMessage::Exchange { seat, .. }
        | GameMessage::Resign { seat } => {
            require_own_seat(game, *seat, Some(caller.0.as_str()), headers)
        }
        GameMessage::ForceResign { .. } => creator_only("force-resign a seat"),
        GameMessage::Abort => creator_only("abort a game"),
        GameMessage::CallOff => creator_only("call a game off"),
        GameMessage::EditionChanged { .. } => creator_only("change its edition"),
        GameMessage::MoveTimeLimitChanged { .. } => creator_only("change its time per move"),
        GameMessage::SeatAdded { .. } => creator_only("add a seat"),
        GameMessage::SeatsSwapped { .. } => creator_only("reorder seats"),
        GameMessage::Start => creator_only("start it"),
        GameMessage::KeepRequested => creator_only("keep a game"),
        // The creator's, or the seat's own player's, to give up.
        GameMessage::SeatWithdrawn { seat } => {
            let holds = game
                .seat(*seat)
                .is_some_and(|held| held.holder() == Some(caller.0.as_str()));
            if holds || caller_may_manage_game(game, Some(&caller.0)) {
                Ok(())
            } else {
                Err(ApiProblem::new(
                    Reason::NotYourSeat,
                    "Only the game's creator, or the player holding this seat, can withdraw it",
                ))
            }
        }
        // Decided in `apply`, under the lock.
        GameMessage::InvitationAccepted { .. }
        | GameMessage::InvitationDeclined { .. }
        | GameMessage::ChatPosted { .. } => Ok(()),
        // A seat a player holds or held (a declined or withdrawn one still
        // names them) is theirs to hide. An active participant's hide of a
        // departed seat waits for the game to be over; a creator's hide, with
        // their own seat or none, once it is over takes the game off their
        // list too. Before then, a declined or withdrawn seat's hide hides only
        // that seat. When it is allowed is `apply`'s.
        GameMessage::Hide { seat: Some(seat) } => {
            let theirs = game
                .seat(*seat)
                .is_none_or(|held| held.player.as_ref() == Some(caller));
            if theirs {
                Ok(())
            } else {
                Err(ApiProblem::new(
                    Reason::NotYourSeat,
                    "This seat belongs to a different player",
                ))
            }
        }
        // Hiding the game itself, without naming a seat, is the creator's, once
        // it is over; a caller who holds a seat names it.
        GameMessage::Hide { seat: None } => creator_only("hide a game without naming a seat"),
    }
}

/// What a saved change leaves for the route to settle: a record of an
/// account's, which the game does not hold.
enum Followup {
    Nothing,
    /// A seat was added: an invited one has its invitation sent.
    SeatAdded,
    /// An invitation was accepted or declined: its row records the answer.
    Answered {
        invitation: Option<String>,
        status: &'static str,
    },
    /// A seat was spent: by its own player, the accepted row reads `rejected`;
    /// by the creator, the pending one is cancelled.
    Withdrawn {
        seat: SeatId,
        by_its_player: bool,
    },
    /// The game was aborted or called off: its pending invitations are cancelled.
    Aborted,
}

impl Followup {
    /// Read from the game as it stands under the lock, before the change.
    fn of(game: &GameSession, caller: &PlayerId, message: &GameMessage) -> Self {
        match message {
            GameMessage::SeatAdded { .. } => Self::SeatAdded,
            GameMessage::InvitationAccepted { seat } | GameMessage::InvitationDeclined { seat } => {
                Self::Answered {
                    invitation: game
                        .seat(*seat)
                        .and_then(Seat::pending_invitation)
                        .map(|invitation| invitation.0.clone()),
                    status: if matches!(message, GameMessage::InvitationAccepted { .. }) {
                        "accepted"
                    } else {
                        "rejected"
                    },
                }
            }
            GameMessage::SeatWithdrawn { seat } => Self::Withdrawn {
                seat: *seat,
                by_its_player: game
                    .seat(*seat)
                    .is_some_and(|held| held.holder() == Some(caller.0.as_str())),
            },
            GameMessage::Abort | GameMessage::CallOff => Self::Aborted,
            _ => Self::Nothing,
        }
    }

    async fn settle(self, state: &AppState, game_id: &str, caller: &str, accepted: &Accepted) {
        match self {
            Self::Nothing => {}
            Self::SeatAdded => {
                // Read from the game as the change left it, not from a second
                // read of the game: the change has happened.
                let added = match &accepted.applied.event {
                    Some(GameEvent::SeatAdded { seat }) => accepted
                        .snapshot
                        .as_ref()
                        .and_then(|game| game.seat(*seat).cloned()),
                    _ => None,
                };
                if let Some(added) = added {
                    send_invitation_of_saved_seat(state, game_id, &added, caller).await;
                }
            }
            Self::Answered {
                invitation: Some(invitation),
                status,
            } => {
                record_answer_of_saved_change(state, game_id, &invitation, status, Some(caller))
                    .await
            }
            Self::Answered {
                invitation: None, ..
            } => {}
            Self::Withdrawn {
                seat,
                by_its_player: true,
            } => reject_accepted_invitation_of_saved_withdrawal(state, game_id, seat).await,
            Self::Withdrawn {
                seat,
                by_its_player: false,
            } => cancel_pending_invitation_of_saved_withdrawal(state, game_id, seat).await,
            Self::Aborted => cancel_pending_invitations_of_saved_abort(state, game_id).await,
        }
    }
}
