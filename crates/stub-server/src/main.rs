//! `stub-server`: WP B's stub of the game server (71-test-approach, *A stub
//! server, for WP B*).
//!
//! The browser reaches it as it reaches the real one, over HTTP and the game's
//! WebSocket, so the client's link, conversions and socket loop are the real
//! ones. It decides nothing: a test tells it what each message is answered
//! with and which states to push, through `/stub/{world}/…`, and a request
//! nobody scripted is refused and recorded, for the test to fail on.
//!
//! Tests run side by side against one stub, so each has a *world* of its own.
//! A world's name leads every id in it: the account `w1.alice`, the game
//! `w1.a`, the link `w1.link`.
//!
//! Whatever is not the server's it fetches from `--web`, for the stack where
//! one host serves both.

mod script;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use api::game::{
    AcceptedDto, ChatContentDto, GameRelationship, GameStateDto, GameSummaryDto,
    InvitationAcceptedDto, InvitationPreviewDto, OpenSeatDto, PlayerRefDto, SeatStateDto,
    ServerMessageDto,
};
use axum::extract::ws::{CloseFrame, Message as Frame, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State as Shared};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use game_wire::{GameView, game_to_dto};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast};

use script::{Game, State, Status, display_name, now};

#[derive(Parser)]
#[command(about = "A scripted stand-in for the game server, for the browser tests")]
struct Args {
    /// The port to listen on, on this machine alone.
    #[arg(long, default_value_t = 3100)]
    port: u16,
    /// Where the client's own files are, for what is not the server's.
    #[arg(long, default_value = "http://localhost:8080")]
    web: String,
}

/// The words the client may preview, which is all a script may spell.
const DICTIONARY: &str = "AT CAT CATS COAT DO DOG DOGS GO GOAT OAT OATS SO TO TOE";

/// What the next message of a kind is answered with.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    /// The message's `kind`, `create` for a new game, or `accept` or `decline`
    /// for an invitation's link.
    on: String,
    /// Keep the caller waiting until the test releases this kind.
    #[serde(default)]
    hold: bool,
    #[serde(default)]
    refuse: Option<Refusal>,
    /// The state it produces, pushed to everybody watching as well.
    #[serde(default)]
    then: Option<Game>,
    /// It takes the game off the lists.
    #[serde(default)]
    unlist: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Refusal {
    status: u16,
    reason: api::Reason,
    detail: String,
}

/// A link's invitation. What its preview answers is read from its game.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    id: String,
    inviter: String,
    game: String,
    seat: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenSeat {
    game: String,
    seat: u32,
    creator: String,
    seats_filled: u8,
    seats_total: u8,
}

/// What one game did to one account's rating.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rating {
    player: String,
    game: String,
    before: f64,
    after: f64,
}

/// Something sent down the sockets of one game.
#[derive(Debug, Clone)]
enum Push {
    State(Box<Game>),
    Removed(String),
    Close(u16),
}

struct World {
    names: BTreeMap<String, String>,
    games: Vec<Game>,
    unlisted: Vec<String>,
    open_seats: Vec<OpenSeat>,
    links: Vec<Link>,
    /// What each account's games did to its rating.
    ratings: Vec<Rating>,
    answers: VecDeque<Answer>,
    released: HashMap<String, Arc<Notify>>,
    sockets: HashMap<String, broadcast::Sender<Push>>,
    /// New sockets are turned away.
    is_down: bool,
    /// The lists cannot be read now.
    lists_are_busy: bool,
    /// How many sockets have been opened, for a test that none is.
    opened: usize,
    log: Vec<Value>,
    /// What no script foresaw.
    unexpected: Vec<String>,
}

impl World {
    fn new() -> Self {
        Self {
            names: BTreeMap::new(),
            games: Vec::new(),
            unlisted: Vec::new(),
            open_seats: Vec::new(),
            links: Vec::new(),
            ratings: Vec::new(),
            answers: VecDeque::new(),
            released: HashMap::new(),
            sockets: HashMap::new(),
            is_down: false,
            lists_are_busy: false,
            opened: 0,
            log: Vec::new(),
            unexpected: Vec::new(),
        }
    }

