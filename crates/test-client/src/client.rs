//! The scripted client: a signed-in account that acts and watches, for a test
//! that says *client A acts, client B observes* (71-test-approach, *A test
//! client, as its own crate*).
//!
//! It is an [`ExternalLink`] with the calls a person's client makes, each one
//! a `GameMessage` or a read of the server's own routes, and answers the
//! `game-wire` objects. A call answers what the server answered, so a test
//! says which refusal it expects.

use std::sync::Arc;
use std::time::{Duration, Instant};

use api::game::{GameStateDto, GameSummaryDto, InvitationAcceptedDto, OpenSeatDto};
use api::{
    CreateGameRequest, CreateSeatRequest, PlayerSessionDto, RegisterPlayerRequest, SeatClaim,
    SeatKind,
};
use game_wire::{
    Accepted, GameId, GameLink, GameMessage, GameUpdate, GameView, LinkError, NewSeat, SeatId,
    SubmitError, game_from_dto,
};
use rules_shared::{MoveCandidate, Tile};

use crate::link::{ExternalLink, StreamEnd, SubscribeError};
use crate::session::{Endpoint, Session, SignInError, synthetic};

/// The password every account the client registers has.
pub const PASSWORD: &str = "correct horse battery staple";

/// A game to create (`POST /games`): the seats as listed, which take the ids
/// 0, 1, 2 in that order.
#[derive(Debug, Clone, Default)]
pub struct NewGame {
    seats: Vec<CreateSeatRequest>,
    seed: Option<u64>,
    variant: Option<String>,
    move_time_limit_seconds: Option<u64>,
}

impl NewGame {
    pub fn new() -> Self {
        Self::default()
    }

    fn seat(mut self, name: &str, claim: SeatClaim) -> Self {
        self.seats.push(CreateSeatRequest {
            kind: SeatKind::Human,
            display_name: name.to_string(),
            engine_id: None,
            claim: Some(claim),
        });
        self
    }

    /// The creator's own seat.
    pub fn own(self, name: &str) -> Self {
        self.seat(name, SeatClaim::Creator)
    }

    /// An invitation to a player by display name.
    pub fn named(self, display_name: &str) -> Self {
        self.seat(
            display_name,
            SeatClaim::Named {
                display_name: display_name.to_string(),
            },
        )
    }

    /// A seat anybody may take.
    pub fn open(self) -> Self {
        self.seat("Open seat", SeatClaim::Open)
    }

    /// An engine's seat, played by the server's own bot.
    pub fn engine(mut self, engine_id: &str) -> Self {
        self.seats.push(CreateSeatRequest {
            kind: SeatKind::Engine,
            display_name: engine_id.to_string(),
            engine_id: Some(engine_id.to_string()),
            claim: None,
        });
        self
    }

    /// The seed the racks are dealt from, so two games deal the same.
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    pub fn variant(mut self, variant: &str) -> Self {
        self.variant = Some(variant.to_string());
        self
    }

    pub fn move_time_limit_seconds(mut self, seconds: u64) -> Self {
        self.move_time_limit_seconds = Some(seconds);
        self
    }

    fn request(&self) -> CreateGameRequest {
        CreateGameRequest {
            seats: self.seats.clone(),
            seed: self.seed,
            variant: self.variant.clone(),
            language: None,
            board_layout: None,
            move_time_limit_seconds: self.move_time_limit_seconds,
            start: false,
        }
    }
}

/// Why a wait for an update ended without one.
#[derive(Debug, Clone, PartialEq)]
pub enum WaitError {
    /// Nothing that fits came in time.
    TimedOut,
    /// Every stream the client watches has ended.
    Closed,
}

/// Why `nothing_for` did not find quiet.
#[derive(Debug)]
pub enum NotQuiet {
    /// An update came.
    Update(Box<GameUpdate>),
    /// Every stream the client watches has ended, so quiet proves nothing.
    Closed,
}

/// One signed-in account.
pub struct Client {
    display_name: String,
    link: ExternalLink,
}

