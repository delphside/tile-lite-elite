use super::*;

// ========== Game Invitation Handlers ==========

/// Records a seat's invitation in `game_invitations` and sends it: **adding an
/// invited seat sends its invitation** (71-04, owner, 2026-10-14), so there is
/// no step between a seat and its invitation.
///
/// The row carries the ID the seat was added with, keyed by the seat's id, and
/// is the record of who was asked and when. Where the seat is by name, the
/// invitee is told by email; by email, the address gets the join link; an open
/// seat has nobody to tell. A seat that is not `Invited` has nothing to send.
pub(crate) async fn send_seat_invitation(
    state: &AppState,
    game_id: &str,
    seat: &Seat,
    inviter_id: &str,
    inviter_display_name: Option<&str>,
) -> Result<(), ApiProblem> {
    let Some(invitation_id) = seat.pending_invitation() else {
        return Ok(());
    };
    let invited_player = match &seat.invitation {
        Some(Invitation::ByName { player }) => persistence::get_player_by_id(&state.db, &player.0)
            .await
            .map_err(ApiProblem::from_sqlx)?,
        _ => None,
    };
    let invited_email = seat.invited_email();
    let record = persistence::create_invitation(
        &state.db,
        &invitation_id.0,
        game_id,
        invited_player.as_ref().map(|player| player.id.as_str()),
        inviter_id,
        seat.id,
        invited_email,
    )
    .await
    .map_err(ApiProblem::from_sqlx)?;

    let Some(inviter_display_name) = inviter_display_name else {
        return Ok(());
    };
    if let Some(invited_player) = &invited_player {
        crate::email::send_invitation(
            &state.email,
            &invited_player.email,
            Some(invited_player.id.as_str()),
            &invited_player.display_name,
            inviter_display_name,
            &state.public_base_url,
        )
        .await;
    } else if let Some(invited_email) = invited_email {
        let join_url = format!("{}/invite?id={}", state.public_base_url, record.id);
        crate::email::send_join_invitation(
            &state.email,
            invited_email,
            inviter_display_name,
            &join_url,
        )
        .await;
    }
    Ok(())
}