    fn game(&self, id: &str) -> Option<&Game> {
        self.games.iter().find(|game| game.id == id)
    }

    fn sockets(&mut self, game: &str) -> &broadcast::Sender<Push> {
        self.sockets
            .entry(game.to_string())
            .or_insert_with(|| broadcast::channel(64).0)
    }

    fn put(&mut self, game: Game) {
        match self.games.iter_mut().find(|held| held.id == game.id) {
            Some(held) => *held = game.clone(),
            None => self.games.push(game.clone()),
        }
        self.push(&game.id.clone(), Push::State(Box::new(game)));
    }

    /// Nobody watching is no fault.
    fn push(&mut self, game: &str, push: Push) {
        let _ = self.sockets(game).send(push);
    }

    fn releases(&mut self, kind: &str) -> Arc<Notify> {
        self.released.entry(kind.to_string()).or_default().clone()
    }
}

#[derive(Clone)]
struct Stub {
    worlds: Arc<Mutex<HashMap<String, World>>>,
    web: String,
    http: reqwest::Client,
}

impl Stub {
    fn worlds(&self) -> MutexGuard<'_, HashMap<String, World>> {
        self.worlds
            .lock()
            .expect("no handler panics while it holds this")
    }

    /// Runs `act` on a world, which is made by the first mention of it.
    fn with<T>(&self, world: &str, act: impl FnOnce(&mut World) -> T) -> T {
        act(self
            .worlds()
            .entry(world.to_string())
            .or_insert_with(World::new))
    }
}

/// Who is asking: `w1.alice` is Alice of the world `w1`. The session token is
/// the account's own name.
struct Caller {
    world: String,
    player: String,
}

fn split(id: &str) -> Option<(String, String)> {
    let (world, name) = id.split_once('.')?;
    Some((world.to_string(), name.to_string()))
}

fn caller(headers: &HeaderMap) -> Option<Caller> {
    let token = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (world, player) = split(token.strip_prefix("Bearer ")?)?;
    Some(Caller { world, player })
}

fn refuse(status: u16, reason: api::Reason, detail: &str) -> Response {
    let body = api::ApiError {
        message: detail.to_string(),
        status,
        detail: detail.to_string(),
        reason: Some(reason),
        ..api::ApiError::default()
    };
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
    (status, Json(body)).into_response()
}

fn sign_in() -> Response {
    refuse(401, api::Reason::SignInRequired, "Sign in first.")
}

/// Something the script did not foresee, or got wrong. Recorded, so that the
/// test fails on it even where the client shrugs it off.
fn unexpected(stub: &Stub, world: &str, what: String) -> Response {
    eprintln!("stub-server: {world}: unexpected: {what}");
    stub.with(world, |world| world.unexpected.push(what.clone()));
    refuse(500, api::Reason::Internal, &format!("Not scripted: {what}"))
}

fn state_of(stub: &Stub, caller: &Caller, game: &Game) -> Result<GameStateDto, String> {
    let names = stub.with(&caller.world, |world| world.names.clone());
    game.view(&caller.world, &caller.player, &names)
        .map(|view: GameView| game_to_dto(&view))
}

// ----- the server's own routes ------------------------------------------------

async fn health() -> Json<api::HealthDto> {
    Json(api::HealthDto {
        status: "ok".to_string(),
        api_version: api::API_VERSION,
        app_version: "stub".to_string(),
        schema_version: None,
        test_version: None,
    })
}

async fn login(
    Shared(stub): Shared<Stub>,
    Json(request): Json<api::LoginPlayerRequest>,
) -> Response {
    signed_in(&stub, request.display_name)
}

async fn register(
    Shared(stub): Shared<Stub>,
    Json(request): Json<api::RegisterPlayerRequest>,
) -> Response {
    signed_in(&stub, request.display_name)
}

/// Every account a test names is there already.
fn signed_in(stub: &Stub, name: String) -> Response {
    let Some((world, player)) = split(&name) else {
        return refuse(401, api::Reason::SignInFailed, "Sign in as world.account.");
    };
    let display_name = stub.with(&world, |world| display_name(&player, &world.names));
    Json(api::PlayerSessionDto {
        email: format!("{player}@example.test"),
        session_token: name,
        display_name,
        player_id: player,
    })
    .into_response()
}

