use super::*;
use crate::display_name::{DisplayNameRefusal, map_display_name, validate_display_name};

// ========== Authentication Handlers ==========

/// The answer to a name a person may not have: a bot's, or one that looks like
/// it (`persistence::is_bot_display_name`).
fn bot_name_refused() -> ApiProblem {
    ApiProblem::new(
        Reason::DisplayNameTaken,
        "That User ID is reserved for a bot",
    )
}

/// The answer to a mapped name that breaks a rule of
/// [`crate::display_name::validate_display_name`], naming the rule. The limits
/// are read from their settings, never written into a message.
fn display_name_refused(refusal: DisplayNameRefusal) -> ApiProblem {
    use api::settings::{
        DISPLAY_NAME_MAX_CODE_POINTS, DISPLAY_NAME_MAX_GRAPHEMES, DISPLAY_NAME_MIN_GRAPHEMES,
        DISPLAY_NAME_PUNCTUATION,
    };
    match refusal {
        DisplayNameRefusal::Length { graphemes } => {
            let limit = if graphemes < DISPLAY_NAME_MIN_GRAPHEMES {
                DISPLAY_NAME_MIN_GRAPHEMES
            } else {
                DISPLAY_NAME_MAX_GRAPHEMES
            };
            ApiProblem::new(
                Reason::DisplayNameLength,
                format!(
                    "User ID must be {DISPLAY_NAME_MIN_GRAPHEMES} to {DISPLAY_NAME_MAX_GRAPHEMES} characters"
                ),
            )
            .with_violation("display_name", graphemes as u64, limit as u64)
        }
        DisplayNameRefusal::CodePoints { code_points } => ApiProblem::new(
            Reason::DisplayNameLength,
            format!(
                "User ID must be {DISPLAY_NAME_MIN_GRAPHEMES} to {DISPLAY_NAME_MAX_GRAPHEMES} characters, made of at most {DISPLAY_NAME_MAX_CODE_POINTS} Unicode code points"
            ),
        )
        .with_violation(
            "display_name_code_points",
            code_points as u64,
            DISPLAY_NAME_MAX_CODE_POINTS as u64,
        ),
        DisplayNameRefusal::Character(_) => {
            let marks: Vec<String> = DISPLAY_NAME_PUNCTUATION
                .iter()
                .map(char::to_string)
                .collect();
            ApiProblem::new(
                Reason::DisplayNameCharacters,
                format!(
                    "User ID may contain only letters, digits, spaces and these marks: {}",
                    marks.join(" ")
                ),
            )
        }
        DisplayNameRefusal::NoLetterOrDigit => ApiProblem::new(
            Reason::DisplayNameCharacters,
            "User ID must contain at least one letter or digit",
        ),
        DisplayNameRefusal::Reserved => {
            ApiProblem::new(Reason::DisplayNameReserved, "That User ID is reserved")
        }
    }
}

pub(crate) async fn register_player(
    State(state): State<AppState>,
    Json(request): Json<RegisterPlayerRequest>,
) -> Result<Json<PlayerSessionDto>, ApiProblem> {
    let display_name = map_display_name(&request.display_name);
    let display_name = display_name.as_str();
    let email = request.email.trim();
    if request.display_name.trim().is_empty() || email.is_empty() || request.password.is_empty() {
        return Err(ApiProblem::new(
            Reason::RegistrationIncomplete,
            "User ID, email, and password are all required",
        ));
    }

    // A bot's name, or one that looks like it, is one no person can register
    // (71-09): `is_bot_display_name` is the one place the rule is written.
    if persistence::is_bot_display_name(display_name) {
        return Err(bot_name_refused());
    }
    validate_display_name(display_name).map_err(display_name_refused)?;

    if persistence::get_player_by_name(&state.db, display_name)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .is_some()
    {
        return Err(ApiProblem::new(
            Reason::DisplayNameTaken,
            "That User ID is already taken",
        ));
    }

    let password_hash = hash_password_bounded(&state, &request.password).await?;

    let player_id = Uuid::new_v4().to_string();
    // The check above is an optimisation; this constraint is the truth. Two
    // registrations of the same name race across the Argon2 hash, both pass the
    // check, and one of them lands here — #380 R5.
    persistence::create_player(&state.db, &player_id, display_name, email, &password_hash)
        .await
        .map_err(|error| {
            ApiProblem::from_sqlx_or_duplicate(
                error,
                Reason::DisplayNameTaken,
                "That User ID is already taken",
            )
        })?;

    let session_token = Uuid::new_v4().to_string();
    let expires_at = session_expiry();
    persistence::create_session(
        &state.db,
        &Uuid::new_v4().to_string(),
        &player_id,
        &hash_token(&session_token),
        request.stay_logged_in,
        expires_at,
    )
    .await
    .map_err(ApiProblem::from_sqlx)?;

    // `display_name` is deliberately absent (#174): the id identifies the
    // account, and `scripts/admin.sh` resolves it to a person on the rare
    // occasion somebody needs to know who it was.
    tracing::info!(player_id, "player registered");

    crate::email::send_welcome(
        &state.email,
        email,
        &player_id,
        display_name,
        &state.public_base_url,
    )
    .await;

    Ok(Json(PlayerSessionDto {
        player_id,
        session_token,
        display_name: display_name.to_string(),
        email: email.to_string(),
    }))
}

