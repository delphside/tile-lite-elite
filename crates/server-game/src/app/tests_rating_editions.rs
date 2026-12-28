//! A rating is one for each account and edition (71-08, *Database*; 71-test-wp-a:
//! "two seats of one listed bot share one account and one rating per edition",
//! "other editions starting at 1500"): a game in an edition other than
//! `official` moves that edition's rating only, a game's view shows the rating
//! of the game's own edition, and the stats read takes the rating of the edition
//! most recently updated, with the games of every edition summed. Written from
//! those rules.

use super::tests::{
    create_test_state, read_json, register_player, send_empty_auth, send_json_auth,
    test_database_url,
};
use super::tests_send::*;
use super::*;
use axum::http::Method;

/// A two-human game in `variant`, started, which its creator resigns: the
/// other player wins and both are rated in that edition.
async fn rated_game_in(
    app: &Router,
    variant: &str,
    creator: &api::PlayerSessionDto,
    other: &api::PlayerSessionDto,
) -> String {
    let seat = |name: &str, claim| api::CreateSeatRequest {
        kind: api::SeatKind::Human,
        display_name: name.to_string(),
        engine_id: None,
        claim: Some(claim),
    };
    let created: api::game::GameStateDto = read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            "/games",
            Some(&creator.session_token),
            &api::CreateGameRequest {
                seats: vec![
                    seat("Creator", api::SeatClaim::Creator),
                    seat("Open seat", api::SeatClaim::Open),
                ],
                seed: Some(3),
                variant: Some(variant.to_string()),
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
                start: false,
            },
        )
        .await,
    )
    .await;
    let open = open_seat_of(app.clone(), &other.session_token, &created.id).await;
    let accepted = send_accept(app.clone(), &other.session_token, &created.id, open).await;
    assert_eq!(accepted.status(), StatusCode::OK);
    let started = send_start(app.clone(), &creator.session_token, &created.id).await;
    assert_eq!(started.status(), StatusCode::OK);
    let resigned = send_resign(app.clone(), &creator.session_token, &created.id, 0).await;
    assert_eq!(resigned.status(), StatusCode::OK);
    created.id
}

async fn rows(state: &AppState, player: &str) -> Vec<(String, f64, i64)> {
    sqlx::query_as(
        "select edition, rating, games_rated from player_ratings where player_id = ?1
         order by edition",
    )
    .bind(player)
    .fetch_all(&state.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_game_in_another_edition_moves_that_editions_rating_only() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = register_player(app.clone(), "Alice").await;
    let bob = register_player(app.clone(), "Bob").await;
    let game = rated_game_in(&app, "spicy", &alice, &bob).await;

    for (player, won) in [(&alice, false), (&bob, true)] {
        let ratings = rows(&state, &player.player_id).await;
        assert_eq!(
            ratings.len(),
            1,
            "only the spicy edition has a row: {ratings:?}"
        );
        assert_eq!(ratings[0].0, "spicy");
        assert_eq!(ratings[0].2, 1);
        assert_eq!(ratings[0].1 > 1500.0, won, "{ratings:?}");
        // The other editions start at 1500, with no row.
        assert!(
            (stats::current_player_rating(&state.db, &player.player_id, "official")
                .await
                .unwrap()
                - 1500.0)
                .abs()
                < 1e-9
        );
        let history: Vec<(String, Option<String>)> =
            sqlx::query_as("select edition, game_id from rating_history where player_id = ?1")
                .bind(&player.player_id)
                .fetch_all(&state.db)
                .await
                .unwrap();
        assert_eq!(history, vec![("spicy".to_string(), Some(game.clone()))]);
    }

    // The game's view shows each player's rating in the game's edition.
    let view: api::game::GameStateDto = read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            &format!("/games/{game}"),
            Some(&bob.session_token),
        )
        .await,
    )
    .await;
    for (player, won) in [(&alice, false), (&bob, true)] {
        let shown = view
            .players
            .iter()
            .find(|shown| shown.id == player.player_id)
            .and_then(|shown| shown.current_rating)
            .expect("the game's view carries the rating");
        let spicy = rows(&state, &player.player_id).await[0].1;
        assert!(
            (shown - spicy).abs() < 1e-9,
            "the view reads spicy: {shown}"
        );
        assert_eq!(shown > 1500.0, won);
    }

    // A second game in the edition starts from that edition's rating, not from
    // another's.
    let first_after: Vec<(String, f64)> = sqlx::query_as(
        "select player_id, rating_after from rating_history where edition = 'spicy'",
    )
    .fetch_all(&state.db)
    .await
    .unwrap();
    rated_game_in(&app, "spicy", &alice, &bob).await;
    for (player, after) in first_after {
        let second: f64 = sqlx::query_scalar(
            "select rating_before from rating_history
             where player_id = ?1 and edition = 'spicy' order by rating_before != ?2 limit 1",
        )
        .bind(&player)
        .bind(after)
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert!(
            (second - after).abs() < 1e-9,
            "the second spicy game began at {second}, not at the spicy rating {after}"
        );
    }
}

