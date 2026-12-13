use super::*;

/// The id of the seat with this number, which the old routes name seats by.
/// A number no seat has gets an id no seat has, which `apply` refuses with
/// the sentence the route has always answered.
fn seat_id_of(game: &GameSession, number: u8) -> SeatId {
    game.seats()
        .iter()
        .find(|seat| seat.number == number)
        .map_or(SeatId(u32::MAX), |seat| seat.id)
}

/// The row of a seat the creator spent: its pending invitation is cancelled.
/// The withdrawal is saved by now, so a failure is logged and the change
/// stands.
pub(crate) async fn cancel_pending_invitation_of_saved_withdrawal(
    state: &AppState,
    game_id: &str,
    seat: SeatId,
) {
    let cancelled = async {
        if let Some(pending) =
            persistence::get_pending_invitation_for_seat(&state.db, game_id, seat).await?
        {
            persistence::update_invitation_status(&state.db, &pending.id, "cancelled").await?;
        }
        Ok::<(), sqlx::Error>(())
    };
    if let Err(error) = cancelled.await {
        tracing::error!(game_id, %error, "an invitation's record could not be updated after its change was saved");
    }
}

/// The row of a seat its own player gave back: the accepted invitation reads
/// `rejected`, as a declined seat's does (a deliberate blur between "never said
/// yes" and "said yes, then withdrew"). Logged and carried on, as
/// [`cancel_pending_invitation_of_saved_withdrawal`] is.
pub(crate) async fn reject_accepted_invitation_of_saved_withdrawal(
    state: &AppState,
    game_id: &str,
    seat: SeatId,
) {
    let rejected = async {
        let invitations = persistence::get_invitations_for_game(&state.db, game_id).await?;
        if let Some(accepted) = invitations
            .iter()
            .filter(|invitation| invitation.seat_id == seat && invitation.status == "accepted")
            .max_by(|a, b| a.created_at.cmp(&b.created_at))
        {
            persistence::update_invitation_status(&state.db, &accepted.id, "rejected").await?;
        }
        Ok::<(), sqlx::Error>(())
    };
    if let Err(error) = rejected.await {
        tracing::error!(game_id, %error, "an invitation's record could not be updated after its change was saved");
    }
}

/// Reorders two seats before the game starts, as `SeatsSwapped`. Only the
/// creator may reorder (`caller_may_manage_game`).
///
/// It reorders whatever the seats' states (GAME-9), pending ones included: an
/// invitation's row is keyed by its seat's id, which a swap leaves with the
/// seat.
pub(crate) async fn swap_seats(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SwapSeatsRequest>,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = require_session(&state, &headers, "Sign in to reorder seats").await?;

    let accepted = submit_with(&state, &game_id, |game| {
        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can reorder seats",
            ));
        }
        let (a, b) = (
            seat_id_of(game, request.seat_a),
            seat_id_of(game, request.seat_b),
        );
        Ok(Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::SeatsSwapped { a, b },
        ))
        .viewed_by(Some(&caller_player_id)))
    })
    .await?;
    Ok(Json(accepted.answer()?))
}

