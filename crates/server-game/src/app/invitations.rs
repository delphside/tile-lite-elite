use super::*;

// ========== Game Invitation Handlers ==========

/// Records that a game's invitations changed, and tells everyone watching.
///
/// **Every write to `game_invitations` must end here.** A seat's invitation
/// status is rendered as part of the game but stored in its own table, and
/// `version` — the only freshness signal a client has — lives on the
/// `GameSession`. So a row written without this leaves every open tab showing
/// the old seat: not by broadcast, since none is sent, and not by an explicit
/// refresh either, since `should_apply_update` only takes a version higher
/// than the one already held. A full page reload is the only thing that
/// notices, which is how three of these were found — by reloading.
///
/// Funnelled rather than repeated because there are seven writers across
/// three modules and nothing in the type system connects them. Some of them
/// happen to be safe already — accepting claims a seat, withdrawing releases
/// one, removing a seat removes it, and each of those bumps `version` on its
/// own account. That is luck, not design: it holds only while the invitation
/// change travels with a change to the session, and it is exactly why the two
/// that did not (sending, declining) went unnoticed until somebody reloaded a
/// page. **If in doubt, call this. Calling it twice is harmless** — `version`
/// is a counter and a second identical update is discarded by the client.
///
/// The underlying split is a data-model question rather than a coding one,
/// and is tracked as its own design note.
pub(crate) async fn announce_invitation_change(
    state: &AppState,
    game_id: &str,
) -> Result<(), ApiProblem> {
    let dto = {
        let Some(mut game) = state.lock_game(game_id).await else {
            // A game that has gone since the write is not an error worth
            // failing the caller's action over — there is simply nobody left
            // to tell.
            return Ok(());
        };
        game.touch();
        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        game_dto_with_invitation_status(state, &game).await?
    };
    // Sent after the guard is released, so a delete may land in between; that
    // race is #408's.
    let _ = state.events.send(GameEventDto::StateUpdated { game: dto });
    Ok(())
}