pub(crate) async fn login_player(
    State(state): State<AppState>,
    Json(request): Json<LoginPlayerRequest>,
) -> Result<Json<PlayerSessionDto>, ApiProblem> {
    // The same error is returned whether the name doesn't exist or the
    // password is wrong, so a caller can't use this endpoint to discover
    // which display names are registered. Logging the attempted name
    // server-side (never the password) doesn't weaken that — it's only
    // visible to whoever can already read the server's own logs, and gives
    // an audit trail for spotting repeated failed attempts.
    let display_name = request.display_name.clone();
    let mismatch = |reason: &'static str| {
        // Neither the name nor an id: a rejected login may not correspond to
        // an account at all, so there is nothing here that identifies anybody.
        // `reason` is what makes the line useful.
        tracing::warn!(reason, "login rejected");
        // **"User ID", not "name"** — the form asks for a User ID (D48), and an
        // error a player reads is UI text. This was the fifth player-facing
        // message and the one this project first missed, because it says "name"
        // rather than "display name" and so matched no search for the old
        // wording. Found by the owner reading the login form on preview.
        //
        // The vagueness is untouched and must stay: the same error is returned
        // whether the account is unknown or the password is wrong, and this
        // wording is equally silent about which half failed.
        ApiProblem::new(Reason::SignInFailed, "Incorrect User ID or password")
    };

    let player = persistence::get_player_by_name(&state.db, &display_name)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    // An unknown name must cost what a known one costs.
    //
    // `verify_password` only ran once a player had been found, so a name that
    // does not exist returned before any hashing — measurably sooner. Against
    // the rehearsal host that was ~95ms against ~142ms, separating cleanly in
    // five samples over the internet. Anyone could ask whether a name is
    // registered, and enumerate the user list by guessing.
    //
    // So the miss verifies the supplied password against a fixed, valid hash
    // and throws the answer away. A real Argon2 verify, not a sleep and not a
    // hash of a constant: it has to do the same work, through the same
    // semaphore, or the two paths diverge again under load — which is when
    // somebody is measuring.
    let Some(player) = player else {
        let _ = verify_password_bounded(&state, &request.password, DECOY_PASSWORD_HASH).await?;
        return Err(mismatch("unknown display name"));
    };

    // A bot's account has no password, so none signs in to it. It costs what a
    // person's does (the decoy hash), and is answered as a wrong password is.
    let verified = verify_password_bounded(
        &state,
        &request.password,
        player.password_hash().unwrap_or(DECOY_PASSWORD_HASH),
    )
    .await?;
    if player.is_bot() {
        return Err(mismatch("a bot's account"));
    }
    if !verified {
        return Err(mismatch("wrong password"));
    }

    tracing::info!(player_id = %player.id, "player logged in");

    let session_token = Uuid::new_v4().to_string();
    let expires_at = session_expiry();
    persistence::create_session(
        &state.db,
        &Uuid::new_v4().to_string(),
        &player.id,
        &hash_token(&session_token),
        request.stay_logged_in,
        expires_at,
    )
    .await
    .map_err(ApiProblem::from_sqlx)?;

    let email = player.email().unwrap_or_default().to_string();
    Ok(Json(PlayerSessionDto {
        player_id: player.id,
        session_token,
        email,
        display_name: player.display_name,
    }))
}

