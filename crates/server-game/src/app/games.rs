use super::*;
use api::game::{GameRelationship, GameStateDto, GameSummaryDto, SeatDto};

/// **The caller's games** (`GET /games`): the games where a seat names them
/// and is not hidden (a seat they hold, or held at the start, until they hide
/// it), the games they created (until they hide them once over, whatever they
/// did with their own seat), and the games where a seat is `Invited` with them
/// as its addressee. A seat declined or withdrawn, by its player or the
/// creator, is hidden by that change, except the creator's own, so the game
/// leaves that player's list at once (#105).
///
/// Each is the caller's own view of the game, without its board, racks, moves
/// and chat (`GameSummaryDto`), so the list shows what the game does and no
/// more. The seats anybody may take are not here: they are `GET /open-seats`.
pub(crate) async fn list_games(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<GameSummaryDto>>, ApiProblem> {
    // The list is inherently personal — which games show up depends on who's
    // asking — so there's no meaningful "browse everything" mode anymore.
    let caller_player_id = require_session(&state, &headers, "Sign in to see your games").await?;
    let caller = PlayerId(caller_player_id.clone());
    let viewer = Viewer::Account(caller.clone());

    // Turn expiry and move-time reminders run on the scheduler now (#400,
    // `scheduler::spawn_scheduler`), not here. Retention and the daily size
    // measurement stay lazy — deferred by the owner, 2026-09-22, until
    // Capacity Planning's own schedules are ready.
    expire_old_terminal_games(&state).await;
    record_database_size(&state).await;
    if let Err(error) = persistence::delete_expired_sessions(&state.db).await {
        tracing::error!(%error, "failed to delete expired sessions");
    }

    let last_activity = persistence::last_move_by_game(&state.db)
        .await
        .map_err(ApiProblem::from_sqlx)?;

    let mut summaries: Vec<GameSummaryDto> = Vec::new();
    // What each account is called and rated is read once for the whole list.
    let mut lookup = PlayerLookupCache::default();

    // One game's lock at a time, released before the next. A read guard: the
    // listing changes nothing, and waits only for a writer on that game. The
    // game is copied out so that the lock is not held across the name and
    // rating reads.
    for handle in state.game_handles().await {
        let Some(guard) = read_saved_or_skip(&state, handle).await else {
            continue;
        };
        let game = GameSession::clone(&guard);
        drop(guard);

        let Some((relationship, invitation_seat)) = list_relationship(&game, &caller) else {
            continue;
        };

        let players = lookup.of(&state, &game).await;
        let Some(view) = game.view_as(Some(&viewer), &players) else {
            tracing::error!(game_id = %game.id, "a game's variant is unknown to this build");
            continue;
        };
        let dto = game_wire::game_to_dto(&view);
        summaries.push(GameSummaryDto {
            last_activity_at: last_activity.get(&dto.id).copied().unwrap_or(0),
            // The newest message this caller did not send. Their own never
            // counts as unread. `view_as` leaves out the chat of a caller who
            // may not chat here (GAME-12), so there is none to find.
            last_message_received_at: dto
                .messages
                .iter()
                .filter(|message| message.player_id != caller_player_id)
                .map(|message| message.created_at)
                .max(),
            id: dto.id,
            status: dto.status,
            variant: dto.variant,
            current_seat: dto.current_seat,
            seats: dto
                .seats
                .into_iter()
                .map(|seat| SeatDto { rack: None, ..seat })
                .collect(),
            players: dto.players,
            move_time_limit_seconds: dto.move_time_limit_seconds,
            turn_started_at: dto.turn_started_at,
            relationship,
            invitation_seat,
        });
    }

    summaries.sort_by_key(|s| std::cmp::Reverse(s.last_activity_at));

    Ok(Json(summaries))
}

/// Why `game` is in `caller`'s list, and the seat they are invited to, or
/// `None` where it is not (#105; 71-03, *One version, moved in one place*).
///
/// A seat names the caller while they hold it (`Claimed`, `Playing`,
/// `Departed`) and after they said no or walked away (`Declined`,
/// `Withdrawn`); it keeps the game in their list until its `hidden_by_player`
/// is set, which `Hide` does and a decline or withdrawal does at once, so a
/// spent seat is not shown. The game's creator is the exception: whatever
/// happens to their own seat, the game stays in their list until it is over
/// and they hide it, which hides their own seats too.
/// Nothing here reads another account's seats, so no other list moves.
fn list_relationship(
    game: &GameSession,
    caller: &PlayerId,
) -> Option<(GameRelationship, Option<u32>)> {
    let named = game
        .seats()
        .iter()
        .filter(|seat| seat.player.as_ref() == Some(caller) && !seat.is_pending())
        .collect::<Vec<_>>();
    let shown = named.iter().filter(|seat| !seat.hidden_by_player).count();
    let invitation_seat = game.invited_seat_of(&caller.0).map(|seat| seat.id.0);
    let holds_shown = named
        .iter()
        .any(|seat| seat.holder() == Some(caller.0.as_str()) && !seat.hidden_by_player);
    if holds_shown {
        let on_turn = game.status == api::GameStatus::Active
            && named
                .iter()
                .any(|seat| seat.holder().is_some() && seat.number == game.current_seat);
        let relationship = if on_turn {
            GameRelationship::YourTurn
        } else {
            GameRelationship::Participant
        };
        return Some((relationship, invitation_seat));
    }
    if invitation_seat.is_some() {
        return Some((GameRelationship::Invited, invitation_seat));
    }
    // The creator keeps the game until it is over and they hide it
    // (`Hide`, which hides their own seats too): before that, hiding or
    // withdrawing their own seat never takes it off their list.
    if game.creator_player_id.as_deref() == Some(caller.0.as_str()) && !game.removed_by_creator() {
        return Some((GameRelationship::Creator, None));
    }
    (shown > 0).then_some((GameRelationship::Participant, None))
}

/// The bot a seat by name names, where it names one (71-04, *How a seat is
/// filled*), for both routes that name a seat (`POST /games` and a
/// `seat_added` message).
///
/// `None` for an account that is not a bot's: its seat is invited. A bot's
/// account that the server runs from its list is that bot, whose seat is its
/// own at once, as a bot seat added by its name is; a bot's account the list
/// does not name is refused, since nothing would play the seat. A seat by
/// email cannot name a bot, which has no address.
pub(crate) fn bot_named_by_name<'a>(
    state: &'a AppState,
    player: &persistence::PlayerRecord,
    display_name: &str,
) -> Result<Option<&'a ListedBot>, ApiProblem> {
    if !player.is_bot() {
        return Ok(None);
    }
    state
        .bot_list
        .by_account(&player.id)
        .map(Some)
        .ok_or_else(|| {
            ApiProblem::new(
                Reason::BotNotInvitable,
                format!("'{display_name}' is a bot's account, and no bot run here plays it"),
            )
        })
}