async fn validate(
    Shared(stub): Shared<Stub>,
    Json(request): Json<api::ValidateSessionRequest>,
) -> Response {
    let Some((world, player)) = split(&request.session_token) else {
        return sign_in();
    };
    let display_name = stub.with(&world, |world| display_name(&player, &world.names));
    Json(api::PlayerDto {
        email: format!("{player}@example.test"),
        display_name,
        id: player,
        created_at: 0,
        last_seen_at: None,
    })
    .into_response()
}

async fn games(Shared(stub): Shared<Stub>, headers: HeaderMap) -> Response {
    let Some(caller) = caller(&headers) else {
        return sign_in();
    };
    if stub.with(&caller.world, |world| world.lists_are_busy) {
        return refuse(503, api::Reason::ServiceBusy, "Busy.");
    }
    let listed: Vec<Game> = stub.with(&caller.world, |world| {
        let unlisted = &world.unlisted;
        world
            .games
            .iter()
            .filter(|game| !unlisted.contains(&game.id))
            .cloned()
            .collect()
    });
    let mut summaries = Vec::new();
    for game in listed {
        let Some(relationship) = relationship(&game, &caller.player) else {
            continue;
        };
        match state_of(&stub, &caller, &game) {
            Ok(state) => summaries.push(summary(state, relationship, &caller.player)),
            Err(why) => return unexpected(&stub, &caller.world, why),
        }
    }
    Json(summaries).into_response()
}

fn relationship(game: &Game, player: &str) -> Option<GameRelationship> {
    let of = |states: &[State]| {
        game.seats
            .iter()
            .enumerate()
            .filter(|(_, seat)| {
                seat.player.as_deref() == Some(player) && states.contains(&seat.state)
            })
            .map(|(number, _)| number)
            .collect::<Vec<_>>()
    };
    let playing = of(&[State::Playing]);
    if game.status == Status::Active && playing.contains(&usize::from(game.current_seat)) {
        Some(GameRelationship::YourTurn)
    } else if !playing.is_empty() || !of(&[State::Claimed, State::Departed]).is_empty() {
        Some(GameRelationship::Participant)
    } else if game.creator == player {
        Some(GameRelationship::Creator)
    } else if !of(&[State::ByName, State::ByEmail]).is_empty() {
        Some(GameRelationship::Invited)
    } else {
        None
    }
}

fn summary(state: GameStateDto, relationship: GameRelationship, player: &str) -> GameSummaryDto {
    let mut seats = state.seats;
    for seat in &mut seats {
        seat.rack = None;
    }
    GameSummaryDto {
        id: state.id,
        status: state.status,
        variant: state.variant,
        current_seat: state.current_seat,
        invitation_seat: (relationship == GameRelationship::Invited)
            .then(|| {
                seats
                    .iter()
                    .find(|seat| matches!(seat.state, SeatStateDto::Invited { .. }))
                    .map(|seat| seat.id)
            })
            .flatten(),
        seats,
        players: state.players,
        last_activity_at: now(),
        move_time_limit_seconds: state.move_time_limit_seconds,
        turn_started_at: state.turn_started_at,
        relationship,
        last_message_received_at: state
            .messages
            .iter()
            .filter(|message| match &message.content {
                ChatContentDto::Posted { player_id, .. } => player_id != player,
                _ => state.creator_player_id != player,
            })
            .map(|message| message.created_at)
            .max(),
    }
}

async fn game(Shared(stub): Shared<Stub>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let Some(caller) = caller(&headers) else {
        return sign_in();
    };
    let held = split(&id).and_then(|(world, id)| stub.with(&world, |w| w.game(&id).cloned()));
    let Some(game) = held else {
        return refuse(404, api::Reason::GameNotFound, "There is no such game.");
    };
    if relationship(&game, &caller.player).is_none() {
        return refuse(403, api::Reason::NotInGame, "You are not in that game.");
    }
    match state_of(&stub, &caller, &game) {
        Ok(state) => Json(state).into_response(),
        Err(why) => unexpected(&stub, &caller.world, why),
    }
}

