use super::*;

pub(crate) async fn list_games(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<api::GameSummaryDto>>, ApiProblem> {
    // The list is inherently personal — which games show up depends on who's
    // asking — so there's no meaningful "browse everything" mode anymore.
    let caller_player_id = require_session(&state, &headers, "Sign in to see your games").await?;

    // Turn expiry and move-time reminders run on the scheduler now (#400,
    // `scheduler::spawn_scheduler`), not here. Retention and the daily size
    // measurement stay lazy — deferred by the owner, 2026-09-22, until
    // Capacity Planning's own schedules are ready.
    expire_old_terminal_games(&state).await;
    record_database_size(&state).await;
    if let Err(error) = persistence::delete_expired_sessions(&state.db).await {
        tracing::error!(%error, "failed to delete expired sessions");
    }

    let last_activity = persistence::last_activity_by_game(&state.db)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    let named_invitations = persistence::get_invitations_for_player(&state.db, &caller_player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    let open_invitations = persistence::get_open_invitations(&state.db)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    let mut summaries: Vec<api::GameSummaryDto> = Vec::new();

    // One game's lock at a time, released before the next. A read guard: the
    // listing changes nothing, and waits only for a writer on that game.
    for handle in state.game_handles().await {
        let Some(game) = read_saved_or_skip(&state, handle).await else {
            continue;
        };
        let game = &*game;
        let last_activity_at = last_activity.get(&game.id).copied().unwrap_or(0);
        // The address a seat was invited at is the creator's to see (for the
        // re-send button) and nobody else's — the same rule
        // `redact_game_state` applies to the full state.
        let summary_for_caller = |game: &GameSession| {
            let mut summary = game.to_summary_dto(last_activity_at);
            if game.creator_player_id.as_deref() != Some(caller_player_id.as_str()) {
                for participant in &mut summary.participants {
                    participant.invited_email = None;
                }
            }
            summary
        };

        let is_participant = game
            .seats()
            .iter()
            .any(|p| p.holder() == Some(caller_player_id.as_str()));
        if is_participant {
            let removed_by_caller = game
                .seats()
                .iter()
                .any(|p| p.holder() == Some(caller_player_id.as_str()) && p.hidden_by_player);
            if removed_by_caller {
                continue;
            }
            let relationship = if game.status == api::GameStatus::Active
                && game
                    .seats()
                    .get(game.current_seat as usize)
                    .and_then(|p| p.holder())
                    == Some(caller_player_id.as_str())
            {
                api::GameRelationship::YourTurn
            } else {
                api::GameRelationship::Participant
            };
            let mut summary = summary_for_caller(game);
            summary.relationship = relationship;
            // The newest message this caller did not send. Their own never
            // counts as unread.
            summary.last_message_received_at = game
                .messages
                .iter()
                .filter(|message| message.player_id != caller_player_id)
                .map(|message| message.created_at)
                .max();
            summaries.push(summary);
            continue;
        }

        if let Some(invitation) = named_invitations
            .iter()
            .find(|inv| inv.game_id == game.id && inv.status == "pending")
        {
            let mut summary = summary_for_caller(game);
            summary.relationship = api::GameRelationship::InvitedByName;
            summary.invitation_id = Some(invitation.id.clone());
            summaries.push(summary);
            continue;
        }

        if let Some(invitation) = open_invitations.iter().find(|inv| inv.game_id == game.id) {
            let mut summary = summary_for_caller(game);
            summary.relationship = api::GameRelationship::InvitedOpen;
            summary.invitation_id = Some(invitation.id.clone());
            summaries.push(summary);
            continue;
        }

        // Not seated and not invited — still show it if the caller is the
        // one who created it (e.g. an Engine vs Engine game set up to
        // watch, where nobody is ever seated as a human) and they haven't
        // removed it (the unseated-creator counterpart to the seated
        // `removed_by_caller` check above).
        if game.creator_player_id.as_deref() == Some(caller_player_id.as_str())
            && !game.removed_by_creator()
        {
            let mut summary = summary_for_caller(game);
            summary.relationship = api::GameRelationship::Creator;
            summaries.push(summary);
        }
    }

    summaries.sort_by_key(|s| std::cmp::Reverse(s.last_activity_at));

    Ok(Json(summaries))
}

pub(crate) async fn create_game(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateGameRequest>,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    // Every seat now needs a real accepting/claiming party (the creator
    // themselves, a named invitee, or a stranger who accepts an open
    // invitation) — there's no more "anonymous, open to whoever clicks it"
    // seat, so creating a game requires being signed in.
    let creator_player_id = require_session(&state, &headers, "Sign in to create a game").await?;

    // Two, not one. A single-seat game is not merely pointless: the game ends
    // as soon as one seat or fewer is still unresigned, which is true of a
    // solo game from its first turn, so it finished after one move and
    // declared that seat the winner. The finish rule is right — somebody left
    // and one remains — and this is the precondition it always assumed.
    if request.seats.len() < MINIMUM_SEATS {
        return Err(ApiProblem::new(
            Reason::TooFewSeats,
            "A game needs at least two seats",
        ));
    }

    let creator_claims = request
        .seats
        .iter()
        .filter(|seat| {
            seat.kind == api::SeatKind::Human && matches!(seat.claim, Some(api::SeatClaim::Creator))
        })
        .count();
    if creator_claims > 1 {
        return Err(ApiProblem::new(
            Reason::CreatorClaimMisused,
            "Only one seat can be claimed by the creator",
        ));
    }
    if request
        .seats
        .iter()
        .any(|seat| seat.kind == api::SeatKind::Human && seat.claim.is_none())
    {
        return Err(ApiProblem::new(
            Reason::SeatClaimMissing,
            "Every human seat needs a claim: creator, named, or open",
        ));
    }

    // Resolve every named invitee up front, before creating anything, so a
    // typo'd name fails cleanly instead of leaving a half-built game behind.
    let mut named_invitees: HashMap<u8, persistence::PlayerRecord> = HashMap::new();
    for (seat_number, seat) in request.seats.iter().enumerate() {
        if let Some(api::SeatClaim::Named { display_name }) = &seat.claim {
            let player = persistence::get_player_by_name(&state.db, display_name)
                .await
                .map_err(ApiProblem::from_sqlx)?
                .ok_or_else(|| {
                    ApiProblem::new(
                        Reason::PlayerNotFound,
                        format!("No player named '{display_name}'"),
                    )
                })?;
            named_invitees.insert(seat_number as u8, player);
        }
    }

    let variant_name = request.variant.as_deref().unwrap_or("official");
    let rules = rules_shared::VariantRules::by_name(variant_name).ok_or_else(|| {
        ApiProblem::new(
            Reason::UnknownVariant,
            format!("Unknown game variant '{variant_name}'"),
        )
    })?;
    let seats = request
        .seats
        .into_iter()
        .enumerate()
        .map(|(seat_number, seat)| {
            // The invitee's name as *they* registered it, not as the inviter
            // typed it. Names match case-insensitively, so inviting "steve"
            // finds Steve — and without this the seat would carry "steve" for
            // the life of the game, which is somebody else's name for them.
            // Adding a seat to an existing game already resolves this way;
            // creating a game did not.
            let named = named_invitees.get(&(seat_number as u8));
            let display_name = named
                .map(|player| player.display_name.clone())
                .unwrap_or(seat.display_name);
            // Only an engine seat has an engine; a human seat is rated by its
            // player, and a seat with both is not rated at all.
            match (seat.kind, seat.claim) {
                (api::SeatKind::Engine, _) => {
                    Seat::claimed(None, display_name, api::SeatKind::Engine, seat.engine_id)
                }
                (api::SeatKind::Human, Some(api::SeatClaim::Creator)) => Seat::claimed(
                    Some(PlayerId(creator_player_id.clone())),
                    display_name,
                    api::SeatKind::Human,
                    None,
                ),
                (api::SeatKind::Human, Some(api::SeatClaim::Email { email })) => {
                    Seat::invited(Invitation::ByEmail { email }, display_name)
                }
                (api::SeatKind::Human, Some(api::SeatClaim::Named { .. })) => {
                    let player = PlayerId(
                        named
                            .expect("every named seat was resolved above")
                            .id
                            .clone(),
                    );
                    // Inviting yourself by name is your own seat (#106; 71-04),
                    // as adding one is: claimed on the spot, with no invitation.
                    if player.0 == creator_player_id {
                        Seat::claimed(Some(player), display_name, api::SeatKind::Human, None)
                    } else {
                        Seat::invited(Invitation::ByName { player }, display_name)
                    }
                }
                (api::SeatKind::Human, _) => Seat::invited(Invitation::Open, display_name),
            }
        })
        .collect::<Vec<_>>();

    // A caller-supplied seed exists purely for deterministic tests; real
    // play must get a fresh shuffle each time. The old fallback was a fixed
    // constant, so every game created through the UI (which never sends a
    // seed) dealt the exact same racks in the exact same order, every game.
    let seed = request.seed.unwrap_or_else(rand::random);
    // Rejected rather than clamped: a caller asking for ten seconds has
    // misunderstood the feature, and silently substituting an hour hides that
    // from them. Not reachable through the UI, which offers a fixed set of
    // choices — this guards what the API accepts from any other client.
    let move_time_limit_seconds = match request.move_time_limit_seconds {
        None => api::settings::DEFAULT_MOVE_TIME_LIMIT_SECONDS,
        Some(requested)
            if (api::settings::MIN_MOVE_TIME_LIMIT_SECONDS
                ..=api::settings::MAX_MOVE_TIME_LIMIT_SECONDS)
                .contains(&requested) =>
        {
            requested
        }
        Some(requested) => {
            let (limit, field_value) = if requested < api::settings::MIN_MOVE_TIME_LIMIT_SECONDS {
                (api::settings::MIN_MOVE_TIME_LIMIT_SECONDS, requested)
            } else {
                (api::settings::MAX_MOVE_TIME_LIMIT_SECONDS, requested)
            };
            return Err(ApiProblem::new(
                Reason::MoveTimeLimitOutOfRange,
                format!(
                    "move_time_limit_seconds must be between {} and {} seconds (got {requested})",
                    api::settings::MIN_MOVE_TIME_LIMIT_SECONDS,
                    api::settings::MAX_MOVE_TIME_LIMIT_SECONDS,
                ),
            )
            .with_violation("move_time_limit_seconds", field_value, limit));
        }
    };
    let game = GameSession::new(
        Uuid::new_v4().to_string(),
        seats,
        Some(creator_player_id.clone()),
        seed,
        rules,
        move_time_limit_seconds,
    );
    let access = resolve_viewer_access(&game, Some(&creator_player_id));

    // Saved at version 1 with `Created` as the first row of its log.
    game_service::create(&state, &game, &creator_player_id).await?;

    // Every invited seat's invitation goes out with the game (71-04, *Adding
    // an invited seat sends its invitation*): a row under the ID the seat was
    // added with, and an email where there is somebody to tell. Only fetched
    // if there is a seat to send for — the common case (no invitees, or open
    // seats only) still pays for nothing it will not use.
    if game.seats().iter().any(Seat::is_pending) {
        let creator_display_name = persistence::get_player_by_id(&state.db, &creator_player_id)
            .await
            .map_err(ApiProblem::from_sqlx)?
            .map(|player| player.display_name);
        for seat in game.seats() {
            send_seat_invitation(
                &state,
                &game.id,
                seat,
                &creator_player_id,
                creator_display_name.as_deref(),
            )
            .await?;
        }
    }

    tracing::info!(
        game_id = %game.id,
        creator_player_id = %creator_player_id,
        seats = game.seats().len(),
        move_time_limit_seconds,
        "game created"
    );

    let mut dto = game.to_dto();
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    let dto = redact_game_state(dto, &access);
    state.insert_game(game).await;
    Ok(Json(dto))
}

pub(crate) async fn get_game(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = authenticated_player_id(&state, &headers).await;

    expire_overdue_turn(&state, &game_id).await;

    // A read guard: this route changes nothing.
    let game = state
        .read_saved_game(&game_id)
        .await?
        .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
    let access = resolve_viewer_access(&game, caller_player_id.as_deref());
    if access == ViewerAccess::Rejected {
        // 401 only when there is nobody to be. A signed-in caller who is not
        // in this game is *authenticated and not allowed*, which is 403 — see
        // docs/4.3's status table. Answering 401 told the client its session
        // was invalid, and a client that acts on that logs the caller out for
        // opening somebody else's game. Every new player meets this, because
        // the games list includes open invitations they may not view.
        return Err(match caller_player_id {
            None => no_session(&headers, "Sign in to view this game"),
            Some(_) => ApiProblem::new(Reason::NotInGame, "You are not part of this game"),
        });
    }
    let mut dto = game.to_dto();
    drop(game);
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    // Not just for the moment a game finishes — reopening an old finished
    // game later should still show what it did to your rating, not only
    // the one-time broadcast at the moment it happened. A no-op query
    // whenever `dto.status` isn't `Finished`.
    stats::attach_rating_deltas(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    Ok(Json(redact_game_state(dto, &access)))
}

pub(crate) async fn start_game(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(_request): Json<StartGameRequest>,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = require_session(&state, &headers, "Sign in to start a game").await?;

    // `apply` checks the roster as the start drops the spent seats (GAME-3: at
    // least two seats left, none still pending). A game that has started
    // already is answered with the game as it stands, as it always has been:
    // `apply` answers a second start with a success that changes nothing, which
    // saves and publishes nothing (71-03; design authority ruling 4), and an
    // aborted game's refusal leaves nothing to undo.
    match submit_with(&state, &game_id, |game| {
        if !caller_may_manage_game(game, Some(&caller_player_id)) {
            return Err(ApiProblem::new(
                Reason::NotGameCreator,
                "Only the game's creator can start it",
            ));
        }
        Ok(Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::Start,
        ))
        .without_state())
    })
    .await
    {
        Ok(_) | Err(SubmitError::Refused(ApplyError::GameNotWaiting)) => {}
        Err(error) => return Err(error.into()),
    }

    // The game's lock is let go before the engines play: see
    // `run_engine_turns`'s own doc comment for why holding it across the whole
    // multi-turn loop would starve the game's other requests for the entire
    // duration of an all-engine game.
    run_engine_turns(&state, &game_id).await?;

    let dto = current_state_for(&state, &game_id, &caller_player_id).await?;
    tracing::info!(game_id = %game_id, status = ?dto.status, "game started");
    Ok(Json(dto))
}

/// The game as it stands, for the caller to see, with the ratings a client
/// shows. For a route whose answer is the game after the engines have played,
/// which is later than the change the caller made.
///
/// `resolve_viewer_access` may resolve a caller who is tied to the game not at
/// all (any signed-in user may start an all-engine game) to `Rejected`, and
/// `redact_game_state` treats `Rejected` as `Creator`: no racks, no chat.
async fn current_state_for(
    state: &AppState,
    game_id: &str,
    caller_player_id: &str,
) -> Result<api::GameStateDto, ApiProblem> {
    // A read guard: this changes nothing.
    let (mut dto, access) = {
        let game = state
            .read_saved_game(game_id)
            .await?
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
        let access = resolve_viewer_access(&game, Some(caller_player_id));
        (game.to_dto(), access)
    };
    stats::attach_current_ratings(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    // An all-engine game can finish entirely within `run_engine_turns`, so
    // `dto.status` may already be `Finished` here, and a seated participant's
    // rating may have just moved.
    stats::attach_rating_deltas(&state.db, &mut dto)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    Ok(redact_game_state(dto, &access))
}

/// The one rule for acting as a seat, shared by `submit_action` and
/// `preview_move`: the caller is signed in, and the seat is a human seat
/// that this caller holds.
///
/// Stated positively on purpose. The earlier form refused a *human* seat held
/// by somebody else, which left every other seat — an engine's, or a number
/// no seat has — open to anybody, signed in or not. A seat with no owner is
/// nobody's to act for, not everybody's: an engine moves through the
/// scheduler, and an unclaimed human seat means an invitation is still
/// outstanding.
///
/// 401 without a session and 403 with one — #379. The caller with a session
/// is authenticated and not allowed, which is what 403 means; 401 tells a
/// client to refresh its session, and a client that does will refresh, retry
/// and get 401 forever.
fn require_own_seat(
    game: &GameSession,
    seat_number: u8,
    caller_player_id: Option<&str>,
    headers: &HeaderMap,
) -> Result<(), ApiProblem> {
    let caller_player_id =
        caller_player_id.ok_or_else(|| no_session(headers, "Sign in to play this game"))?;
    let holds_seat = game.seats().iter().any(|seat| {
        seat.number == seat_number
            && seat.kind == api::SeatKind::Human
            && seat.holder() == Some(caller_player_id)
    });
    if holds_seat {
        Ok(())
    } else {
        Err(ApiProblem::new(
            Reason::NotYourSeat,
            "This seat belongs to a different player",
        ))
    }
}

pub(crate) async fn submit_action(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<GameActionRequest>,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = authenticated_player_id(&state, &headers).await;

    expire_overdue_turn(&state, &game_id).await;

    submit_with(&state, &game_id, |game| {
        require_own_seat(
            game,
            request.seat_number,
            caller_player_id.as_deref(),
            &headers,
        )?;

        // Converted before anything is applied, so a request the wire accepts
        // but the rules cannot index with is refused here rather than reaching
        // the engine while the game's lock is held.
        let action_alphabet = game.rules.alphabet.clone();
        let seat = request.seat_number;
        let message = match request.action {
            PlayerActionDto::Place { candidate } => GameMessage::Place {
                seat,
                candidate: move_candidate_from_dto(candidate, &game.rules)
                    .map_err(ApiProblem::from)?,
            },
            PlayerActionDto::Pass => GameMessage::Pass { seat },
            PlayerActionDto::Exchange { tiles } => GameMessage::Exchange {
                seat,
                tiles: tiles
                    .into_iter()
                    .map(|tile| tile_from_dto(tile, &action_alphabet))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(ApiProblem::from)?,
            },
            PlayerActionDto::Resign => GameMessage::Resign { seat },
        };
        Ok(Submission::new(GameCommand::sent_by(
            caller_player_id.clone().map(PlayerId),
            message,
        ))
        .without_state())
    })
    .await?;

    // Deliberately released before this: see `run_engine_turns`'s own doc
    // comment for why holding the lock across the whole multi-turn loop would
    // starve the game's other requests.
    run_engine_turns(&state, &game_id).await?;

    // `require_own_seat` has refused a caller with no session, so there is one.
    let caller = caller_player_id.ok_or_else(ApiProblem::internal)?;
    let dto = current_state_for(&state, &game_id, &caller).await?;
    if dto.status == api::GameStatus::Finished {
        tracing::info!(game_id = %dto.id, winner_seat = ?dto.winner_seat, "game finished");
    }
    Ok(Json(dto))
}

/// Not routed through `submit_action`/`PlayerActionDto` — that pipeline
/// enforces turn ownership (`seat_number` must match `current_seat`), and
/// chat must work regardless of whose turn it is, or even after the game
/// has finished. Not gated on game status for the same reason — players can
/// still chat during the week between a game finishing and its auto-expiry.
pub(crate) async fn post_chat_message(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<PostChatMessageRequest>,
) -> Result<Json<api::GameStateDto>, ApiProblem> {
    let caller_player_id = require_session(&state, &headers, "Sign in to chat").await?;

    let accepted = submit(
        &state,
        &game_id,
        Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::ChatPosted { body: request.body },
        ))
        .viewed_by(Some(&caller_player_id)),
    )
    .await?;
    Ok(Json(accepted.answer()?))
}