/// The name a listed bot's seat shows: its engine's, else the account's.
pub(crate) fn bot_seat_name(state: &AppState, bot: &ListedBot) -> String {
    state.engines.find(&bot.engine_id).map_or_else(
        || bot.display_name.clone(),
        |engine| engine.metadata().name.clone(),
    )
}

pub(crate) async fn create_game(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateGameRequest>,
) -> Result<Json<GameStateDto>, ApiProblem> {
    // Every seat now needs a real accepting/claiming party (the creator
    // themselves, a named invitee, or a stranger who accepts an open
    // invitation) — there's no more "anonymous, open to whoever clicks it"
    // seat, so creating a game requires being signed in.
    let creator_player_id = require_session(&state, &headers, "Sign in to create a game").await?;

    // One is enough to create it, so that a creator with no seat of their own
    // can invite people one at a time. The start is what needs two (GAME-3),
    // and checks for them, here too where the request starts the game.
    if request.seats.is_empty() {
        return Err(ApiProblem::new(
            Reason::TooFewSeats,
            "A new game needs at least one seat",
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
    // A name that is a listed bot's account is that bot's seat (71-04).
    let mut named_bots: HashMap<u8, ListedBot> = HashMap::new();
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
            if let Some(bot) = bot_named_by_name(&state, &player, display_name)? {
                named_bots.insert(seat_number as u8, bot.clone());
            }
            named_invitees.insert(seat_number as u8, player);
        }
    }

    // Every engine seat is held by the account of a bot the server runs
    // (71-06b), found before anything is created so that a seat asking for a bot
    // nobody runs fails cleanly too. The seat names the bot by its account's id, its key or its
    // engine's id; a seat that names none gets the first bot listed.
    let mut listed_bots: HashMap<u8, ListedBot> = HashMap::new();
    for (seat_number, seat) in request.seats.iter().enumerate() {
        if seat.kind != api::SeatKind::Engine {
            continue;
        }
        let bot = match seat.engine_id.as_deref() {
            Some(name) => state.bot_list.find_for_seat(name),
            None => state.bot_list.bots().first(),
        }
        .ok_or_else(|| {
            ApiProblem::new(
                Reason::PlayerNotFound,
                match seat.engine_id.as_deref() {
                    Some(name) => format!("No bot named '{name}' is run here"),
                    None => "No bot is run here".to_string(),
                },
            )
        })?;
        listed_bots.insert(seat_number as u8, bot.clone());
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
            // An engine seat is held by its bot's account, which is what it is
            // rated as.
            match (seat.kind, seat.claim) {
                (api::SeatKind::Engine, _) => {
                    let bot = listed_bots
                        .get(&(seat_number as u8))
                        .expect("every engine seat was resolved above");
                    Seat::claimed(
                        Some(bot.account.clone()),
                        display_name,
                        api::SeatKind::Engine,
                        Some(bot.engine_id.clone()),
                    )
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
                (api::SeatKind::Human, Some(api::SeatClaim::Named { .. }))
                    if named_bots.contains_key(&(seat_number as u8)) =>
                {
                    let bot = &named_bots[&(seat_number as u8)];
                    Seat::claimed(
                        Some(bot.account.clone()),
                        bot_seat_name(&state, bot),
                        api::SeatKind::Engine,
                        Some(bot.engine_id.clone()),
                    )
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

    // Saved with `Created` as the first row of its log, and held from that
    // moment: a rename sent while the emails below go out reaches it. Were the
    // view or an email to fail from here, the game stays held, as it stays
    // stored. The work is a task of its own, because a request is dropped where
    // its caller goes away (a page reloaded), and one dropped just after the
    // save would leave a stored game that is not held, whose bots do not play.
    let game_id = game.id.clone();
    let seats = game.seats().to_vec();
    let creating = {
        let (state, creator_player_id) = (state.clone(), creator_player_id.clone());
        async move {
            let handle =
                game_service::create(&state, game, &creator_player_id, request.start).await?;

            // Every invited seat's invitation goes out with the game (71-04,
            // *Adding an invited seat sends its invitation*): a row under the ID
            // the seat was added with, and an email where there is somebody to
            // tell. The game is saved, so a failure to send is logged and the
            // game is still answered.
            for seat in seats.iter().filter(|seat| seat.is_pending()) {
                send_invitation_of_saved_seat(&state, &game_id, seat, &creator_player_id).await;
            }

            tracing::info!(
                game_id = %game_id,
                creator_player_id = %creator_player_id,
                seats = seats.len(),
                move_time_limit_seconds,
                "game created"
            );
            Ok::<_, SubmitError>(handle)
        }
    };
    let handle = tokio::spawn(creating).await.map_err(|error| {
        tracing::error!(%error, "creating a game panicked");
        ApiProblem::internal()
    })??;

    // The game as it stands now, which is the saved game or a later version of
    // it if a change (a rename) came in meanwhile. Like every reader it is read
    // through the saved-read path (docs/4.2.4), on the handle `create` returned:
    // a game deleted in the meantime answers 404, and one left unsaved that
    // cannot be reloaded answers 503. The copy is taken and the guard dropped
    // before the names and ratings are read.
    let game = {
        let guard = game_service::read_saved(&state, handle)
            .await?
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
        GameSession::clone(&guard)
    };
    let dto = state_dto_for(&state, &game, &Viewer::Account(PlayerId(creator_player_id))).await?;
    Ok(Json(dto))
}

/// The game as the caller may see it (`GET /games/{game_id}`): `view_for` the
/// caller, converted to the wire's DTO.
pub(crate) async fn get_game(
    Path(game_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<GameStateDto>, ApiProblem> {
    let caller_player_id = authenticated_player_id(&state, &headers).await;

    expire_overdue_turn(&state, &game_id).await;

    // A read guard: this route changes nothing. The game is copied out, so that
    // the lock is not held while the names and ratings are read.
    let game = {
        let game = state
            .read_saved_game(&game_id)
            .await?
            .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
        if resolve_viewer_access(&game, caller_player_id.as_deref()) == ViewerAccess::Rejected {
            // 401 only when there is nobody to be. A signed-in caller who is not in
            // this game is *authenticated and not allowed*, which is 403 — see
            // docs/4.3's status table. Answering 401 told the client its session
            // was invalid, and a client that acts on that logs the caller out for
            // opening somebody else's game. Every new player meets this, because
            // the open seats include games they may not view.
            return Err(match caller_player_id {
                None => no_session(&headers, "Sign in to view this game"),
                Some(_) => ApiProblem::new(Reason::NotInGame, "You are not part of this game"),
            });
        }
        GameSession::clone(&game)
    };
    // Access is resolved from an account, so there is one.
    let caller = caller_player_id.ok_or_else(ApiProblem::internal)?;
    Ok(Json(
        state_dto_for(&state, &game, &Viewer::Account(PlayerId(caller))).await?,
    ))
}

/// The game as `viewer` may see it, in the wire's DTO: what the names and
/// ratings are is looked up now, and `view_as` leaves out what the viewer may
/// not see.
pub(crate) async fn state_dto_for(
    state: &AppState,
    game: &GameSession,
    viewer: &Viewer,
) -> Result<GameStateDto, ApiProblem> {
    let players = lookup_players(state, game).await;
    let view = game.view_as(Some(viewer), &players).ok_or_else(|| {
        tracing::error!(game_id = %game.id, "a game's variant is unknown to this build");
        ApiProblem::internal()
    })?;
    Ok(game_wire::game_to_dto(&view))
}

/// The one rule for acting as a seat, shared by the messages route and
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
pub(super) fn require_own_seat(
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

    let candidate = game_wire::move_candidate_from_dto(request.candidate, &game.rules)
        .map_err(|error| ApiProblem::new(Reason::MoveRefused, error.to_string()))?;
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
