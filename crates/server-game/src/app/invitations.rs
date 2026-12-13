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
) -> Result<Option<persistence::InvitationRecord>, ApiProblem> {
    let Some(invitation_id) = seat.pending_invitation() else {
        return Ok(None);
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
        return Ok(Some(record));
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
    Ok(Some(record))
}

/// What `accept` and `reject` have always answered where the seat is no longer
/// to be had, in place of `apply`'s reason for it. Everything else `apply`
/// refuses keeps the sentence and reason it has.
fn invitation_refusal(error: SubmitError, unavailable: ApiProblem) -> ApiProblem {
    match error {
        SubmitError::Refused(ApplyError::InvitationNotAvailable | ApplyError::SeatSpent) => {
            unavailable
        }
        SubmitError::Refused(ApplyError::UnknownSeatId(_)) => {
            ApiProblem::new(Reason::InvitationNotFound, "Invitation not found")
        }
        other => ApiProblem::from(other),
    }
}

/// Sends the invitation of a seat the creator staged and never sent, as this
/// route always has. **It sends what the seat is for, and no other**: the
/// invitation is the seat's (its target, set when the seat was added, and its
/// ID, which the row and the link carry), so a request naming somebody else is
/// refused rather than written beside the seat. A seat this server added has
/// already been sent, and answers `SEAT_INVITATION_PENDING`. Goes at step 10,
/// with the old seat model it serves.
pub(crate) async fn invite_player_to_game(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<InvitePlayerRequest>,
) -> Result<Json<GameInvitationDto>, ApiProblem> {
    let inviting_player_id = require_session(&state, &headers, "Sign in to invite players").await?;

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

    // Under the game's lock: who may send, which seat, and that it is the seat's
    // own invitation that is sent. A seat nothing was sent for takes the ID the
    // row and the link carry, which is random.
    let mut seat_id = SeatId(u32::MAX);
    let sent = submit_if(&state, &game_id, |game| {
        if !caller_may_manage_game(game, Some(&inviting_player_id)) {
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
        seat_id = seat.id;
        // Only a seat still `Invited` can be invited: one that is held, or
        // spent, is not open to be.
        if seat.kind != api::SeatKind::Human || !seat.is_pending() {
            return Err(ApiProblem::new(
                Reason::SeatNotInvitable,
                "That seat is not open to be invited to",
            ));
        }
        let matches_seat = match &seat.invitation {
            Some(Invitation::ByName { player }) => {
                invited_player.as_ref().map(|p| p.id.as_str()) == Some(player.0.as_str())
            }
            Some(Invitation::ByEmail { email }) => {
                invited_player.is_none()
                    && invited_email.is_some_and(|sent| sent.eq_ignore_ascii_case(email))
            }
            Some(Invitation::Open) | None => invited_player.is_none() && invited_email.is_none(),
        };
        if !matches_seat {
            return Err(ApiProblem::new(
                Reason::SeatNotInvitable,
                "That seat's invitation is for somebody else",
            ));
        }
        if !seat.is_unsent(&game.id) {
            // Already has the ID it was sent under: nothing to change.
            return Ok(None);
        }
        Ok(Some(
            Submission::new(GameCommand::System(SystemMessage::InvitationSent {
                seat: seat.id,
                invitation: InvitationId::new(),
            }))
            .without_state()
            .with_snapshot(),
        ))
    })
    .await?;

    // The seat's own invitation, as it now stands. Where the seat was changed,
    // it is read from the game as the change left it, so nothing after the
    // change answers 503 for a change that happened; where nothing was to
    // change, from the game, and a game that has gone since is answered as one
    // that does not exist.
    let changed = sent.and_then(|accepted| accepted.snapshot);
    let seat = match changed {
        Some(game) => game.seat(seat_id).cloned(),
        None => state
            .read_saved_game(&game_id)
            .await?
            .and_then(|game| game.seat(seat_id).cloned()),
    }
    .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
    if let Some(invitation) = seat.pending_invitation()
        && persistence::get_invitations_for_game(&state.db, &game_id)
            .await
            .map_err(ApiProblem::from_sqlx)?
            .iter()
            .any(|row| row.id == invitation.0)
    {
        return Err(ApiProblem::new(
            Reason::SeatInvitationPending,
            "This seat already has a pending invitation",
        ));
    }
    let record = send_seat_invitation(
        &state,
        &game_id,
        &seat,
        &inviting_player_id,
        Some(&inviting_player.display_name),
    )
    .await?
    .ok_or_else(|| {
        ApiProblem::new(
            Reason::SeatNotInvitable,
            "That seat is not open to be invited to",
        )
    })?;

    tracing::info!(
        game_id,
        invitation_id = %record.id,
        seat_number = request.seat_number,
        invited_player_id = record.invited_player_id.as_deref(),
        "invitation created"
    );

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
            let seat_number = match state.read_saved_game(&inv.game_id).await {
                Ok(Some(game)) => game.seat(inv.seat_id).map(|seat| seat.number),
                _ => None,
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
/// An emailed link nobody has claimed is claimed first and then accepted: two
/// changes, each under the game's lock in its turn, as this route has always
/// taken the seat of whoever follows the link and says yes (INV-2, INV-4).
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
    // The invitation answered is the one the seat is waiting on: a row of
    // `game_invitations` is the record of an invitation, and the seat decides
    // whose it is. A row the seat is not waiting on (one that was cancelled,
    // answered or replaced, or written for another seat) takes nothing.
    // Checked under the game's lock, with the change it guards.
    let live = |game: &GameSession| -> Result<(), ApiProblem> {
        if record.status == "pending"
            && game
                .seat(record.seat_id)
                .and_then(Seat::pending_invitation)
                .is_some_and(|waiting| waiting.0 == record.id)
        {
            Ok(())
        } else {
            Err(unavailable())
        }
    };
    // An emailed link nobody has claimed is claimed first and then accepted:
    // two changes, each saved, logged and published as one (`InvitationPassed`,
    // then `InvitationAccepted`), as this route has always taken the seat of
    // whoever follows the link and says yes. Each is decided under the game's
    // lock, so there is one winner of the seat (INV-2, INV-4).
    let caller = PlayerId(caller_player_id.clone());
    let unclaimed_link = state
        .read_saved_game(&record.game_id)
        .await?
        .is_some_and(|game| {
            game.seat(record.seat_id).is_some_and(|seat| {
                matches!(
                    seat.state,
                    SeatState::Invited {
                        addressee: None,
                        ..
                    }
                ) && matches!(seat.invitation, Some(Invitation::ByEmail { .. }))
            })
        });
    if unclaimed_link {
        submit_with(&state, &record.game_id, |game| {
            live(game)?;
            Ok(
                Submission::new(GameCommand::System(SystemMessage::InvitationPassed {
                    seat: record.seat_id,
                    to: caller.clone(),
                }))
                .without_state(),
            )
        })
        .await
        .map_err(|error| invitation_refusal(error, unavailable()))?;
    }
    let accepted = submit_with(&state, &record.game_id, |game| {
        live(game)?;
        Ok(Submission::new(
            GameCommand::sent_by(
                Some(caller.clone()),
                GameMessage::InvitationAccepted {
                    seat: record.seat_id,
                },
            )
            .resolving(Resolved {
                display_name: claimant.display_name.clone(),
                ..Resolved::default()
            }),
        )
        .viewed_by(Some(&caller_player_id)))
    })
    .await
    .map_err(|error| invitation_refusal(error, unavailable()))?;
    persistence::record_invitation_answer(&state.db, &record.id, "accepted", &caller_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(
        invitation_id,
        game_id = %record.game_id,
        seat_id = record.seat_id.0,
        player_id = %caller_player_id,
        "invitation accepted; seat claimed"
    );

    Ok(Json(accepted.answer()?))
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

    submit(
        &state,
        &invitation.game_id,
        Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::InvitationDeclined {
                seat: invitation.seat_id,
            },
        ))
        .without_state(),
    )
    .await
    .map_err(|error| invitation_refusal(error, already_answered()))?;
    persistence::record_invitation_answer(&state.db, &invitation_id, "rejected", &caller_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;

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