/// Hides a finished game from the caller's own games list — see
/// `GameMessage::Hide`. Not broadcast over the WebSocket: this
/// is purely a per-viewer concern, so nobody else's view of the game (or
/// even this same player's other logged-in devices, until they next reload
/// their own list) needs to change in response.
pub(crate) async fn remove_game_for_player(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiProblem> {
    let caller_player_id = require_session(
        &state,
        &headers,
        "Sign in to remove this game from your list",
    )
    .await?;

    submit_with(&state, &game_id, |game| {
        // A seat the caller declined or withdrew from holds nobody but still
        // names them, and is theirs to hide (71-03, `Hide`).
        let spent_seat = game
            .seats()
            .iter()
            .find(|seat| {
                seat.is_spent()
                    && seat.player.as_ref().map(|p| p.0.as_str()) == Some(&caller_player_id)
            })
            .map(|seat| seat.id);
        if spent_seat.is_none()
            && resolve_viewer_access(game, Some(&caller_player_id)) == ViewerAccess::Rejected
        {
            return Err(ApiProblem::new(
                Reason::NotInGame,
                "You are not part of this game",
            ));
        }

        // The caller's own seat carries the hide, checked first as
        // `resolve_viewer_access` prefers a seat to the creator; only a creator
        // who holds none hides on the game.
        let seat = game
            .seats()
            .iter()
            .find(|seat| seat.holder() == Some(caller_player_id.as_str()))
            .map(|seat| seat.id)
            .or(spent_seat);
        if seat.is_none() && game.creator_player_id.as_deref() != Some(caller_player_id.as_str()) {
            return Err(ApiProblem::new(
                Reason::NotParticipant,
                "You are not a participant in this game",
            ));
        }
        Ok(Submission::new(GameCommand::sent_by(
            Some(PlayerId(caller_player_id.clone())),
            GameMessage::Hide { seat },
        ))
        .without_state())
    })
    .await?;

    Ok(Json(serde_json::json!({"status": "removed"})))
}

pub(crate) async fn preview_move(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<PreviewMoveRequest>,
) -> Result<Json<api::PreviewMoveResponse>, ApiProblem> {
    let caller_player_id = authenticated_player_id(&state, &headers).await;
    expire_overdue_turn(&state, &game_id).await;
    // A read guard: a preview changes nothing.
    let game = state
        .read_saved_game(&game_id)
        .await?
        .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;

    // Previewing a seat you don't own would otherwise let a caller probe
    // an opponent's exact rack contents by repeatedly guessing candidate
    // placements and reading back legality/score.
    require_own_seat(
        &game,
        request.seat_number,
        caller_player_id.as_deref(),
        &headers,
    )?;

    if game.status != api::GameStatus::Active {
        return Ok(Json(api::PreviewMoveResponse {
            is_legal: false,
            headline: "Game is not active".to_string(),
            detail: String::new(),
            score: None,
        }));
    }

    let rack = game
        .seats()
        .get(request.seat_number as usize)
        .map(|seat| seat.rack())
        .unwrap_or_default();

    let candidate =
        move_candidate_from_dto(request.candidate, &game.rules).map_err(ApiProblem::from)?;
    let engine = rules_shared::RulesEngine {
        rules: &game.rules,
        dictionary: rules_shared::dictionary_by_name(&game.rules.language)
            .expect("game rules should reference a known dictionary"),
    };

    let response = match engine.validate_game_move(game.state(), Some(&rack), &candidate) {
        Ok(validated) => api::PreviewMoveResponse {
            is_legal: true,
            headline: format!(
                "{} for {} points",
                validated.preview.main_word, validated.score.total
            ),
            detail: if validated.preview.cross_words.is_empty() {
                String::new()
            } else {
                format!(
                    "Cross words: {}",
                    validated
                        .preview
                        .cross_words
                        .iter()
                        .map(|w| w.word.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
            score: Some(validated.score.total),
        },
        Err(error) => api::PreviewMoveResponse {
            is_legal: false,
            headline: format_move_error(&error),
            detail: String::new(),
            score: None,
        },
    };

    Ok(Json(response))
}

/// How long an engine gets to choose an action before the seat auto-passes.
/// Hobby-project default; not yet configurable per engine or per game.
pub(crate) const ENGINE_TURN_TIMEOUT: Duration = Duration::from_secs(5);

/// Safety ceiling on engine turns run per trigger (a `/start` or `/actions`
/// call). This isn't meant to be hit in practice: `run_engine_turn`
/// already stops as soon as the current seat isn't an engine, and a real
/// game is bounded by its tile bag (well under 200 turns even worst-case).
/// It exists only to keep a future buggy engine from hanging a request
/// forever in an all-engine game, where there's no human seat to naturally
/// break the loop.
pub(crate) const MAX_ENGINE_TURNS_PER_TRIGGER: usize = 400;

/// Paced gap between broadcasting one engine turn and computing the next.
/// A greedy move search on a 15x15 board is fast enough (single-digit
/// milliseconds) that an all-engine game would otherwise finish before a
/// freshly-opened WebSocket even completes its handshake, let alone before
/// the client can render each state — so *some* artificial pacing is
/// required for the moves to be visible at all, not just theoretically
/// broadcast. Short enough that a full engine-vs-engine game (well under
/// `MAX_ENGINE_TURNS_PER_TRIGGER`) still finishes in a few seconds.
pub(crate) const ENGINE_TURN_BROADCAST_DELAY: Duration = Duration::from_millis(120);

/// One engine turn, if an engine is on turn: the change the Game service
/// accepted, or `None` where nothing was played (no engine on turn, the game
/// gone, or the position moved on while the engine searched).
///
/// **The order is the permit, then the map, then the game, and no game's lock
/// is held while the search waits or runs** (71-03, *How the version uses
/// Tokio*; 71-06). The turn is read under a read guard that is dropped; the
/// permit of `engine_limit` is awaited with nothing held, so a game queued for
/// it blocks nobody's reads, listings or sweeps; the search runs on the
/// blocking pool from a copy of the position; and only then is the choice
/// submitted like any other change, the engine's seat and turn checked again
/// under the game's lock. A choice for a position that moved on is dropped, and
/// its permit was released when the search returned.
pub(crate) async fn run_engine_turn(
    state: &AppState,
    game_id: &str,
    engine_timeout: Duration,
) -> Result<Option<Accepted>, ApiProblem> {
    let job = {
        let Some(game) = state.read_saved_game(game_id).await? else {
            // Game vanished from under us (e.g. deleted concurrently).
            return Ok(None);
        };
        match game.engine_job(&state.engines).map_err(ApiProblem::from)? {
            Some(job) => job,
            None => return Ok(None),
        }
    };
    let permit = state
        .engine_limit
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| {
            ApiProblem::from(Refusal::defect(
                Reason::EngineFailed,
                "the engine limit has been closed",
            ))
        })?;
    let outcome = search_engine(&job, permit, engine_timeout)
        .await
        .map_err(ApiProblem::from)?;

    submit_if(state, game_id, |game| {
        if game.engine_on_turn() != Some((job.seat, job.turn)) {
            return Ok(None);
        }
        let (command, compute_us) = game.engine_command(&job, outcome);
        Ok(Some(
            Submission::new(command)
                .measured(compute_us)
                .without_state(),
        ))
    })
    .await
    .map_err(ApiProblem::from)
}

/// Plays every engine turn the game is waiting on, one at a time, each its own
/// change: saved, logged and published by the Game service before the next is
/// searched, so a client watching sees every move as it is made and an
/// all-engine game does not run start to finish in one announcement.
///
/// The game's lock is taken fresh each turn, rather than held for the loop:
/// holding it continuously starved every other request needing the game for the
/// entire multi-turn duration (a WebSocket connection's own read among them). A
/// turn is single-digit milliseconds against the pacing gap below, so releasing
/// the lock between turns leaves plenty of room for a pending reader to get in.
/// Other games' requests never wait on it: the lock is the game's own.
pub(crate) async fn run_engine_turns(state: &AppState, game_id: &str) -> Result<(), ApiProblem> {
    for _ in 0..MAX_ENGINE_TURNS_PER_TRIGGER {
        let Some(turn) = run_engine_turn(state, game_id, ENGINE_TURN_TIMEOUT).await? else {
            // Nothing was played. If the position moved on while the engine
            // searched, its answer was dropped, and whoever is on turn now
            // may be an engine too: read again and go on. Where no engine is
            // on turn, or the game is gone, the loop is over.
            let engine_on_turn = state
                .read_saved_game(game_id)
                .await
                .is_ok_and(|game| game.is_some_and(|game| game.engine_on_turn().is_some()));
            if engine_on_turn {
                continue;
            }
            break;
        };
        if turn.applied.finished.is_some() {
            break;
        }
        tokio::time::sleep(ENGINE_TURN_BROADCAST_DELAY).await;
    }
    Ok(())
}