/// Adds a new seat to an already-created `Waiting` game — creator-only.
/// Reuses `api::CreateSeatRequest`, the same shape `create_game` takes per
/// seat, rather than a bespoke request type. An invited seat's invitation is
/// sent with it (71-04): no seat waits unsent.
pub(crate) async fn add_seat_to_game(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<api::CreateSeatRequest>,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = require_session(&state, &headers, "Sign in to add a seat").await?;

    if matches!(request.claim, Some(api::SeatClaim::Creator)) {
        return Err(ApiProblem::new(
            Reason::CreatorClaimMisused,
            "Only the original creator seat may use the Creator claim",
        ));
    }
    if request.kind == api::SeatKind::Human && request.claim.is_none() {
        return Err(ApiProblem::new(
            Reason::SeatClaimMissing,
            "A human seat needs a claim: named, open, or email",
        ));
    }

    // A game holds no accounts, so the lookup a seat needs is made here and
    // handed to `apply` with the message; it is made before the game's lock
    // is taken, and the creator check, which reads the game, after.
    //
    // A named seat takes the invitee's own spelling, not the inviter's. Names
    // match case-insensitively, so adding "steve" reaches Steve — and without
    // this the seat would read "steve" for the life of the game, showing one
    // player somebody else's idea of their name.
    //
    // An unknown name is refused, exactly as creating a game refuses one. The
    // two paths disagreeing is the bug: creating a game resolves every named
    // seat up front and fails on a typo, while adding a seat took the text as
    // given — so typing a partial name and pressing "+ Add seat" produced a
    // seat named "st", sitting in the roster until somebody pressed Send and
    // finally learned there was no such player.
    let (seat, lookup) = match (request.kind, request.claim) {
        // Only an engine seat has an engine: a human seat with one would not
        // be rated.
        (api::SeatKind::Engine, _) => (
            NewSeat::Bot {
                player: PlayerId(request.engine_id.clone().unwrap_or_default()),
            },
            Resolved {
                player: None,
                display_name: request.display_name,
                engine_id: request.engine_id,
            },
        ),
        (api::SeatKind::Human, Some(api::SeatClaim::Named { display_name })) => {
            let player = persistence::get_player_by_name(&state.db, &display_name)
                .await
                .map_err(ApiProblem::from_sqlx)?
                .ok_or_else(|| {
                    ApiProblem::new(
                        Reason::PlayerNotFound,
                        format!("No player named '{display_name}'"),
                    )
                })?;
            (
                NewSeat::ByName { display_name },
                Resolved {
                    player: Some(PlayerId(player.id)),
                    display_name: player.display_name,
                    engine_id: None,
                },
            )
        }
        (api::SeatKind::Human, Some(api::SeatClaim::Email { email })) => (
            NewSeat::ByEmail { email },
            Resolved {
                display_name: request.display_name,
                ..Resolved::default()
            },
        ),
        (api::SeatKind::Human, _) => (
            NewSeat::Open,
            Resolved {
                display_name: request.display_name,
                ..Resolved::default()
            },
        ),
    };
    let accepted = submit_with(&state, &game_id, |game| {
        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can add a seat",
            ));
        }
        Ok(Submission::new(
            GameCommand::sent_by(
                Some(PlayerId(caller_player_id.clone())),
                GameMessage::SeatAdded { seat },
            )
            .resolving(lookup),
        )
        .with_snapshot()
        .viewed_by(Some(&caller_player_id)))
    })
    .await?;

    // The seat's invitation goes out with it, after the game's lock is let
    // go: the email talks to an external service.
    // Read from the game as the change left it, not from a second read of the
    // game: the change has happened, so nothing after it may answer 503.
    let added = match &accepted.applied.event {
        Some(GameEvent::SeatAdded { seat }) => accepted
            .snapshot
            .as_ref()
            .and_then(|game| game.seat(*seat).cloned()),
        _ => None,
    };
    if let Some(added) = added {
        send_invitation_of_saved_seat(&state, &game_id, &added, &caller_player_id).await;
    }

    tracing::info!(game_id, "seat added");

    Ok(Json(accepted.answer()?))
}

/// Withdraws a seat — creator-only, works on any seat regardless of claim
/// status (this is also how the creator kicks a confirmed participant, not
/// just cancels an outstanding invite). The seat is spent, not deleted: it
/// keeps its place and number until the start drops it, so no invitation row
/// moves, and a pending one is cancelled.
pub(crate) async fn remove_seat_from_game(
    Path((game_id, seat_number)): Path<(String, u8)>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = require_session(&state, &headers, "Sign in to remove a seat").await?;

    // Spent, not deleted: the seat stays in the roster until the start drops
    // it, and nothing renumbers, so no invitation row shifts.
    let mut id = SeatId(u32::MAX);
    let accepted = submit_with(&state, &game_id, |game| {
        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can remove a seat",
            ));
        }
        id = seat_id_of(game, seat_number);
        Ok(Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::SeatWithdrawn { seat: id },
        ))
        .viewed_by(Some(&caller_player_id)))
    })
    .await?;

    cancel_pending_invitation_of_saved_withdrawal(&state, &game_id, id).await;

    tracing::info!(game_id, seat_number, "seat removed");

    Ok(Json(accepted.answer()?))
}

