use super::*;

/// Reorders two seats before the game starts — see `GameSession::
/// swap_seats` for why this is only ever offered once every seat is
/// filled. Only the creator may reorder (`caller_may_manage_game`).
pub(crate) async fn swap_seats(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SwapSeatsRequest>,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = require_session(&state, &headers, "Sign in to reorder seats").await?;

    let (mut dto, access) = {
        let mut games = state.games.write().await;
        let game = games
            .get_mut(&game_id)
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can reorder seats",
            ));
        }

        game.swap_seats(request.seat_a, request.seat_b)
            .map_err(ApiProblem::from)?;
        let dto = game.to_dto();
        persistence::save_game(&state.db, game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let access = resolve_viewer_access(game, Some(&caller_player_id));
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
/// seat, rather than a bespoke request type. Doesn't send an invitation —
/// that's a separate, explicit follow-up call to `invite_player_to_game`,
/// so the creator can stage several additions before sending any of them.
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

    let (mut dto, access) = {
        let mut games = state.games.write().await;
        let game = games
            .get_mut(&game_id)
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can add a seat",
            ));
        }

        let invited_email = match &request.claim {
            Some(api::SeatClaim::Email { email }) => Some(email.clone()),
            _ => None,
        };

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
        let display_name = match &request.claim {
            Some(api::SeatClaim::Named { display_name }) => {
                persistence::get_player_by_name(&state.db, display_name)
                    .await
                    .map_err(ApiProblem::from_sqlx)?
                    .ok_or_else(|| {
                        ApiProblem::new(
                            Reason::PlayerNotFound,
                            format!("No player named '{display_name}'"),
                        )
                    })?
                    .display_name
            }
            _ => request.display_name,
        };

        // Only an engine seat has an engine: a human seat with one would not
        // be rated.
        let engine_id = match request.kind {
            api::SeatKind::Engine => request.engine_id,
            api::SeatKind::Human => None,
        };
        let participant = ParticipantState {
            seat_number: 0, // GameSession::add_seat assigns the real number
            kind: request.kind,
            display_name,
            player_id: None,
            engine_id,
            score: 0,
            rack: rules_shared::Rack::default(),
            resigned: false,
            removed_by_player: false,
            invited_email,
            reminder_sent_turn: None,
        };
        game.add_seat(participant).map_err(ApiProblem::from)?;

        persistence::save_game(&state.db, game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let dto = game_dto_with_invitation_status(&state, game).await?;
        let access = resolve_viewer_access(game, Some(&caller_player_id));
        (dto, access)
    };
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(game_id, "seat added");

    let _ = state
        .events
        .send(GameEventDto::StateUpdated { game: dto.clone() });
    Ok(Json(redact_game_state(dto, &access)))
}