pub(crate) async fn validate_session(
    State(state): State<AppState>,
    Json(request): Json<ValidateSessionRequest>,
) -> Result<Json<PlayerDto>, ApiProblem> {
    // Routed through the shared token check so startup validation enforces
    // the same absolute + idle limits (and refreshes `last_seen_at`) as
    // every other authenticated request — otherwise a dormant or expired
    // session would still validate here until the lazy sweep removed it.
    let player_id = player_id_for_token(&state, &request.session_token)
        .await
        .ok_or_else(|| {
            ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
        })?;

    let player = persistence::get_player_by_id(&state.db, &player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| {
            ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
        })?;

    let email = player.email().unwrap_or_default().to_string();
    Ok(Json(PlayerDto {
        id: player.id,
        email,
        display_name: player.display_name,
        created_at: player.created_at,
        last_seen_at: player.last_seen_at,
    }))
}

/// Explicit log-out: deletes the session behind the presented bearer token,
/// invalidating it immediately — the precise signal, versus idle expiry's
/// eventual guess. Always `204`: an unknown or already-gone token is a
/// no-op, so a client tearing down its own state never has to care whether
/// the row was still there.
pub(crate) async fn logout(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    if let Some(token) = bearer_token(&headers) {
        let token_hash = hash_token(token);
        let _ = persistence::delete_session_by_token_hash(&state.db, &token_hash).await;
        super::throttle::forget_session(&token_hash);
    }
    StatusCode::NO_CONTENT
}

#[derive(serde::Deserialize)]
pub(crate) struct SearchPlayersQuery {
    q: String,
}

/// "Invite by name" autocomplete — display names aren't sensitive (already
/// shown throughout every game's participant list), so this is only
/// gated on being signed in at all, not on any relationship to a specific
/// game or invitee.
pub(crate) async fn search_players(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SearchPlayersQuery>,
) -> Result<Json<Vec<String>>, ApiProblem> {
    require_session(&state, &headers, "Sign in to search players").await?;

    let prefix = map_display_name(&query.q);
    if prefix.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let names = persistence::search_players_by_name_prefix(&state.db, &prefix, 8)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    Ok(Json(names))
}

