use super::*;

/// Whether `caller_player_id` may perform a game-*management* action —
/// start, reorder, add/remove/invite a seat, force-resign. The creator is
/// the game's manager; everyone else (including a seated participant) is
/// not. A game persisted before `creator_player_id` existed (`None`) falls
/// back to the old, more permissive rule instead of becoming permanently
/// unmanageable: any claimed-seat owner, or (for an all-engine game, which
/// has no claimed seats at all) any signed-in caller.
pub(crate) fn caller_may_manage_game(game: &GameSession, caller_player_id: Option<&str>) -> bool {
    match game.creator_player_id.as_deref() {
        Some(creator_id) => caller_player_id == Some(creator_id),
        None => {
            let claimed_owners: Vec<&str> = game
                .participants()
                .iter()
                .filter_map(|participant| participant.player_id.as_deref())
                .collect();
            claimed_owners.is_empty()
                || caller_player_id.is_some_and(|id| claimed_owners.contains(&id))
        }
    }
}

/// `game.to_dto()`, plus each unclaimed seat's `invitation_status` filled
/// in — but only when the game is `Waiting`, the only status where an
/// unclaimed seat (and thus a meaningful status for it) can exist at all;
/// skipping the extra `game_invitations` fetch otherwise isn't a shortcut,
/// it's simply unnecessary work (see `attach_invitation_status`'s own doc
/// comment). Use this instead of a bare `game.to_dto()` in any handler
/// where a caller might reasonably want to see seat status: viewing a
/// game, creating one, or any of the seat-management endpoints.
pub(crate) async fn game_dto_with_invitation_status(
    state: &AppState,
    game: &GameSession,
) -> Result<api::GameStateDto, ApiProblem> {
    let mut dto = game.to_dto();
    if dto.status == api::GameStatus::Waiting {
        let invitations = persistence::get_invitations_for_game(&state.db, &game.id)
            .await
            .map_err(ApiProblem::from_sqlx)?;
        attach_invitation_status(&mut dto.participants, &invitations);
    }
    Ok(dto)
}

/// The raw bearer token from an `Authorization: Bearer <token>` header, if
/// present and well-formed. Shared by `authenticated_player_id` and the
/// logout handler.
pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// Resolves the `Authorization: Bearer <token>` header (if present and
/// valid) to a player id. Returns `None` rather than an error for any
/// missing/malformed/unknown/expired/idle token — callers decide whether an
/// absent identity is acceptable for the action they're guarding.
pub(crate) async fn authenticated_player_id(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<String> {
    player_id_for_token(state, bearer_token(headers)?).await
}

/// **The sign-in check every route that needs a session makes**, answering 401
/// either way and saying which: `SignInRequired` for a caller who sent no
/// token, `SessionExpired` for one whose token names no session (unknown,
/// expired or idle). 401 is only ever "no valid credential"; a refusal by a
/// rule is 403.
pub(crate) async fn require_session(
    state: &AppState,
    headers: &HeaderMap,
    sign_in_message: &str,
) -> Result<String, ApiProblem> {
    authenticated_player_id(state, headers)
        .await
        .ok_or_else(|| no_session(headers, sign_in_message))
}

/// The 401 for a caller with no session, for the handlers that resolve the
/// session themselves because a caller with none may be acceptable.
pub(crate) fn no_session(headers: &HeaderMap, sign_in_message: &str) -> ApiProblem {
    if bearer_token(headers).is_some() {
        ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
    } else {
        ApiProblem::new(Reason::SignInRequired, sign_in_message)
    }
}

/// Resolves a session token to a player id, enforcing both session limits
/// and keeping the session's — and the player's — `last_seen_at` fresh.
/// Shared by
/// `authenticated_player_id` (header token, every REST call), `game_events`
/// (query-parameter token — the browser `WebSocket` handshake can't set
/// custom headers), and `validate_session` (client startup).
///
/// A token is rejected (`None`) if the session is missing, past its
/// absolute `expires_at`, or idle beyond `SESSION_IDLE_WINDOW_SECS` (dormant
/// == logged out). When it's still valid, `last_seen_at` is bumped — but
/// only if it's staler than `LAST_SEEN_BUMP_THROTTLE_SECS`, so an active
/// session doesn't write to the DB on every request.
pub(crate) async fn player_id_for_token(state: &AppState, token: &str) -> Option<String> {
    let token_hash = hash_token(token);
    let session = persistence::get_session_by_token_hash(&state.db, &token_hash)
        .await
        .ok()??;

    let now = now_unix_seconds();

    if let Some(expiry) = session.expires_at
        && now >= expiry
    {
        return None;
    }

    let idle = now.saturating_sub(session.last_seen_at);
    if idle > persistence::SESSION_IDLE_WINDOW_SECS {
        return None;
    }
    if idle > persistence::LAST_SEEN_BUMP_THROTTLE_SECS {
        let _ = persistence::update_session_last_seen(&state.db, &session.id).await;
        // Same throttle, so tracking the player costs no extra write per
        // request — the session bump had already earned this one.
        let _ = persistence::update_player_last_seen(&state.db, &session.player_id).await;
    }

    // Verified, so the rate limiter may key on it from here on — see
    // `throttle::SessionOrAddress`.
    super::throttle::mark_session_verified(&token_hash);
    Some(session.player_id)
}
