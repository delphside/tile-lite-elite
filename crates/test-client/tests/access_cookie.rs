//! The client behind a proxy that lets nothing in without its access cookie,
//! as Rehearsal's does (the Caddyfile's *Rehearsal access control*): the
//! cookie goes with the HTTP requests and with the WebSocket's handshake.

mod common;

use std::net::SocketAddr;

use axum::extract::Request;
use axum::http::{StatusCode, header::COOKIE};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use common::*;
use game_wire::SubmitError;
use test_client::{Client, Endpoint, NewGame};

const ACCESS: &str = "rehearsal=the-access-key";

async fn gate(request: Request, next: Next) -> Response {
    match request.headers().get(COOKIE) {
        Some(cookie) if cookie == ACCESS => next.run(request).await,
        _ => (StatusCode::FORBIDDEN, "locked").into_response(),
    }
}

#[tokio::test]
async fn the_access_cookie_goes_with_every_request_and_the_handshake() {
    let server = TestServer::start().await;
    let Some(state) = server.state.clone() else {
        println!("skipped: needs an in-process server");
        return;
    };
    let app = server_game::build_router(state).layer(from_fn(gate));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let locked = Endpoint::new(format!("http://{}", listener.local_addr().unwrap()));
    let serving = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let refused = Client::register(&locked, "T-outside").await.err();
    assert!(
        matches!(&refused, Some(SubmitError::Refused(body)) if body.status == 403),
        "without the cookie nothing gets in: {refused:?}"
    );

    let open = locked.with_cookie(Some(ACCESS.to_string()));
    let mut client = Client::register(&open, "T-inside").await.unwrap();
    let game = client
        .create_game(&NewGame::new().own("T-inside").engine("greedy-v1"))
        .await
        .unwrap()
        .game_id;
    client.watch(&game).await.expect("the handshake is let in");
    opening(&mut client).await;
    serving.abort();
}