/// What `accept` and `reject` have always answered where the seat is no longer
/// to be had, in place of `apply`'s reason for it. Everything else `apply`
/// refuses keeps the sentence and reason it has.
fn invitation_refusal(error: ApplyError, unavailable: ApiProblem) -> ApiProblem {
    match error {
        ApplyError::InvitationNotAvailable | ApplyError::SeatSpent => unavailable,
        ApplyError::UnknownSeatId(_) => {
            ApiProblem::new(Reason::InvitationNotFound, "Invitation not found")
        }
        other => ApiProblem::from(Refusal::from(other)),
    }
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
    let seat_id = seat.id;
    // Only a seat still `Invited` can be invited: one that is held, or spent,
    // is not open to be.
    if seat.kind != api::SeatKind::Human || !seat.is_pending() {
        return Err(ApiProblem::new(
            Reason::SeatNotInvitable,
            "That seat is not open to be invited to",
        ));
    }
    // The first invitation sent for a seat carries the ID the seat was added
    // with. A seat added by this server already has its row, so this answers
    // only for a seat from before invitations were sent with it, and goes with
    // the route.
    let seat_invitation_id = seat.pending_invitation().map(|id| id.0.clone());
    if persistence::get_pending_invitation_for_seat(&state.db, &game_id, seat_id)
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
        seat_id,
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

    // The email send below talks to an external service and could be much
    // slower than the local DB awaits this guard was already held across, and
    // the session shows nothing new: the seat was already `Invited`.
    drop(game);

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
        seat_number: request.seat_number,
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
            // The row names the seat by its id; the list shows the number it
            // has now. A game that is gone leaves the id, which was the number
            // the seat had when no seat had been renumbered.
            let seat_number = match state.read_game(&inv.game_id).await {
                Some(game) => game.seat(inv.seat_id).map(|seat| seat.number),
                None => None,
            }
            .unwrap_or(inv.seat_id.0 as u8);
            result.push(GameInvitationDto {
                id: inv.id,
                game_id: inv.game_id,
                invited_player_id: inv.invited_player_id,
                inviting_player_id: inv.inviting_player_id,
                seat_number,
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

/// Accepts an invitation: an adapter onto `apply`, which decides who wins the
/// seat under the game's lock (71-04, principle 8). The row records the answer.
///
/// An emailed link nobody has claimed is claimed first and then accepted, in
/// one request under one lock, as this route has always taken the seat of
/// whoever follows the link and says yes (INV-2, INV-4).
pub(crate) async fn accept_invitation(
    Path(invitation_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id =
        require_session(&state, &headers, "Sign in to accept an invitation").await?;

    let record = persistence::get_invitation_by_id(&state.db, &invitation_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| ApiProblem::new(Reason::InvitationNotFound, "Invitation not found"))?;

    // The seat's name is the claimant's own: an open seat is added under a
    // placeholder, and a named seat's must not diverge from the account that
    // takes it (after a display-name change, say).
    let claimant = persistence::get_player_by_id(&state.db, &caller_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| {
            ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
        })?;

    let unavailable = || {
        ApiProblem::new(
            Reason::InvitationUnavailable,
            "This invitation is no longer available — it may already have been claimed",
        )
    };
    let (mut dto, access) = {
        let mut game = state
            .lock_game(&record.game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
        let now = now_unix_seconds();
        let caller = PlayerId(caller_player_id.clone());
        let unclaimed_link = game.seat(record.seat_id).is_some_and(|seat| {
            matches!(
                seat.state,
                SeatState::Invited {
                    addressee: None,
                    ..
                }
            ) && matches!(seat.invitation, Some(Invitation::ByEmail { .. }))
        });
        if unclaimed_link {
            game.apply(
                GameCommand::System(SystemMessage::InvitationPassed {
                    seat: record.seat_id,
                    to: caller.clone(),
                }),
                now,
            )
            .map_err(|error| invitation_refusal(error, unavailable()))?;
        }
        game.apply(
            GameCommand::sent_by(
                Some(caller),
                GameMessage::InvitationAccepted {
                    seat: record.seat_id,
                },
            )
            .resolving(Resolved {
                display_name: claimant.display_name.clone(),
                ..Resolved::default()
            }),
            now,
        )
        .map_err(|error| invitation_refusal(error, unavailable()))?;
        let dto = game.to_dto();
        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        let access = resolve_viewer_access(&game, Some(&caller_player_id));
        (dto, access)
    };
    persistence::record_invitation_answer(&state.db, &record.id, "accepted", &caller_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(
        invitation_id,
        game_id = %record.game_id,
        seat_id = record.seat_id.0,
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

/// Declines an invitation: an adapter onto `apply`. Only an invitation named
/// for the caller is theirs to decline; an open one has nobody to refuse it.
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
    let already_answered = || {
        ApiProblem::new(
            Reason::InvitationAlreadyAnswered,
            "This invitation has already been responded to",
        )
    };
    if invitation.status != "pending" {
        return Err(already_answered());
    }

    let dto = {
        let mut game = state
            .lock_game(&invitation.game_id)
            .await
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
        game.apply(
            GameCommand::sent_by(
                Some(PlayerId(caller_player_id.clone())),
                GameMessage::InvitationDeclined {
                    seat: invitation.seat_id,
                },
            ),
            now_unix_seconds(),
        )
        .map_err(|error| invitation_refusal(error, already_answered()))?;
        persistence::save_game(&state.db, &game)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        game.to_dto()
    };
    persistence::record_invitation_answer(&state.db, &invitation_id, "rejected", &caller_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    // Sent after the guard is released, so a delete may land in between; that
    // race is #408's.
    let _ = state.events.send(GameEventDto::StateUpdated { game: dto });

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
