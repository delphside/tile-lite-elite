//! An external client over its allowance is refused, and told when to come back
//! (71-06; the limits are 4.4.1's).

mod common;

use std::time::Duration;

use common::*;
use futures_util::future::join_all;
use reqwest::StatusCode;

/// Requests sent at once: more than the session tier's burst of 60.
const BATCH: usize = 100;
/// Batches tried, so a server whose limits are raised for a test run (a burst
/// of 1,000) is still taken past its allowance.
const BATCHES: usize = 30;

#[tokio::test]
async fn a_client_over_its_allowance_is_answered_429_and_served_again_after_the_wait() {
    let server = TestServer::start().await;
    let client = server.client("hasty").await;

    let mut refused = None;
    for _ in 0..BATCHES {
        let answers = join_all((0..BATCH).map(|_| client.session().get_response("/games"))).await;
        refused = answers
            .into_iter()
            .flatten()
            .find(|answer| answer.status() == StatusCode::TOO_MANY_REQUESTS);
        if refused.is_some() {
            break;
        }
    }
    let refused = refused.expect("a client that never pauses is refused");
    let wait: u64 = refused
        .headers()
        .get("retry-after")
        .expect("the refusal says when to come back")
        .to_str()
        .unwrap()
        .parse()
        .expect("in whole seconds");
    assert!(wait >= 1, "a wait of nothing invites the same refusal");

    tokio::time::sleep(Duration::from_secs(wait)).await;
    let answer = client.session().get_response("/games").await.unwrap();
    assert_eq!(
        answer.status(),
        StatusCode::OK,
        "served again after {wait} s"
    );
}
