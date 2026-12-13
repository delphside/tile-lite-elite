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

    let (mut dto, access) = {
        let mut game = state
            .lock_game(&game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(&game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can reorder seats",
            ));
        }

        let (a, b) = (
            seat_id_of(&game, request.seat_a),
            seat_id_of(&game, request.seat_b),
        );
        game.apply(
            GameCommand::sent_by(
                Some(PlayerId(caller_player_id.clone())),
                GameMessage::SeatsSwapped { a, b },
            ),
            now_unix_seconds(),
        )
        .map_err(|error| ApiProblem::from(Refusal::from(error)))?;
        let dto = game.to_dto();
        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let access = resolve_viewer_access(&game, Some(&caller_player_id));
        (dto, access)
    };
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    // Broadcast the unredacted dto — per-connection redaction happens in
    // `stream_events`, not here (see the identical note in `start_game`).
    let _ = state
        .events
        .send(GameEventDto::StateUpdated { game: dto.clone() });
    Ok(Json(redact_game_state(dto, &access)))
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

    let (mut dto, access, added) = {
        let mut game = state
            .lock_game(&game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(&game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can add a seat",
            ));
        }

        // A named seat takes the invitee's own spelling, not the inviter's.
        // Names match case-insensitively, so adding "steve" reaches Steve —
        // and without this the seat would read "steve" for the life of the
        // game, showing one player somebody else's idea of their name.
        //
        // An unknown name is refused, exactly as creating a game refuses one.
        // The two paths disagreeing is the bug: creating a game resolves every
        // named seat up front and fails on a typo, while adding a seat took the
        // text as given — so typing a partial name and pressing "+ Add seat"
        // produced a seat named "st", sitting in the roster until somebody
        // pressed Send and finally learned there was no such player.
        //
        // A game holds no accounts, so the lookup is made here and handed to
        // `apply` with the message.
        let (seat, lookup) = match (request.kind, request.claim) {
            // Only an engine seat has an engine: a human seat with one would
            // not be rated.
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
        let applied = game
            .apply(
                GameCommand::sent_by(
                    Some(PlayerId(caller_player_id.clone())),
                    GameMessage::SeatAdded { seat },
                )
                .resolving(lookup),
                now_unix_seconds(),
            )
            .map_err(|error| ApiProblem::from(Refusal::from(error)))?;

        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let added = match applied.event {
            Some(GameEvent::SeatAdded { seat }) => game.seat(seat).cloned(),
            _ => None,
        };
        let dto = game.to_dto();
        let access = resolve_viewer_access(&game, Some(&caller_player_id));
        (dto, access, added)
    };

    // The seat's invitation goes out with it, after the game's lock is let
    // go: the email talks to an external service.
    if let Some(added) = added {
        let creator_display_name = persistence::get_player_by_id(&state.db, &caller_player_id)
            .await
            .map_err(ApiProblem::from_sqlx)?
            .map(|player| player.display_name);
        send_seat_invitation(
            &state,
            &game_id,
            &added,
            &caller_player_id,
            creator_display_name.as_deref(),
        )
        .await?;
    }
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(game_id, "seat added");

    let _ = state
        .events
        .send(GameEventDto::StateUpdated { game: dto.clone() });
    Ok(Json(redact_game_state(dto, &access)))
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

    let (mut dto, access) = {
        let mut game = state
            .lock_game(&game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(&game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can remove a seat",
            ));
        }

        // Spent, not deleted: the seat stays in the roster until the start
        // drops it, and nothing renumbers, so no invitation row shifts.
        let id = seat_id_of(&game, seat_number);
        game.apply(
            GameCommand::sent_by(
                Some(PlayerId(caller_player_id.clone())),
                GameMessage::SeatWithdrawn { seat: id },
            ),
            now_unix_seconds(),
        )
        .map_err(|error| ApiProblem::from(Refusal::from(error)))?;

        if let Some(pending) = persistence::get_pending_invitation_for_seat(&state.db, &game_id, id)
            .await
            .map_err(ApiProblem::from_sqlx)?
        {
            persistence::update_invitation_status(&state.db, &pending.id, "cancelled")
                .await
                .map_err(ApiProblem::from_sqlx)?;
        }

        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let dto = game.to_dto();
        let access = resolve_viewer_access(&game, Some(&caller_player_id));
        (dto, access)
    };
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(game_id, seat_number, "seat removed");

    let _ = state
        .events
        .send(GameEventDto::StateUpdated { game: dto.clone() });
    Ok(Json(redact_game_state(dto, &access)))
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

    let (mut dto, access) = {
        let mut game = state
            .lock_game(&game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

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

        let id = seat_id_of(&game, seat_number);
        game.apply(
            GameCommand::sent_by(
                Some(PlayerId(caller_player_id.clone())),
                GameMessage::SeatWithdrawn { seat: id },
            ),
            now_unix_seconds(),
        )
        .map_err(|error| ApiProblem::from(Refusal::from(error)))?;

        let invitations = persistence::get_invitations_for_game(&state.db, &game_id)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        if let Some(accepted) = invitations
            .iter()
            .filter(|invitation| invitation.seat_id == id && invitation.status == "accepted")
            .max_by(|a, b| a.created_at.cmp(&b.created_at))
        {
            persistence::update_invitation_status(&state.db, &accepted.id, "rejected")
                .await
                .map_err(ApiProblem::from_sqlx)?;
        }

        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let dto = game.to_dto();
        let access = resolve_viewer_access(&game, Some(&caller_player_id));
        (dto, access)
    };
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(game_id, seat_number, player_id = %caller_player_id, "seat withdrawn");

    let _ = state
        .events
        .send(GameEventDto::StateUpdated { game: dto.clone() });
    Ok(Json(redact_game_state(dto, &access)))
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

    let (mut dto, access) = {
        let mut game = state
            .lock_game(&game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(&game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can force-resign a seat",
            ));
        }

        game.apply(
            GameCommand::sent_by(
                Some(PlayerId(caller_player_id.clone())),
                GameMessage::ForceResign { seat: seat_number },
            ),
            now_unix_seconds(),
        )
        .map_err(|error| ApiProblem::from(Refusal::from(error)))?;
        let dto = game.to_dto();
        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let access = resolve_viewer_access(&game, Some(&caller_player_id));
        (dto, access)
    };
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    // Always a no-op — a creator-forced resignation never moves rating
    // (see `stats::settle_ratings`) — kept for consistency with every
    // other place a Finished game's DTO goes out.
    stats::attach_rating_deltas(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    // Same GameFinished-vs-StateUpdated broadcast pattern as submit_action —
    // a force-resignation only finishes the whole game once at most one
    // active seat remains (see `GameSession::handle_seat_exit`); mirroring
    // the conditional rather than hardcoding GameFinished handles both
    // that case and a multi-player game simply continuing.
    let event = if dto.status == api::GameStatus::Finished {
        tracing::info!(game_id, seat_number, winner_seat = ?dto.winner_seat, "seat force-resigned by creator; game finished");
        GameEventDto::GameFinished { game: dto.clone() }
    } else {
        GameEventDto::StateUpdated { game: dto.clone() }
    };
    // Sent after the guard is released, so a delete may land in between; that
    // race is #408's.
    let _ = state.events.send(event);

    Ok(Json(redact_game_state(dto, &access)))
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

    let (mut dto, access) = {
        let mut game = state
            .lock_game(&game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(&game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can abort a game",
            ));
        }

        game.apply(
            GameCommand::sent_by(Some(PlayerId(caller_player_id.clone())), GameMessage::Abort),
            now_unix_seconds(),
        )
        .map_err(|error| ApiProblem::from(Refusal::from(error)))?;
        let dto = game.to_dto();
        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let access = resolve_viewer_access(&game, Some(&caller_player_id));
        (dto, access)
    };
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    // Always a no-op — an aborted game never moves rating (settle only runs
    // for `Finished`, see `stats::settle_ratings`) — kept for consistency with
    // every other place a terminal game's DTO goes out.
    stats::attach_rating_deltas(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(game_id, "game aborted by creator");
    let _ = state
        .events
        .send(GameEventDto::GameFinished { game: dto.clone() });

    Ok(Json(redact_game_state(dto, &access)))
}