async fn open_seats(Shared(stub): Shared<Stub>, headers: HeaderMap) -> Response {
    let Some(caller) = caller(&headers) else {
        return sign_in();
    };
    let seats: Vec<OpenSeatDto> = stub.with(&caller.world, |world| {
        world
            .open_seats
            .iter()
            .map(|open| OpenSeatDto {
                game_id: format!("{}.{}", caller.world, open.game),
                seat: open.seat,
                creator: PlayerRefDto {
                    id: open.creator.clone(),
                    display_name: display_name(&open.creator, &world.names),
                    current_rating: Some(1500.0),
                },
                variant: "official".to_string(),
                seats_filled: open.seats_filled,
                seats_total: open.seats_total,
                created_at: now(),
            })
            .collect()
    });
    Json(seats).into_response()
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

/// The names a test has given out that begin with what was typed.
async fn search(
    Shared(stub): Shared<Stub>,
    Query(search): Query<Search>,
    headers: HeaderMap,
) -> Response {
    let Some(caller) = caller(&headers) else {
        return sign_in();
    };
    let typed = search.q.to_lowercase();
    let names: Vec<String> = stub.with(&caller.world, |world| {
        let names = world.names.values();
        names
            .filter(|name| name.to_lowercase().starts_with(&typed))
            .cloned()
            .collect()
    });
    Json(names).into_response()
}

async fn rating_history(
    Shared(stub): Shared<Stub>,
    Path(player): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(caller) = caller(&headers) else {
        return sign_in();
    };
    let points: Vec<api::RatingPointDto> = stub.with(&caller.world, |world| {
        let theirs = world
            .ratings
            .iter()
            .filter(|rating| rating.player == player);
        theirs
            .map(|rating| api::RatingPointDto {
                game_id: Some(format!("{}.{}", caller.world, rating.game)),
                edition: "official".to_string(),
                rating_before: Some(rating.before),
                rating_after: rating.after,
                created_at: now(),
            })
            .collect()
    });
    Json(points).into_response()
}

async fn dictionary(headers: HeaderMap) -> Response {
    match caller(&headers) {
        Some(_) => DICTIONARY.into_response(),
        None => sign_in(),
    }
}

async fn message(
    Shared(stub): Shared<Stub>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(message): Json<api::game::GameMessageDto>,
) -> Response {
    let Some(caller) = caller(&headers) else {
        return sign_in();
    };
    let Ok(message) = serde_json::to_value(&message) else {
        return unexpected(
            &stub,
            &caller.world,
            "a message it cannot write".to_string(),
        );
    };
    let kind = message["kind"].as_str().unwrap_or_default().to_string();
    let game = split(&id).map(|(_, game)| game).unwrap_or_default();
    let said = json!({ "player": caller.player, "game": game, "message": message });
    match answer(&stub, &caller, &kind, &game, said).await {
        Ok(game) => Json(AcceptedDto { game, reason: None }).into_response(),
        Err(refusal) => *refusal,
    }
}

async fn create(
    Shared(stub): Shared<Stub>,
    headers: HeaderMap,
    Json(request): Json<api::CreateGameRequest>,
) -> Response {
    let Some(caller) = caller(&headers) else {
        return sign_in();
    };
    let said = json!({ "player": caller.player, "create": request });
    // It has no state of its own to fall back on, so its script gives one.
    match answer(&stub, &caller, "create", "", said).await {
        Ok(game) => Json(game).into_response(),
        Err(refusal) => *refusal,
    }
}

async fn accept_link(
    Shared(stub): Shared<Stub>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(caller) = caller(&headers) else {
        return sign_in();
    };
    let (link, game, seat) = linked(&stub, &caller.world, &id);
    let said = json!({ "player": caller.player, "accept": link });
    match answer(&stub, &caller, "accept", &game, said).await {
        Ok(game) => Json(InvitationAcceptedDto { game, seat }).into_response(),
        Err(refusal) => *refusal,
    }
}

/// Answered whoever is asking, and says so if they need not have said.
async fn decline_link(
    Shared(stub): Shared<Stub>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some((world, _)) = split(&id) else {
        return refuse(
            404,
            api::Reason::InvitationNotFound,
            "There is no such invitation.",
        );
    };
    let player = caller(&headers).map(|caller| caller.player);
    let (link, game, _) = linked(&stub, &world, &id);
    let said = json!({ "player": player, "decline": link });
    // The answer names no game, so whose view of it is made does not matter.
    let caller = Caller {
        world,
        player: String::new(),
    };
    match answer(&stub, &caller, "decline", &game, said).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(refusal) => *refusal,
    }
}