#[tokio::test]
async fn the_stats_read_takes_the_latest_updated_editions_rating_and_sums_the_games() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = register_player(app.clone(), "Alice").await;
    let bob = register_player(app.clone(), "Bob").await;
    rated_game_in(&app, "spicy", &alice, &bob).await;
    rated_game_in(&app, "official", &bob, &alice).await;

    let ratings = rows(&state, &alice.player_id).await;
    assert_eq!(ratings.len(), 2, "{ratings:?}");
    let in_edition = |name: &str| ratings.iter().find(|row| row.0 == name).unwrap().1;
    assert!(
        (in_edition("official") - in_edition("spicy")).abs() > 1e-6,
        "the two editions hold different ratings: {ratings:?}"
    );

    // Whichever edition was updated last is the one read, in either order.
    for (later, earlier) in [("official", "spicy"), ("spicy", "official")] {
        for (edition, at) in [(earlier, 100), (later, 200)] {
            sqlx::query("update player_ratings set updated_at = ?1 where edition = ?2")
                .bind(at)
                .bind(edition)
                .execute(&state.db)
                .await
                .unwrap();
        }
        let stats = stats::get_subject_stats(&state.db, "player", &alice.player_id)
            .await
            .unwrap();
        assert!(
            (stats.rating - in_edition(later)).abs() < 1e-9,
            "{later} was updated last: {}",
            stats.rating
        );
        assert_eq!(stats.games_rated, 2, "the games of both editions");
    }
}

/// A rating is one for each edition, so a point and a stats read say which
/// (R20 question 1): the history route returns every edition's points, oldest
/// first, each labelled, and the stats read names the edition its rating is in.
#[tokio::test]
async fn the_routes_label_each_rating_point_and_the_stats_rating_with_its_edition() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = register_player(app.clone(), "Alice").await;
    let bob = register_player(app.clone(), "Bob").await;
    let unrated = register_player(app.clone(), "Cleo").await;
    let first = rated_game_in(&app, "spicy", &alice, &bob).await;
    let second = rated_game_in(&app, "official", &bob, &alice).await;
    // The points' times, as they would be for games a day apart.
    for (game, at) in [(&first, 100), (&second, 200)] {
        sqlx::query("update rating_history set created_at = ?1 where game_id = ?2")
            .bind(at)
            .bind(game)
            .execute(&state.db)
            .await
            .unwrap();
    }
    sqlx::query(
        "update player_ratings set updated_at = case edition when 'spicy' then 100 else 200 end",
    )
    .execute(&state.db)
    .await
    .unwrap();

    let token = &alice.session_token;
    let history: Vec<api::RatingPointDto> = read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            &format!("/players/{}/rating-history", alice.player_id),
            Some(token),
        )
        .await,
    )
    .await;
    let seen: Vec<(&str, Option<&str>)> = history
        .iter()
        .map(|point| (point.edition.as_str(), point.game_id.as_deref()))
        .collect();
    assert_eq!(
        seen,
        [
            ("spicy", Some(first.as_str())),
            ("official", Some(second.as_str()))
        ],
        "every edition, oldest first"
    );

    // What each game changed, as stored: the rating before it and after it.
    for point in &history {
        let stored: (f64, f64) = sqlx::query_as(
            "select rating_before, rating_after from rating_history
             where player_id = ?1 and game_id = ?2",
        )
        .bind(&alice.player_id)
        .bind(&point.game_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_ne!(stored.0, stored.1, "each game moved the rating");
        assert_eq!(
            (point.rating_before, point.rating_after),
            (Some(stored.0), stored.1)
        );
    }

    let stats: api::PlayerStatsDto = read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            &format!("/players/{}/stats", alice.player_id),
            Some(token),
        )
        .await,
    )
    .await;
    assert_eq!(stats.edition, "official", "the one last rated");
    let official = rows(&state, &alice.player_id)
        .await
        .into_iter()
        .find(|row| row.0 == "official")
        .unwrap();
    assert!((stats.rating - official.1).abs() < 1e-9);

    // An account never rated reads 1500 and names no edition.
    let stats: api::PlayerStatsDto = read_json(
        send_empty_auth(
            app,
            Method::GET,
            &format!("/players/{}/stats", unrated.player_id),
            Some(token),
        )
        .await,
    )
    .await;
    assert_eq!((stats.rating, stats.edition.as_str()), (1500.0, ""));
}