impl Client {
    /// Registers a new account (`POST /auth/register`) and signs in to it
    /// through the sign-in route. Each client claims an address of its own
    /// ([`Endpoint::with_own_address`]), so that many accounts made from one
    /// machine do not meet the server's per-address limits.
    pub async fn register(endpoint: &Endpoint, display_name: &str) -> Result<Self, SubmitError> {
        let endpoint = &endpoint.with_own_address();
        let _: PlayerSessionDto = Session::bare(
            endpoint,
            reqwest::Method::POST,
            "/auth/register",
            Some(&RegisterPlayerRequest {
                display_name: display_name.to_string(),
                email: format!("{}@e2e.test", display_name.to_lowercase()),
                password: PASSWORD.to_string(),
                stay_logged_in: false,
            }),
        )
        .await?;
        Self::sign_in(endpoint, display_name, PASSWORD)
            .await
            .map_err(|error| match error {
                SignInError::Unreachable => SubmitError::Unreachable,
                SignInError::Refused(body) => SubmitError::Refused(body),
            })
    }

    pub async fn sign_in(
        endpoint: &Endpoint,
        display_name: &str,
        password: &str,
    ) -> Result<Self, SignInError> {
        let endpoint = &endpoint.with_own_address();
        Ok(Self {
            display_name: display_name.to_string(),
            link: ExternalLink::sign_in(endpoint, display_name, password).await?,
        })
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Changes this account's display name (`POST /auth/update-details`), and
    /// every game that names the account tells its watchers.
    pub async fn rename(&mut self, display_name: &str) -> Result<(), SubmitError> {
        let _: api::PlayerDto = self
            .link
            .session()
            .post(
                "/auth/update-details",
                &api::UpdatePlayerDetailsRequest {
                    display_name: Some(display_name.to_string()),
                    email: None,
                },
            )
            .await?;
        self.display_name = display_name.to_string();
        Ok(())
    }

    pub fn player_id(&self) -> &str {
        self.link.session().player_id()
    }

    pub fn session(&self) -> &Arc<Session> {
        self.link.session()
    }

    /// A second link on this account's session, for a `Bot` to own while the
    /// client goes on acting. It does not sign in again.
    pub fn new_link(&self) -> ExternalLink {
        ExternalLink::new(self.link.session().clone())
    }

    // ----- watching -------------------------------------------------------

    /// Subscribes to the game's socket; its first update is the game as it is.
    pub async fn watch(&mut self, game: &GameId) -> Result<(), SubscribeError> {
        self.link.subscribe(game).await
    }

    /// The next update, or why there is none within `within`.
    pub async fn next_update(&mut self, within: Duration) -> Result<GameUpdate, WaitError> {
        match tokio::time::timeout(within, self.link.on_event()).await {
            Ok(Ok(update)) => Ok(update),
            Ok(Err(LinkError::Closed)) => Err(WaitError::Closed),
            Err(_) => Err(WaitError::TimedOut),
        }
    }

    /// The first update that `fits`, passing over those that do not, within
    /// `within` in all.
    pub async fn wait_for(
        &mut self,
        within: Duration,
        mut fits: impl FnMut(&GameUpdate) -> bool,
    ) -> Result<GameUpdate, WaitError> {
        let until = Instant::now() + within;
        loop {
            let update = self
                .next_update(until.saturating_duration_since(Instant::now()))
                .await?;
            if fits(&update) {
                return Ok(update);
            }
        }
    }

    /// Nothing comes for `within`: the update that does, if one does, or that
    /// the streams have ended, which is not quiet.
    pub async fn nothing_for(&mut self, within: Duration) -> Result<(), NotQuiet> {
        match self.next_update(within).await {
            Ok(update) => Err(NotQuiet::Update(Box::new(update))),
            Err(WaitError::Closed) => Err(NotQuiet::Closed),
            Err(WaitError::TimedOut) => Ok(()),
        }
    }

    /// Why the game's stream ended, once an update wait has said it did.
    pub fn end_of(&self, game: &GameId) -> Option<StreamEnd> {
        self.link.end_of(game)
    }

    // ----- reading --------------------------------------------------------

    /// The caller's list of games (`GET /games`).
    pub async fn games(&self) -> Result<Vec<GameSummaryDto>, SubmitError> {
        self.session().get("/games").await
    }

    /// The seats anybody may take (`GET /open-seats`).
    pub async fn open_seats(&self) -> Result<Vec<OpenSeatDto>, SubmitError> {
        self.session().get("/open-seats").await
    }

    /// The game as the caller may see it (`GET /games/{id}`).
    pub async fn game(&self, game: &GameId) -> Result<GameView, SubmitError> {
        let dto: GameStateDto = self.session().get(&format!("/games/{}", game.0)).await?;
        view_of(&dto)
    }

    // ----- acting ---------------------------------------------------------

    /// Creates a game (`POST /games`).
    pub async fn create_game(&self, game: &NewGame) -> Result<GameView, SubmitError> {
        let dto: GameStateDto = self.session().post("/games", &game.request()).await?;
        view_of(&dto)
    }

    /// Accepts by an invitation's emailed link
    /// (`POST /invitations/{id}/accept`): the game, and the seat taken.
    pub async fn accept_link(
        &self,
        invitation_id: &str,
    ) -> Result<(GameView, SeatId), SubmitError> {
        let dto: InvitationAcceptedDto = self
            .session()
            .post(&format!("/invitations/{invitation_id}/accept"), &())
            .await?;
        Ok((view_of(&dto.game)?, SeatId(dto.seat)))
    }

    /// Declines by an invitation's emailed link
    /// (`POST /invitations/{id}/decline`).
    pub async fn decline_link(&self, invitation_id: &str) -> Result<(), SubmitError> {
        self.session()
            .post_for_no_content(&format!("/invitations/{invitation_id}/decline"))
            .await
    }

    /// Any message, as this account.
    pub async fn send(&self, game: &GameId, message: GameMessage) -> Result<Accepted, SubmitError> {
        self.link.submit(game.clone(), message).await
    }

    pub async fn add_seat(&self, game: &GameId, seat: NewSeat) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::SeatAdded { seat }).await
    }

    pub async fn accept(&self, game: &GameId, seat: SeatId) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::InvitationAccepted { seat })
            .await
    }

    pub async fn decline(&self, game: &GameId, seat: SeatId) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::InvitationDeclined { seat })
            .await
    }

    pub async fn withdraw(&self, game: &GameId, seat: SeatId) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::SeatWithdrawn { seat }).await
    }

    pub async fn swap(&self, game: &GameId, a: SeatId, b: SeatId) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::SeatsSwapped { a, b }).await
    }

    pub async fn start(&self, game: &GameId) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::Start).await
    }

    pub async fn place(
        &self,
        game: &GameId,
        seat: u8,
        candidate: MoveCandidate,
    ) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::Place { seat, candidate })
            .await
    }

    pub async fn pass(&self, game: &GameId, seat: u8) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::Pass { seat }).await
    }

    pub async fn exchange(
        &self,
        game: &GameId,
        seat: u8,
        tiles: Vec<Tile>,
    ) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::Exchange { seat, tiles }).await
    }

    pub async fn resign(&self, game: &GameId, seat: u8) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::Resign { seat }).await
    }

    pub async fn chat(&self, game: &GameId, body: &str) -> Result<Accepted, SubmitError> {
        self.send(
            game,
            GameMessage::ChatPosted {
                body: body.to_string(),
            },
        )
        .await
    }

    pub async fn abort(&self, game: &GameId) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::Abort).await
    }

    /// Hides the game from this account's list, by the seat's id, or as a
    /// creator who holds none (`None`).
    pub async fn hide(&self, game: &GameId, seat: Option<SeatId>) -> Result<Accepted, SubmitError> {
        self.send(game, GameMessage::Hide { seat }).await
    }
}

fn view_of(dto: &GameStateDto) -> Result<GameView, SubmitError> {
    game_from_dto(dto).map_err(|error| {
        SubmitError::Refused(Box::new(synthetic(0, &format!("unreadable: {error}"))))
    })
}