/// A link's own name, its game and its seat.
fn linked(stub: &Stub, world: &str, id: &str) -> (String, String, u32) {
    let link = split(id).map(|(_, link)| link).unwrap_or_default();
    let (game, seat) = stub.with(world, |world| {
        let known = world.links.iter().find(|known| known.id == link);
        known
            .map(|known| (known.game.clone(), known.seat))
            .unwrap_or_default()
    });
    (link, game, seat)
}

/// Answers a message as the test scripted the next one of its kind.
async fn answer(
    stub: &Stub,
    caller: &Caller,
    kind: &str,
    game: &str,
    said: Value,
) -> Result<GameStateDto, Box<Response>> {
    let scripted = stub.with(&caller.world, |world| {
        world.log.push(said.clone());
        let place = world.answers.iter().position(|answer| answer.on == kind)?;
        Some((world.answers.remove(place)?, world.releases(kind)))
    });
    let Some((answer, release)) = scripted else {
        return Err(Box::new(unexpected(stub, &caller.world, said.to_string())));
    };
    if answer.hold {
        release.notified().await;
    }
    if let Some(Refusal {
        status,
        reason,
        detail,
    }) = answer.refuse
    {
        return Err(Box::new(refuse(status, reason, &detail)));
    }
    let held = stub.with(&caller.world, |world| {
        if answer.unlist {
            world.unlisted.push(game.to_string());
        }
        if let Some(then) = answer.then {
            world.put(then.clone());
            return Some(then);
        }
        world.game(game).cloned()
    });
    let Some(state) = held else {
        return Err(Box::new(unexpected(
            stub,
            &caller.world,
            format!("{kind} in no game"),
        )));
    };
    state_of(stub, caller, &state).map_err(|why| Box::new(unexpected(stub, &caller.world, why)))
}

async fn preview(
    Shared(stub): Shared<Stub>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = caller(&headers).map(|caller| caller.player);
    let Some((world, id)) = split(&id) else {
        return refuse(
            404,
            api::Reason::InvitationNotFound,
            "There is no such invitation.",
        );
    };
    let preview = stub.with(&world, |held| {
        let link = held.links.iter().find(|link| link.id == id)?;
        let inviter = display_name(&link.inviter, &held.names);
        let game = held.game(&link.game)?;
        let seat = game.seats.iter().find(|seat| seat.id == link.seat)?;
        let game_id = format!("{world}.{}", link.game);
        Some(match (game.status, seat.state, &seat.player) {
            // Whatever has become of the game (INV-8).
            (_, State::Claimed | State::Playing | State::Departed, player)
                if player.is_some() && *player == caller =>
            {
                InvitationPreviewDto::Yours {
                    game_id,
                    seat: link.seat,
                }
            }
            (Status::Aborted, ..) => InvitationPreviewDto::Aborted { inviter },
            (Status::Active | Status::Finished, ..) => InvitationPreviewDto::Started { inviter },
            (_, State::ByEmail, None) => {
                let (seats_filled, seats_total) = game.seats_filled_and_total();
                InvitationPreviewDto::Open {
                    inviter,
                    game_id,
                    variant: game.variant.clone(),
                    seats_filled,
                    seats_total,
                    invited_email: seat.address.clone(),
                }
            }
            _ => InvitationPreviewDto::Spent { inviter },
        })
    });
    match preview {
        Some(preview) => Json(preview).into_response(),
        None => refuse(
            404,
            api::Reason::InvitationNotFound,
            "There is no such invitation.",
        ),
    }
}

#[derive(Deserialize)]
struct Token {
    token: Option<String>,
}