/// Removes a seat entirely — creator-only, works on any non-creator seat
/// regardless of claim status (this is also how the creator kicks a
/// confirmed participant, not just cancels an outstanding invite). See
/// `GameSession::remove_seat` for why every subsequent seat's number
/// shifts down, and `persistence::shift_invitation_seat_numbers_down` for
/// keeping invitation history in sync with that shift.
pub(crate) async fn remove_seat_from_game(
    Path((game_id, seat_number)): Path<(String, u8)>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = require_session(&state, &headers, "Sign in to remove a seat").await?;

    let (mut dto, access) = {
        let mut games = state.games.write().await;
        let game = games
            .get_mut(&game_id)
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can remove a seat",
            ));
        }

        game.remove_seat(seat_number).map_err(ApiProblem::from)?;

        if let Some(pending) =
            persistence::get_pending_invitation_for_seat(&state.db, &game_id, seat_number)
                .await
                .map_err(ApiProblem::from_sqlx)?
        {
            persistence::update_invitation_status(&state.db, &pending.id, "cancelled")
                .await
                .map_err(ApiProblem::from_sqlx)?;
        }
        persistence::shift_invitation_seat_numbers_down(&state.db, &game_id, seat_number)
            .await
            .map_err(ApiProblem::from_sqlx)?;

        persistence::save_game(&state.db, game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let dto = game_dto_with_invitation_status(&state, game).await?;
        let access = resolve_viewer_access(game, Some(&caller_player_id));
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

/// Lets whoever holds a claimed non-creator seat give it back up before the
/// game starts — see `GameSession::withdraw_seat`. Flips that seat's most
/// recent invitation back to `"rejected"` (reusing the existing status
/// rather than adding a new one — an accepted deliberate blur between
/// "never said yes" and "said yes, then withdrew") so it behaves exactly
/// like any other declined seat afterward: the creator can resend or
/// remove it.
pub(crate) async fn withdraw_from_seat(
    Path((game_id, seat_number)): Path<(String, u8)>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id =
        require_session(&state, &headers, "Sign in to withdraw from a seat").await?;

    let (mut dto, access) = {
        let mut games = state.games.write().await;
        let game = games
            .get_mut(&game_id)
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        let holds_seat = game
            .participants
            .get(seat_number as usize)
            .is_some_and(|p| p.player_id.as_deref() == Some(caller_player_id.as_str()));
        if !holds_seat {
            return Err(ApiProblem::new(
                Reason::NotYourSeat,
                "Only the player holding this seat can withdraw from it",
            ));
        }

        game.withdraw_seat(seat_number).map_err(ApiProblem::from)?;

        let invitations = persistence::get_invitations_for_game(&state.db, &game_id)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        if let Some(accepted) = invitations
            .iter()
            .filter(|invitation| {
                invitation.seat_number == seat_number && invitation.status == "accepted"
            })
            .max_by(|a, b| a.created_at.cmp(&b.created_at))
        {
            persistence::update_invitation_status(&state.db, &accepted.id, "rejected")
                .await
                .map_err(ApiProblem::from_sqlx)?;
        }

        persistence::save_game(&state.db, game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let dto = game_dto_with_invitation_status(&state, game).await?;
        let access = resolve_viewer_access(game, Some(&caller_player_id));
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
/// seat's turn, unlike self-resign. Where the game plays on, runs the
/// engines the resignation put on turn (`play_engine_turns_after_retirement`).
pub(crate) async fn force_resign_seat(
    Path((game_id, seat_number)): Path<(String, u8)>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id =
        require_session(&state, &headers, "Sign in to force-resign a seat").await?;

    let (mut dto, access) = {
        let mut games = state.games.write().await;
        let game = games
            .get_mut(&game_id)
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can force-resign a seat",
            ));
        }

        game.force_resign(seat_number).map_err(ApiProblem::from)?;
        let dto = game.to_dto();
        persistence::save_game(&state.db, game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let access = resolve_viewer_access(game, Some(&caller_player_id));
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
    let still_active = dto.status != api::GameStatus::Finished;
    let event = if still_active {
        GameEventDto::StateUpdated { game: dto.clone() }
    } else {
        tracing::info!(game_id, seat_number, winner_seat = ?dto.winner_seat, "seat force-resigned by creator; game finished");
        GameEventDto::GameFinished { game: dto.clone() }
    };
    let _ = state.events.send(event);
    // The turn may have passed to an engine. Logged rather than refused: the
    // resignation itself is saved and announced, and the engines' moves
    // reach the client as events of their own, at greater versions than
    // this response.
    if still_active && let Err(error) = play_engine_turns_after_retirement(&state, &game_id).await {
        tracing::error!(
            game_id,
            ?error,
            "failed to play engine turns after force-resign"
        );
    }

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
        let mut games = state.games.write().await;
        let game = games
            .get_mut(&game_id)
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can abort a game",
            ));
        }

        game.abort().map_err(ApiProblem::from)?;
        let dto = game.to_dto();
        persistence::save_game(&state.db, game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let access = resolve_viewer_access(game, Some(&caller_player_id));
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
