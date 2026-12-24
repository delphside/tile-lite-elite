//! The `test-client` binary signs in, subscribes and logs what arrives
//! (71-test-approach: #10's skeleton), with its credentials from the
//! environment.

mod common;

use std::process::Stdio;

use common::*;
use test_client::{NewGame, PASSWORD};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

#[tokio::test]
async fn the_binary_logs_each_state_of_the_game_it_watches() {
    let server = TestServer::start().await;
    let alice = server.client("alice").await;
    let id = alice
        .create_game(&NewGame::new().own("Alice").open().seed(8))
        .await
        .unwrap()
        .game_id;

    let mut binary = Command::new(env!("CARGO_BIN_EXE_test-client"))
        .args(["--url", &server.endpoint.base_url, "--game", &id.0])
        .env("TLE_TEST_USER", alice.display_name())
        .env("TLE_TEST_PASSWORD", PASSWORD)
        .env_remove("TLE_TEST_SERVER_URL")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("the binary starts");
    let mut lines = BufReader::new(binary.stdout.take().unwrap()).lines();

    // Reads until a line that says `what`, and returns every line so far.
    let mut until = async |what: &str| {
        let mut seen = String::new();
        loop {
            let line = tokio::time::timeout(PATIENCE, lines.next_line())
                .await
                .unwrap_or_else(|_| panic!("the binary logged nothing of {what}: {seen}"))
                .expect("stdout reads")
                .unwrap_or_else(|| panic!("the binary ended before {what}: {seen}"));
            seen.push_str(&line);
            seen.push('\n');
            if line.contains(what) {
                return seen;
            }
        }
    };

    // The sign-in line prints the whole session, `Debug` and all: the token in
    // it is a credential and must read as redacted.
    let signed_in = until("signed in").await;
    assert!(
        signed_in.contains("token: \"<redacted>\""),
        "the session is logged with its token redacted: {signed_in}"
    );
    until("subscribed").await;
    let opening = until("version=1").await;
    assert!(opening.contains("state"), "{opening}");
    alice.chat(&id, "hello").await.unwrap();
    let after = until("version=2").await;
    assert!(after.contains("ChatPosted"), "the cause is logged: {after}");
    assert!(!after.contains(PASSWORD), "a secret is never logged");
    assert!(
        !signed_in.contains(PASSWORD),
        "the password is never logged"
    );
}