pub(crate) async fn invite_player_to_game(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<InvitePlayerRequest>,
) -> Result<Json<GameInvitationDto>, ApiProblem> {
    let inviting_player_id = require_session(&state, &headers, "Sign in to invite players").await?;

    let game = state
        .lock_game(&game_id)
        .await
        .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

    if !caller_may_manage_game(&game, Some(&inviting_player_id)) {
        return Err(ApiProblem::new(
            Reason::NotGameCreator,
            "Only the game's creator can invite players",
        ));
    }

    if game.status != api::GameStatus::Waiting {
        return Err(ApiProblem::new(
            Reason::GameNotWaiting,
            "Game must be in waiting state to invite players",
        ));
    }

    let seat = game
        .seats()
        .iter()
        .find(|p| p.number == request.seat_number)
        .ok_or_else(|| ApiProblem::new(Reason::UnknownSeat, "No such seat"))?;
    // Only a seat still `Invited` can be invited: one that is held, or spent,
    // is not open to be.
    if seat.kind != api::SeatKind::Human || !seat.is_pending() {
        return Err(ApiProblem::new(
            Reason::SeatNotInvitable,
            "That seat is not open to be invited to",
        ));
    }
    // The first invitation sent for a seat carries the ID the seat was added
    // with; step 4b makes it the only one.
    let seat_invitation_id = seat.pending_invitation().map(|id| id.0.clone());
    if persistence::get_pending_invitation_for_seat(&state.db, &game_id, request.seat_number)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .is_some()
    {
        return Err(ApiProblem::new(
            Reason::SeatInvitationPending,
            "This seat already has a pending invitation",
        ));
    }

    if request.invited_display_name.is_some() && request.invited_email.is_some() {
        return Err(ApiProblem::new(
            Reason::InvitationTargetAmbiguous,
            // **A player, not a User ID** — owner, 2026-09-09. The invitation
            // flow is about a person you are inviting into a game, and within
            // the game a person is a player. D48's distinction is credential
            // versus person: `User ID` where it identifies an account, the
            // domain word where it means somebody to play against. This message
            // and the two placeholders beside it were left saying `User` when
            // the login form was corrected.
            "An invitation can target a player or an email, not both",
        ));
    }

    // `None` means an open/stranger invitation — any logged-in player may
    // accept it, not just one specific invitee.
    let invited_player = match &request.invited_display_name {
        Some(display_name) => Some(
            persistence::get_player_by_name(&state.db, display_name)
                .await
                .map_err(ApiProblem::from_sqlx)?
                .ok_or_else(|| {
                    ApiProblem::new(
                        Reason::PlayerNotFound,
                        format!("No player named '{display_name}'"),
                    )
                })?,
        ),
        None => None,
    };
    let invited_email = request.invited_email.as_deref();

    let inviting_player = persistence::get_player_by_id(&state.db, &inviting_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| {
            ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
        })?;

    let sent_before = persistence::get_invitations_for_game(&state.db, &game_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    let invitation_id = match seat_invitation_id {
        Some(id) if !sent_before.iter().any(|row| row.id == id) => id,
        _ => Uuid::new_v4().to_string(),
    };
    let record = persistence::create_invitation(
        &state.db,
        &invitation_id,
        &game_id,
        invited_player.as_ref().map(|p| p.id.as_str()),
        &inviting_player_id,
        request.seat_number,
        invited_email,
    )
    .await
    .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(
        game_id,
        invitation_id,
        seat_number = request.seat_number,
        invited_player_id = record.invited_player_id.as_deref(),
        "invitation created"
    );

    // `game`/`seat` (borrowed from this guard) aren't needed past this
    // point — released explicitly: `announce_invitation_change` locks the
    // same game, which would wait on this guard forever, and the email send
    // below, which talks to an external service and could be much slower
    // than the local DB awaits this guard was already (pre-existing
    // pattern) held across.
    drop(game);

    announce_invitation_change(&state, &game_id).await?;

    // Named and email invitations have a specific address to notify — an
    // open/stranger invitation has no invitee yet, just an open seat.
    if let Some(invited_player) = &invited_player {
        crate::email::send_invitation(
            &state.email,
            &invited_player.email,
            Some(invited_player.id.as_str()),
            &invited_player.display_name,
            &inviting_player.display_name,
            &state.public_base_url,
        )
        .await;
    } else if let Some(invited_email) = invited_email {
        let join_url = format!("{}/invite?id={}", state.public_base_url, record.id);
        crate::email::send_join_invitation(
            &state.email,
            invited_email,
            &inviting_player.display_name,
            &join_url,
        )
        .await;
    }

    Ok(Json(GameInvitationDto {
        id: record.id,
        game_id: record.game_id,
        invited_player_id: record.invited_player_id,
        inviting_player_id: record.inviting_player_id,
        seat_number: record.seat_number,
        status: InvitationStatus::Pending,
        created_at: record.created_at,
        responded_at: None,
        inviting_player_display_name: inviting_player.display_name,
    }))
}

/// A player's invitations are theirs alone: the caller signs in, and asks for
/// their own id. The listing itself is `invitations_for_player`, kept apart
/// so the database-failure test below can reach it past the sign-in — a
/// closed pool fails the token lookup first, which `player_id_for_token`
/// reports as no session.
pub(crate) async fn list_player_invitations(
    Path(player_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<GameInvitationDto>>, ApiProblem> {
    let caller_player_id =
        require_session(&state, &headers, "Sign in to see your invitations").await?;
    if caller_player_id != player_id {
        return Err(ApiProblem::new(
            Reason::NotYourInvitations,
            "You can only see your own invitations",
        ));
    }
    invitations_for_player(&state, &player_id).await
}

async fn invitations_for_player(
    state: &AppState,
    player_id: &str,
) -> Result<Json<Vec<GameInvitationDto>>, ApiProblem> {
    // **`from_sqlx`, like every other database call.** These two were the last
    // sites still answering `bad_request("Database error")` after #380 swept
    // the rest on 2026-09-13, and the status code was the real defect rather
    // than the string: a pool timeout that would clear in two seconds told the
    // caller they had made a bad request and that retrying was pointless.
    // `|_|` also discarded the error, so the failure reached neither the caller
    // nor the log. #399.
    let invitations = persistence::get_invitations_for_player(&state.db, player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    let mut result = Vec::new();
    for inv in invitations {
        let inviting_player = persistence::get_player_by_id(&state.db, &inv.inviting_player_id)
            .await
            .map_err(ApiProblem::from_sqlx)?;

        if let Some(inviter) = inviting_player {
            result.push(GameInvitationDto {
                id: inv.id,
                game_id: inv.game_id,
                invited_player_id: inv.invited_player_id,
                inviting_player_id: inv.inviting_player_id,
                seat_number: inv.seat_number,
                status: invitation_status_from_str(&inv.status),
                created_at: inv.created_at,
                responded_at: inv.responded_at,
                inviting_player_display_name: inviter.display_name,
            });
        }
    }

    Ok(Json(result))
}

pub(crate) fn invitation_status_from_str(status: &str) -> InvitationStatus {
    match status {
        "accepted" => InvitationStatus::Accepted,
        "rejected" => InvitationStatus::Rejected,
        "cancelled" => InvitationStatus::Cancelled,
        _ => InvitationStatus::Pending,
    }
}

/// Unauthenticated: the landing page an emailed join link opens on needs
/// this before the visitor has necessarily registered or logged in — see
/// `api::InvitationPreviewDto`'s doc comment for exactly what it does and
/// doesn't reveal.
pub(crate) async fn preview_invitation(
    Path(invitation_id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<api::InvitationPreviewDto>, ApiProblem> {
    let invitation = persistence::get_invitation_by_id(&state.db, &invitation_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| ApiProblem::new(Reason::InvitationNotFound, "Invitation not found"))?;
    let inviter = persistence::get_player_by_id(&state.db, &invitation.inviting_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| ApiProblem::new(Reason::InvitationNotFound, "Invitation not found"))?;

    Ok(Json(api::InvitationPreviewDto {
        inviting_player_display_name: inviter.display_name,
        status: invitation_status_from_str(&invitation.status),
    }))
}

pub(crate) async fn accept_invitation(
    Path(invitation_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id =
        require_session(&state, &headers, "Sign in to accept an invitation").await?;

    // Race-safe: for an open invitation, this is where "first to accept
    // wins" is actually decided (an atomic DB update, not a check-then-act
    // in application code) — see `claim_invitation`.
    let record = persistence::claim_invitation(&state.db, &invitation_id, &caller_player_id)
        .await
        .map_err(|error| match error {
            persistence::ClaimInvitationError::NotFound => {
                ApiProblem::new(Reason::InvitationNotFound, "Invitation not found")
            }
            persistence::ClaimInvitationError::NoLongerAvailable => ApiProblem::new(
                Reason::InvitationUnavailable,
                "This invitation is no longer available — it may already have been claimed",
            ),
            persistence::ClaimInvitationError::NotYourInvitation => ApiProblem::new(
                Reason::NotYourInvitation,
                "This invitation was not sent to you",
            ),
        })?;

    // Needed to fill in the seat's real display name below — an Open
    // seat's participant row is created with a generic "Open seat"
    // placeholder (there's no invitee to name yet), and a Named seat's
    // already-correct name shouldn't silently diverge from the account
    // that actually claimed it (e.g. after a display-name change).
    let claimant = persistence::get_player_by_id(&state.db, &caller_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| {
            ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
        })?;

    let (mut dto, access) = {
        let mut game = state
            .lock_game(&record.game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
        // Through the method, not inline: `claim_seat` bumps `version`, and
        // without that the state change reaches no client at all — not by
        // broadcast, and not by an explicit Refresh either.
        game.claim_seat(
            record.seat_number,
            caller_player_id.clone(),
            claimant.display_name.clone(),
        );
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

    tracing::info!(
        invitation_id,
        game_id = %record.game_id,
        seat_number = record.seat_number,
        player_id = %caller_player_id,
        "invitation accepted; seat claimed"
    );

    // Broadcast the unredacted dto — per-connection redaction happens in
    // `stream_events`, not here (see the identical note in `start_game`).
    // Sent after the guard is released, so a delete may land in between; that
    // race is #408's.
    let _ = state
        .events
        .send(GameEventDto::StateUpdated { game: dto.clone() });
    Ok(Json(redact_game_state(dto, &access)))
}

pub(crate) async fn reject_invitation(
    Path(invitation_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiProblem> {
    let caller_player_id =
        require_session(&state, &headers, "Sign in to reject an invitation").await?;

    let invitations = persistence::get_invitations_for_player(&state.db, &caller_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    let invitation = invitations
        .iter()
        .find(|inv| inv.id == invitation_id)
        .ok_or_else(|| {
            // Either it doesn't exist, or it's an open invitation with no
            // single invitee — either way, there's nothing for this caller
            // to reject.
            ApiProblem::new(Reason::InvitationNotFound, "Invitation not found")
        })?;
    if invitation.status != "pending" {
        return Err(ApiProblem::new(
            Reason::InvitationAlreadyAnswered,
            "This invitation has already been responded to",
        ));
    }

    persistence::update_invitation_status(&state.db, &invitation_id, "rejected")
        .await
        .map_err(ApiProblem::from_sqlx)?;

    announce_invitation_change(&state, &invitation.game_id).await?;

    tracing::info!(invitation_id, player_id = %caller_player_id, "invitation rejected");

    Ok(Json(serde_json::json!({
        "status": "rejected"
    })))
}

#[cfg(test)]
mod database_failures {
    use super::*;
    use crate::app::tests::{create_test_state, test_database_url};

    /// **A database failure here is a server fault, and the status has to say
    /// so.** Until 2026-09-21 this endpoint answered `400 Database error`, so a
    /// pool timeout that would clear in two seconds told the caller they had
    /// made a bad request and that retrying was pointless. #399.
    ///
    /// **Closing the pool is the one transient failure a test can cause.**
    /// `is_transient` classifies `PoolClosed` alongside `PoolTimedOut` and
    /// SQLite's busy and locked codes, and those need real contention — which
    /// is why #380's own classification rests on a throwaway measurement
    /// against a live pool rather than on a unit test. What this asserts is the
    /// half that matters here: the handler routes through `from_sqlx` at all,
    /// rather than mapping to a status of its own.
    #[tokio::test]
    async fn listing_invitations_answers_503_when_the_pool_is_gone() {
        let state = create_test_state(&test_database_url()).await;
        state.db.close().await;

        let problem = invitations_for_player(&state, "any-player")
            .await
            .expect_err("a closed pool cannot answer");

        assert_eq!(
            problem.status_for_test(),
            StatusCode::SERVICE_UNAVAILABLE,
            "a closed pool is load, not a bad request: {}",
            problem.message_for_test()
        );
        assert!(
            !problem.message_for_test().contains("Database"),
            "the message still names the subsystem: {}",
            problem.message_for_test()
        );
    }
}
