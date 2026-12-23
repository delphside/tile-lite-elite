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
    if let Some(invited_player) = &invited_player
        // A bot's account has no address to tell.
        && let Some(address) = invited_player.email()
    {
        crate::email::send_invitation(
            &state.email,
            address,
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

/// Sends the invitation of a seat whose adding is already saved: the creator
/// has been told by then that the game changed, so a failure here, in reading
/// the inviter's name or writing the row, is logged and the change stands. The
/// seat is as it was added, and its link can be sent again.
pub(crate) async fn send_invitation_of_saved_seat(
    state: &AppState,
    game_id: &str,
    seat: &Seat,
    inviter_id: &str,
) {
    let sent = async {
        let inviter_display_name = persistence::get_player_by_id(&state.db, inviter_id)
            .await
            .map_err(ApiProblem::from_sqlx)?
            .map(|player| player.display_name);
        send_seat_invitation(
            state,
            game_id,
            seat,
            inviter_id,
            inviter_display_name.as_deref(),
        )
        .await
    };
    if let Err(problem) = sent.await {
        tracing::error!(
            game_id,
            reason = ?problem.reason(),
            "a seat's invitation could not be sent after the seat was saved"
        );
    }
}

/// Records an answer to an invitation on its row, once the answer is saved as a
/// change to the game: the row only records what happened, so a failure is
/// logged and the change stands.
pub(crate) async fn record_answer_of_saved_change(
    state: &AppState,
    game_id: &str,
    invitation_id: &str,
    status: &str,
    answered_by: Option<&str>,
) {
    if let Err(error) =
        persistence::record_invitation_answer(&state.db, invitation_id, status, answered_by).await
    {
        tracing::error!(game_id, %error, "an invitation's record could not be updated after its change was saved");
    }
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

/// The rows of an aborted game: every invitation still pending is cancelled,
/// so none is offered to its addressee as one to answer. The abort is saved by
/// now, so a failure is logged and the change stands.
pub(crate) async fn cancel_pending_invitations_of_saved_abort(state: &AppState, game_id: &str) {
    if let Err(error) = persistence::cancel_pending_invitations(&state.db, game_id).await {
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
                seat: inv.seat_id.0,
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

/// What the page behind an invitation's link shows (71-04, *Who may accept*;
/// INV-8): public, because the page an emailed link opens on is seen before the
/// visitor has an account. It names the creator, and the seat's game only to
/// its holder or addressee and for a seat anybody may take, and **never who
/// took a seat**: a seat the visitor cannot have is `spent`, whoever has it. A
/// visitor signed in as the seat's holder sees `yours` whatever the game's
/// status, and one signed in as its addressee while the game is waiting. A
/// `GET` answers nothing: each answer is its own `POST`.
pub(crate) async fn preview_invitation(
    Path(invitation_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::game::InvitationPreviewDto>, ApiProblem> {
    use api::game::InvitationPreviewDto as Preview;

    let record = linked_invitation(&state, &invitation_id).await?;
    let inviter = persistence::get_player_by_id(&state.db, &record.inviting_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(invitation_not_found)?
        .display_name;
    let visitor = authenticated_player_id(&state, &headers).await;
    let game = state
        .read_saved_game(&record.game_id)
        .await?
        .ok_or_else(invitation_not_found)?;

    let seat = game.seat(record.seat_id);
    if let Some(seat) = seat
        && visitor.is_some()
        && seat.holder() == visitor.as_deref()
    {
        return Ok(Json(Preview::Yours {
            game_id: game.id.clone(),
            seat: seat.id.0,
        }));
    }

    Ok(Json(match game.status {
        api::GameStatus::Aborted => Preview::Aborted { inviter },
        api::GameStatus::Active | api::GameStatus::Finished => Preview::Started { inviter },
        api::GameStatus::Waiting => match seat {
            Some(seat) if is_addressee(seat, visitor.as_deref()) => Preview::Yours {
                game_id: game.id.clone(),
                seat: seat.id.0,
            },
            Some(seat)
                if matches!(
                    seat.state,
                    SeatState::Invited {
                        addressee: None,
                        ..
                    }
                ) =>
            {
                let (seats_filled, seats_total) = game.seats_filled_and_total();
                Preview::Open {
                    inviter,
                    invited_email: seat.invited_email().map(str::to_string),
                    game_id: game.id.clone(),
                    variant: game.variant.clone(),
                    seats_filled,
                    seats_total,
                }
            }
            _ => Preview::Spent { inviter },
        },
    }))
}

/// Whether the seat is still waiting on the visitor: they are its addressee.
fn is_addressee(seat: &Seat, visitor: Option<&str>) -> bool {
    matches!(
        &seat.state,
        SeatState::Invited { addressee: Some(addressee), .. }
            if visitor == Some(addressee.0.as_str())
    )
}

/// Accepts by the emailed link, for the signed-in caller (INV-2, INV-3): they
/// take the seat, in one change. The caller already holding it is a success
/// that changes nothing. Refused in this order: no session, no such link, an
/// aborted game, a game that has started, a seat the link cannot give. Never a `GET`.
pub(crate) async fn accept_invitation_by_link(
    Path(invitation_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::game::InvitationAcceptedDto>, ApiProblem> {
    let caller = require_session(&state, &headers, "Sign in to accept an invitation").await?;
    let record = linked_invitation(&state, &invitation_id).await?;
    let by = PlayerId(caller.clone());
    let display_name = callers_name(&state, &caller).await?;
    let accepted = answer_by_link(
        &state,
        &record,
        SystemMessage::LinkAccepted {
            seat: record.seat_id,
            by: by.clone(),
            display_name,
        },
    )
    .await?;
    if accepted.applied.event.is_some() {
        record_answer_of_saved_change(
            &state,
            &record.game_id,
            &invitation_id,
            "accepted",
            Some(&caller),
        )
        .await;
        tracing::info!(
            invitation_id,
            game_id = %record.game_id,
            "invitation accepted"
        );
    }
    let told = accepted.told_to(&state, &Viewer::Account(by)).await?;
    Ok(Json(api::game::InvitationAcceptedDto {
        game: game_wire::accepted_to_dto(&told).game,
        seat: record.seat_id.0,
    }))
}

/// Declines by the emailed link, which takes no account and names nobody
/// (INV-2): the request's headers are not read, so a token changes nothing.
/// Refused as [`accept_invitation_by_link`] is, the session aside. Never a
/// `GET`.
pub(crate) async fn decline_invitation_by_link(
    Path(invitation_id): Path<String>,
    State(state): State<AppState>,
) -> Result<StatusCode, ApiProblem> {
    let record = linked_invitation(&state, &invitation_id).await?;
    answer_by_link(
        &state,
        &record,
        SystemMessage::LinkDeclined {
            seat: record.seat_id,
        },
    )
    .await?;
    record_answer_of_saved_change(&state, &record.game_id, &invitation_id, "rejected", None).await;
    tracing::info!(
        invitation_id,
        game_id = %record.game_id,
        "invitation declined"
    );
    Ok(StatusCode::NO_CONTENT)
}

fn invitation_not_found() -> ApiProblem {
    ApiProblem::new(Reason::InvitationNotFound, "Invitation not found")
}

/// The row behind an emailed link.
async fn linked_invitation(
    state: &AppState,
    invitation_id: &str,
) -> Result<persistence::InvitationRecord, ApiProblem> {
    persistence::get_invitation_by_id(&state.db, invitation_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(invitation_not_found)
}

/// Applies an answer by link to the row's game. The start drops spent seats,
/// and `apply` answers for the game's state first, so a waiting game without
/// the link's seat is a fault in the data: the link leads nowhere, a 404.
async fn answer_by_link(
    state: &AppState,
    record: &persistence::InvitationRecord,
    answer: SystemMessage,
) -> Result<Accepted, ApiProblem> {
    submit_with(state, &record.game_id, |_| {
        Ok(Submission::new(GameCommand::System(answer)).with_snapshot())
    })
    .await
    .map_err(|error| match error {
        SubmitError::Refused(ApplyError::UnknownSeatId(_)) => invitation_not_found(),
        other => ApiProblem::from(other),
    })
}

/// The seats anybody may take (GAME-10): `Invited` with an `Open` invitation, in
/// a game still `Waiting`, the caller's own games included, since a seated
/// player may take one. Each shows the game, the seat's id, who made the game
/// and how full it is, and nothing of the invitation: the seat is taken with
/// `InvitationAccepted { seat }`.
pub(crate) async fn list_open_seats(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<api::game::OpenSeatDto>>, ApiProblem> {
    require_session(&state, &headers, "Sign in to see the open seats").await?;
    let created = persistence::created_at_by_game(&state.db)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    // By creator and edition: a rating is one for each edition.
    let mut creators: HashMap<(String, String), Option<api::game::PlayerRefDto>> = HashMap::new();
    let mut open: Vec<api::game::OpenSeatDto> = Vec::new();
    for handle in state.game_handles().await {
        let Some(game) = read_saved_or_skip(&state, handle).await else {
            continue;
        };
        let (api::GameStatus::Waiting, Some(creator_id)) =
            (game.status, game.creator_player_id.clone())
        else {
            continue;
        };
        let seats: Vec<SeatId> = game
            .seats()
            .iter()
            .filter(|seat| seat.is_pending() && seat.invitation == Some(Invitation::Open))
            .map(|seat| seat.id)
            .collect();
        if seats.is_empty() {
            continue;
        }
        let (seats_filled, seats_total) = game.seats_filled_and_total();
        let (game_id, variant) = (game.id.clone(), game.variant.clone());
        drop(game);

        let key = (creator_id.clone(), variant.clone());
        if !creators.contains_key(&key) {
            let creator = creator_ref(&state, &creator_id, &variant).await?;
            creators.insert(key.clone(), creator);
        }
        let Some(Some(creator)) = creators.get(&key) else {
            // A creator whose account is gone has nobody to name.
            continue;
        };
        for seat in seats {
            open.push(api::game::OpenSeatDto {
                game_id: game_id.clone(),
                seat: seat.0,
                creator: creator.clone(),
                variant: variant.clone(),
                seats_filled,
                seats_total,
                created_at: created.get(&game_id).copied().unwrap_or(0),
            });
        }
    }
    open.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.game_id.cmp(&b.game_id))
            .then_with(|| a.seat.cmp(&b.seat))
    });
    Ok(Json(open))
}

/// A player as a game names one: the display name now and the rating now, in
/// the game's edition.
async fn creator_ref(
    state: &AppState,
    player_id: &str,
    edition: &str,
) -> Result<Option<api::game::PlayerRefDto>, ApiProblem> {
    let Some(player) = persistence::get_player_by_id(&state.db, player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
    else {
        return Ok(None);
    };
    let current_rating = stats::current_player_rating(&state.db, player_id, edition)
        .await
        .ok();
    Ok(Some(api::game::PlayerRefDto {
        id: player.id,
        display_name: player.display_name,
        current_rating,
    }))
}