/// Lets whoever holds a seat give it back up before the game starts, as
/// `SeatWithdrawn`: the seat is spent, and keeps its place until the start
/// drops it. Flips the seat's accepted invitation row to `"rejected"` (reusing
/// the existing status — a deliberate blur between "never said yes" and "said
/// yes, then withdrew"), so the record reads as a declined seat's does.
pub(crate) async fn withdraw_from_seat(
    Path((game_id, seat_number)): Path<(String, u8)>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id =
        require_session(&state, &headers, "Sign in to withdraw from a seat").await?;

    let mut id = SeatId(u32::MAX);
    let accepted = submit_with(&state, &game_id, |game| {
        let holds_seat = game
            .seats()
            .get(seat_number as usize)
            .is_some_and(|p| p.holder() == Some(caller_player_id.as_str()));
        if !holds_seat {
            return Err(ApiProblem::new(
                Reason::NotYourSeat,
                "Only the player holding this seat can withdraw from it",
            ));
        }
        id = seat_id_of(game, seat_number);
        Ok(Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::SeatWithdrawn { seat: id },
        ))
        .viewed_by(Some(&caller_player_id)))
    })
    .await?;

    reject_accepted_invitation_of_saved_withdrawal(&state, &game_id, id).await;

    tracing::info!(game_id, seat_number, player_id = %caller_player_id, "seat withdrawn");

    Ok(Json(accepted.answer()?))
}

/// The `Active`-game counterpart to remove/withdraw — creator-only, ends
/// the game early on behalf of a seat that's gone unresponsive. See
/// `GameSession::force_resign` for why this doesn't require it to be that
/// seat's turn, unlike self-resign.
pub(crate) async fn force_resign_seat(
    Path((game_id, seat_number)): Path<(String, u8)>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id =
        require_session(&state, &headers, "Sign in to force-resign a seat").await?;

    let accepted = submit_with(&state, &game_id, |game| {
        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can force-resign a seat",
            ));
        }
        Ok(Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::ForceResign { seat: seat_number },
        ))
        .viewed_by(Some(&caller_player_id)))
    })
    .await?;

    // A force-resignation never moves rating (see `stats::settle_ratings`), and
    // only finishes the whole game once at most one active seat remains (see
    // `GameSession::handle_seat_exit`); the Game service publishes a game
    // finished or still going as it is.
    if accepted.applied.finished.is_some() {
        tracing::info!(
            game_id,
            seat_number,
            "seat force-resigned by creator; game finished"
        );
    }

    Ok(Json(accepted.answer()?))
}

/// Creator-only "abort" — cancels a whole game at once (see
/// `GameSession::abort`), landing it in the terminal `Aborted` state rather
/// than a played-out `Finished`. Mirrors `force_resign_seat`'s auth and
/// broadcast, but always ends the game outright, so it reuses the terminal
/// `GameFinished` event (the DTO's `status: aborted` is what tells clients it
/// wasn't a real result).
pub(crate) async fn abort_game(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = require_session(&state, &headers, "Sign in to abort a game").await?;

    let accepted = submit_with(&state, &game_id, |game| {
        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can abort a game",
            ));
        }
        Ok(Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::Abort,
        ))
        .viewed_by(Some(&caller_player_id)))
    })
    .await?;

    tracing::info!(game_id, "game aborted by creator");
    Ok(Json(accepted.answer()?))
}