pub(crate) async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ChangePasswordRequest>,
) -> Result<StatusCode, ApiProblem> {
    let player_id = require_session(&state, &headers, "Sign in to change your password").await?;

    if request.new_password.is_empty() {
        return Err(ApiProblem::new(
            Reason::NewPasswordRequired,
            "A new password is required",
        ));
    }

    let player = persistence::get_player_by_id(&state.db, &player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| {
            ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
        })?;

    // Requiring the current password (rather than trusting the session
    // token alone) matters specifically for "remember me" sessions, which
    // can sit valid on a device for a long time — proving you still know
    // the password is what makes this a deliberate account action rather
    // than something a stolen token alone can do.
    if !verify_password_bounded(
        &state,
        &request.current_password,
        player.password_hash().unwrap_or(DECOY_PASSWORD_HASH),
    )
    .await?
        || player.is_bot()
    {
        tracing::warn!(
            player_id,
            "password change rejected: wrong current password"
        );
        return Err(ApiProblem::new(
            Reason::CurrentPasswordWrong,
            "Current password is incorrect",
        ));
    }

    let new_hash = hash_password_bounded(&state, &request.new_password).await?;
    persistence::update_player_password(&state.db, &player_id, &new_hash)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    // Signs the caller's own session out along with every other one — the
    // client is expected to send them back to the login screen. This is
    // deliberate: changing your password should mean starting fresh, not
    // silently keeping whatever session made the request.
    persistence::invalidate_sessions_for_player(&state.db, &player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(player_id, "password changed; all sessions invalidated");

    Ok(StatusCode::NO_CONTENT)
}

/// Updates display name and/or email — see `api::UpdatePlayerDetailsRequest`'s
/// doc comment for why this doesn't require the current password the way
/// `change_password` does, and doesn't invalidate other sessions either.
pub(crate) async fn update_player_details(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<api::UpdatePlayerDetailsRequest>,
) -> Result<Json<api::PlayerDto>, ApiProblem> {
    let player_id = require_session(&state, &headers, "Sign in to update your details").await?;

    // `Some("")` (field present but blank) is a validation error; `None`
    // (field omitted) just means "leave this one alone" — trim first so a
    // whitespace-only value is treated the same as blank.
    if request
        .display_name
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(ApiProblem::new(
            Reason::DisplayNameBlank,
            "User ID cannot be blank",
        ));
    }
    if request
        .email
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(ApiProblem::new(Reason::EmailBlank, "Email cannot be blank"));
    }
    // The account as it is now: a name sent back exactly as stored (the form
    // always sends the current name with a changed email) is not a rename, so a
    // name set before the rules, which may break them, never blocks an email
    // change. Only a name that differs is mapped and held to the rules.
    let stored = persistence::get_player_by_id(&state.db, &player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;
    let renamed_from = stored.map(|player| player.display_name);
    let display_name = request
        .display_name
        .as_deref()
        .filter(|sent| Some(*sent) != renamed_from.as_deref())
        .map(map_display_name);
    let display_name = display_name.as_deref();
    let email = request.email.as_deref().map(str::trim);
    if request.display_name.is_none() && email.is_none() {
        return Err(ApiProblem::new(
            Reason::NothingToUpdate,
            "Nothing to update",
        ));
    }

    // A rename is refused a bot's name as registration is.
    if display_name.is_some_and(persistence::is_bot_display_name) {
        return Err(bot_name_refused());
    }
    if let Some(display_name) = display_name {
        validate_display_name(display_name).map_err(display_name_refused)?;
    }

    // Same uniqueness rule as registration — email deliberately isn't
    // checked here, matching how duplicate emails are already allowed at
    // registration (see `register_player`).
    if let Some(display_name) = display_name
        && let Some(existing) = persistence::get_player_by_name(&state.db, display_name)
            .await
            .map_err(ApiProblem::from_sqlx)?
        && existing.id != player_id
    {
        return Err(ApiProblem::new(
            Reason::DisplayNameTaken,
            "That User ID is already taken",
        ));
    }

    // Same race as registration — #380 R5.
    persistence::update_player_details(&state.db, &player_id, display_name, email)
        .await
        .map_err(|error| {
            ApiProblem::from_sqlx_or_duplicate(
                error,
                Reason::DisplayNameTaken,
                "That User ID is already taken",
            )
        })?;

    let player = persistence::get_player_by_id(&state.db, &player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?
        .ok_or_else(|| {
            ApiProblem::new(Reason::SessionExpired, "Session is invalid or has expired")
        })?;

    tracing::info!(player_id, "player details updated");

    // Every game that names the player tells its watchers the new name.
    if display_name.is_some() && renamed_from.as_deref() != Some(player.display_name.as_str()) {
        game_service::tell_games_of_rename(&state, &player_id).await;
    }

    let email = player.email().unwrap_or_default().to_string();
    Ok(Json(api::PlayerDto {
        id: player.id,
        email,
        display_name: player.display_name,
        created_at: player.created_at,
        last_seen_at: player.last_seen_at,
    }))
}

/// "Forgot password" step 1: request a reset link by email.
///
/// Always returns `204` whether or not the email is registered — same
/// non-enumeration principle `login_player` already uses for its shared
/// error message, just with a shared *success* instead, since this endpoint
/// has no legitimate reason to distinguish the two outcomes to the caller.
///
/// The reset link only ever appears in a log line if `state.email` has no
/// provider configured (see `EmailConfig`'s doc comment) — with Resend
/// wired up, `crate::email::send_password_reset` delivers it and does not
/// log the link itself, so a live reset link never sits in server logs.
pub(crate) async fn request_password_reset(
    State(state): State<AppState>,
    Json(request): Json<RequestPasswordResetRequest>,
) -> Result<StatusCode, ApiProblem> {
    let email = request.email.trim().to_string();
    if email.is_empty() {
        return Err(ApiProblem::new(
            Reason::EmailRequired,
            "An email address is required",
        ));
    }

    if let Some(player) = persistence::get_player_by_email(&state.db, &email)
        .await
        .map_err(ApiProblem::from_sqlx)?
    {
        persistence::invalidate_password_reset_tokens_for_player(&state.db, &player.id)
            .await
            .map_err(ApiProblem::from_sqlx)?;

        let token = Uuid::new_v4().to_string();
        let expires_at = now_unix_seconds() + PASSWORD_RESET_TOKEN_TTL_SECS;
        persistence::create_password_reset_token(
            &state.db,
            &Uuid::new_v4().to_string(),
            &player.id,
            &hash_token(&token),
            expires_at,
        )
        .await
        .map_err(ApiProblem::from_sqlx)?;

        let reset_url = format!("{}/reset-password?token={}", state.public_base_url, token);
        tracing::info!(player_id = %player.id, "password reset requested");
        crate::email::send_password_reset(&state.email, &email, &player.id, &reset_url).await;
    } else {
        // The address itself is not recorded — an address typed into a reset
        // form is personal data belonging to somebody who may not even be a
        // player here. The event is the whole signal: a run of these means
        // somebody is probing, and that is visible from the count.
        tracing::info!("password reset requested for unknown email");
    }

    Ok(StatusCode::NO_CONTENT)
}

/// "Forgot password" step 2: consume the token from the emailed link.
///
/// Deliberately doesn't distinguish "token doesn't exist" from "token
/// already consumed" from "token expired" in the *response* (all three are
/// the same generic `bad_request` a stale/reused browser tab would hit
/// legitimately) but does distinguish them in the log line, for anyone
/// debugging a specific report of the flow not working.
pub(crate) async fn reset_password(
    State(state): State<AppState>,
    Json(request): Json<ResetPasswordRequest>,
) -> Result<StatusCode, ApiProblem> {
    if request.new_password.is_empty() {
        return Err(ApiProblem::new(
            Reason::NewPasswordRequired,
            "A new password is required",
        ));
    }

    let invalid = || {
        ApiProblem::new(
            Reason::ResetLinkInvalid,
            "This reset link is invalid or has expired",
        )
    };

    let record =
        persistence::get_password_reset_token_by_hash(&state.db, &hash_token(&request.token))
            .await
            .map_err(ApiProblem::from_sqlx)?
            .ok_or_else(|| {
                tracing::warn!("password reset rejected: unknown token");
                invalid()
            })?;

    if record.consumed_at.is_some() {
        tracing::warn!(player_id = %record.player_id, "password reset rejected: token already used");
        return Err(invalid());
    }

    let expiry = record.expires_at;
    let now = now_unix_seconds();
    if now > expiry {
        tracing::warn!(player_id = %record.player_id, "password reset rejected: token expired");
        return Err(invalid());
    }

    let new_hash = hash_password_bounded(&state, &request.new_password).await?;
    persistence::update_player_password(&state.db, &record.player_id, &new_hash)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    persistence::consume_password_reset_token(&state.db, &record.id)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    // Same reasoning as change_password: a password reset should mean
    // starting fresh, not silently keeping whatever session (if any)
    // happened to still be around on some other device.
    persistence::invalidate_sessions_for_player(&state.db, &record.player_id)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    tracing::info!(player_id = %record.player_id, "password reset via emailed token; all sessions invalidated");

    Ok(StatusCode::NO_CONTENT)
}

/// How long a caller waits for a hashing permit before being turned away.
///
/// A *concurrency* limit is transient in a way a *rate* limit is not — a
/// permit frees in about the time one hash takes — so a brief wait converts
/// a spurious rejection into a slightly slow success. It must stay well
/// under the reverse proxy's response-header timeout, or the caller gets a
/// 502 and the work was wasted.
const HASH_PERMIT_WAIT: Duration = Duration::from_millis(250);

/// A real Argon2 hash, used only to give a login for an unknown name the same
/// cost as one for a known name. It is the hash of a passphrase nobody holds,
/// and nothing is ever authenticated against it — the verify's answer is
/// discarded.
///
/// Generated with the same `Argon2::default()` parameters everything else uses,
/// so the work matches. If those parameters ever change, this must be
/// regenerated or the timings drift apart again, quietly.
pub(crate) const DECOY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$4iJ/BoOdBBOFmrKsOaJh0w$3HaBU8KERFkyXq8mWln6r82+JaDedascMapYeXmkTXk";

/// Run one Argon2 operation under the hashing semaphore, on the blocking
/// pool.
///
/// Two things happen here and neither works without the other.
///
/// `spawn_blocking` moves the computation off the async worker threads.
/// Tokio only switches tasks at an `.await`, and Argon2 awaits nothing, so
/// hashing directly in a handler occupies a worker for its whole duration —
/// with one worker per CPU and two CPUs, two simultaneous logins left no
/// thread to poll anything at all, including games in progress.
///
/// The semaphore then bounds how many run at once. `spawn_blocking` alone
/// would have made things worse: tokio's blocking pool defaults to 512
/// threads, so an unbounded move there trades "two requests stall the
/// runtime" for "hundreds of concurrent hashes exhaust memory".
async fn with_hash_permit<F, T>(state: &AppState, work: F) -> Result<T, ApiProblem>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permit = tokio::time::timeout(
        HASH_PERMIT_WAIT,
        Arc::clone(&state.hash_limit).acquire_owned(),
    )
    .await
    // Jittered, not a flat 1. This refusal fires precisely when several callers
    // are hashing at once — that is the condition, not a coincidence — so the
    // callers refused are simultaneous by definition. Telling them all the same
    // number sends them back together, into a pool that is still full.
    //
    // Rounding does not apply here as it does to the limiter: there is no true
    // remaining wait being truncated. `HASH_PERMIT_WAIT` is what the caller
    // actually waited, and a second is a reasonable floor for "try again".
    // Only the synchronisation needed fixing.
    .map_err(|_| {
        ApiProblem::new(
            Reason::ServiceBusy,
            "The server is busy — please try again.",
        )
        .with_retry_after(super::throttle::retry_after(0))
    })?
    .map_err(|error| {
        tracing::error!(%error, request_id = current_request_id(), "hashing capacity unavailable");
        ApiProblem::internal()
    })?;

    tokio::task::spawn_blocking(move || {
        // Held for the duration of the work, released when this closure ends.
        let _permit = permit;
        work()
    })
    .await
    .map_err(|error| {
        tracing::error!(%error, request_id = current_request_id(), "password hashing failed");
        ApiProblem::internal()
    })
}