async fn events(
    Shared(stub): Shared<Stub>,
    Path(id): Path<String>,
    Query(query): Query<Token>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some((world, player)) = query.token.as_deref().and_then(split) else {
        return sign_in();
    };
    let game = split(&id).map(|(_, game)| game).unwrap_or_default();
    if stub.with(&world, |world| world.is_down) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    upgrade.on_upgrade(move |socket| watch(stub, Caller { world, player }, game, socket))
}

async fn watch(stub: Stub, caller: Caller, game: String, mut socket: WebSocket) {
    let (held, mut pushes) = stub.with(&caller.world, |world| {
        world.opened += 1;
        (world.game(&game).cloned(), world.sockets(&game).subscribe())
    });
    let mut next = match held {
        Some(game) => Push::State(Box::new(game)),
        None => Push::Close(4404),
    };
    loop {
        let frame = match next {
            Push::Close(code) => {
                let reason = "scripted".into();
                let close = Frame::Close(Some(CloseFrame { code, reason }));
                let _ = socket.send(close).await;
                return;
            }
            Push::Removed(game_id) => ServerMessageDto::GameRemoved { game_id },
            // As the server does: a game is nobody's to watch but its members'.
            Push::State(game) if relationship(&game, &caller.player).is_none() => {
                next = Push::Close(4403);
                continue;
            }
            Push::State(game) => match state_of(&stub, &caller, &game) {
                Ok(game) => ServerMessageDto::State {
                    game,
                    because: None,
                },
                Err(why) => {
                    unexpected(&stub, &caller.world, why);
                    return;
                }
            },
        };
        let Ok(text) = serde_json::to_string(&frame) else {
            return;
        };
        if socket.send(Frame::Text(text.into())).await.is_err() {
            return;
        }
        next = tokio::select! {
            push = pushes.recv() => match push {
                Ok(push) => push,
                Err(_) => return,
            },
            heard = closed(&mut socket) => heard,
        };
    }
}

/// Waits for the client to go. The server reads nothing from a game's socket.
async fn closed(socket: &mut WebSocket) -> Push {
    while let Some(Ok(_)) = socket.recv().await {}
    Push::Close(1000)
}

// ----- the test's side --------------------------------------------------------

/// One thing a test tells the stub to do.
#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    /// The game is now this, and everybody watching is sent it.
    Put {
        game: Game,
    },
    /// Sends a state without its being the game's own.
    Frame {
        game: Game,
    },
    /// Answers a message, once.
    Answer {
        answer: Answer,
    },
    /// Lets one held answer go.
    Release {
        on: String,
    },
    /// Closes every socket on a game.
    Close {
        game: String,
        code: u16,
    },
    /// Whether new sockets are turned away.
    Down {
        is_down: bool,
    },
    /// Whether the player's games are answered with a 503.
    BusyLists {
        is_busy: bool,
    },
    /// Deletes a game, as an administrator does.
    Remove {
        game: String,
    },
    OpenSeats {
        seats: Vec<OpenSeat>,
    },
    Link {
        link: Link,
    },
    /// Adds to an account's rating history.
    Rating {
        rating: Rating,
    },
    /// Gives an account a display name.
    Name {
        player: String,
        name: String,
    },
}

async fn step(
    Shared(stub): Shared<Stub>,
    Path(world): Path<String>,
    Json(step): Json<Step>,
) -> Response {
    // A script's own mistake is told to the test that made it.
    if let Step::Put { game }
    | Step::Frame { game }
    | Step::Answer {
        answer: Answer {
            then: Some(game), ..
        },
    } = &step
        && let Err(why) = game.view(&world, &game.creator, &BTreeMap::new())
    {
        return (StatusCode::BAD_REQUEST, why).into_response();
    }
    let prefix = world.clone();
    stub.with(&world, |world| match step {
        Step::Put { game } => world.put(game),
        Step::Frame { game } => world.push(&game.id.clone(), Push::State(Box::new(game))),
        Step::Answer { answer } => world.answers.push_back(answer),
        Step::Release { on } => world.releases(&on).notify_one(),
        Step::Close { game, code } => world.push(&game, Push::Close(code)),
        Step::Down { is_down } => world.is_down = is_down,
        Step::BusyLists { is_busy } => world.lists_are_busy = is_busy,
        Step::Remove { game } => {
            world.games.retain(|held| held.id != game);
            world.push(&game, Push::Removed(format!("{prefix}.{game}")));
            world.push(&game, Push::Close(4404));
        }
        Step::OpenSeats { seats } => world.open_seats = seats,
        Step::Link { link } => {
            world.links.retain(|held| held.id != link.id);
            world.links.push(link);
        }
        Step::Rating { rating } => world.ratings.push(rating),
        Step::Name { player, name } => {
            world.names.insert(player, name);
        }
    });
    StatusCode::NO_CONTENT.into_response()
}

/// What has been asked of a world: every message in order, what nobody
/// scripted, the answers not yet used, and how many sockets were opened.
async fn log(Shared(stub): Shared<Stub>, Path(world): Path<String>) -> Json<Value> {
    Json(stub.with(&world, |world| {
        json!({
            "messages": world.log,
            "unexpected": world.unexpected,
            "unused": world.answers.iter().map(|answer| &answer.on).collect::<Vec<_>>(),
            "sockets": world.opened,
        })
    }))
}

/// What the server answers, by the start of its path: a request here that no
/// route above took is one the stub does not know.
const SERVERS_OWN: [&str; 7] = [
    "/auth/",
    "/dictionaries/",
    "/engines",
    "/games",
    "/invitations/",
    "/open-seats",
    "/players/",
];

/// The bots there are, one more than the client offers by itself.
async fn engines() -> Json<Vec<api::EngineProfileDto>> {
    let bot = |id: &str, name: &str| api::EngineProfileDto {
        id: id.to_string(),
        name: name.to_string(),
        version: "1".to_string(),
        author: None,
        description: None,
        supports_timed_play: false,
        supports_analysis: false,
        supports_ranking: false,
    };
    Json(vec![bot("greedy-v1", "Greedy"), bot("steady-v2", "Steady")])
}

/// The client's own files, from wherever they are served.
async fn web(Shared(stub): Shared<Stub>, method: Method, uri: Uri, headers: HeaderMap) -> Response {
    if SERVERS_OWN.iter().any(|own| uri.path().starts_with(own)) {
        let world = caller(&headers).map_or_else(|| "nobody".to_string(), |caller| caller.world);
        return unexpected(&stub, &world, format!("{method} {}", uri.path()));
    }
    let path = uri.path_and_query().map_or("/", |path| path.as_str());
    let Ok(answer) = stub.http.get(format!("{}{path}", stub.web)).send().await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let status = StatusCode::from_u16(answer.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let kind = answer
        .headers()
        .get(header::CONTENT_TYPE.as_str())
        .and_then(|kind| kind.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    match answer.bytes().await {
        Ok(body) => (status, [(header::CONTENT_TYPE, kind)], body).into_response(),
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

fn router(stub: Stub) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/auth/login", post(login))
        .route("/auth/validate", post(validate))
        .route("/auth/register", post(register))
        .route("/auth/logout", post(|| async { StatusCode::NO_CONTENT }))
        .route("/dictionaries/{name}", get(dictionary))
        .route("/engines", get(engines))
        .route("/games", get(games).post(create))
        .route("/games/{id}", get(game))
        .route("/games/{id}/messages", post(message))
        .route("/games/{id}/events", get(events))
        .route("/open-seats", get(open_seats))
        .route("/players/search", get(search))
        .route("/players/{id}/rating-history", get(rating_history))
        .route("/invitations/{id}/preview", get(preview))
        .route("/invitations/{id}/accept", post(accept_link))
        .route("/invitations/{id}/decline", post(decline_link))
        .route("/stub/{world}", get(log).post(step))
        .fallback(web)
        .layer(tower_http::cors::CorsLayer::permissive())
        .with_state(stub)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let stub = Stub {
        worlds: Arc::default(),
        web: args.web.trim_end_matches('/').to_string(),
        http: reqwest::Client::builder().no_proxy().build()?,
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", args.port)).await?;
    println!("stub-server: listening on http://127.0.0.1:{}", args.port);
    axum::serve(listener, router(stub)).await?;
    Ok(())
}