/// `hash_password`, bounded. See `with_hash_permit`.
pub(crate) async fn hash_password_bounded(
    state: &AppState,
    password: &str,
) -> Result<String, ApiProblem> {
    let password = password.to_owned();
    with_hash_permit(state, move || hash_password(&password))
        .await?
        .map_err(|error| {
            tracing::error!(%error, request_id = current_request_id(), "password hashing failed");
            ApiProblem::internal()
        })
}

/// `verify_password`, bounded. See `with_hash_permit`.
pub(crate) async fn verify_password_bounded(
    state: &AppState,
    password: &str,
    stored_hash: &str,
) -> Result<bool, ApiProblem> {
    let password = password.to_owned();
    let stored_hash = stored_hash.to_owned();
    with_hash_permit(state, move || verify_password(&password, &stored_hash)).await
}

// ========== Helper Functions ==========

/// Argon2 is deliberately slow, which is exactly right for a human-chosen
/// password (resists brute-force guessing) but wrong for a session token
/// looked up on every request — that uses `hash_token` (sha256) instead,
/// since a UUIDv4 token already has enough entropy that a fast hash is safe.
pub(crate) fn hash_password(password: &str) -> Result<String, String> {
    use argon2::password_hash::{SaltString, rand_core::OsRng};
    use argon2::{Argon2, PasswordHasher};

    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| error.to_string())
}

pub(crate) fn verify_password(password: &str, stored_hash: &str) -> bool {
    use argon2::{Argon2, PasswordHash, PasswordVerifier};

    let Ok(parsed_hash) = PasswordHash::new(stored_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed_hash)
        .is_ok()
}

pub(crate) fn hash_token(token: &str) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// How long a password-reset link stays valid after it's requested. Short
/// enough that a link sitting unread in an inbox for days can't be used,
/// long enough that it isn't a race against actually receiving the email.
pub(crate) const PASSWORD_RESET_TOKEN_TTL_SECS: i64 = 60 * 60;

/// A new session's absolute `expires_at`: `SESSION_MAX_LIFETIME_SECS` out
/// from now, the same for every session. Even a continuously-active session
/// must re-authenticate once it passes this; a dormant one is logged out
/// sooner by the idle window (enforced in `player_id_for_token`). The
/// `stay_logged_in` flag deliberately doesn't enter into it — that's now a
/// purely client-side concern (whether the token survives a browser
/// restart), not a server-side lifetime. Shared by `register_player` and
/// `login_player` so both compute it identically.
pub(crate) fn session_expiry() -> Option<i64> {
    Some(now_unix_seconds() + persistence::SESSION_MAX_LIFETIME_SECS)
}
