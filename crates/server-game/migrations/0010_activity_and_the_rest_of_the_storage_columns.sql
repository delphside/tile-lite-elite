-- The rest of 71-08's *Database* table that 0009 does not build, and the column
-- RET-3 reads (delphside/tile-lite-elite#268; the design authority's answers of
-- 2026-12-14, R20 question 4 and *Ruling 4, widened*). **Additive**: tables and
-- columns only, with defaults, and no existing row changes but the backfill of
-- `games.last_activity_at`.
--
-- Only `games.last_activity_at` is read and written by code, by the game's save
-- (`persistence::save_game_logged`). `players.stats_private`, `push_subscriptions`,
-- `notification_preferences` and the invited-address index have no reader yet:
-- they are here because every schema change the project needs ships in 1.0.0
-- (D64), so #270, #271 and #272 add none.

-- When RET-3's countdown last had activity on the game: a seat added,
-- withdrawn, reordered, accepted, declined or claimed, or a keep on a waiting
-- game. Never a chat, a hide, a rename or a reminder. An existing game starts
-- at its creation.
alter table games add column last_activity_at integer not null default 0;
update games set last_activity_at = created_at;

-- Whether the player's stats and rating history are hidden from others (RATE-5).
alter table players add column stats_private integer not null default 0;

-- One row for each device a player has allowed Web Push on; a send answered 404
-- or 410 deletes it.
create table push_subscriptions (
    id text primary key,
    player_id text not null references players (id) on delete cascade,
    endpoint text not null unique,
    p256dh text not null,
    auth text not null,
    created_at integer not null
);
-- Deleting a player deletes their subscriptions; without this index that is a
-- scan of the table for each player.
create index idx_push_subscriptions_player_id on push_subscriptions (player_id);

-- A missing row means the event kind's default, so a new kind needs no migration.
create table notification_preferences (
    player_id text not null references players (id) on delete cascade,
    event_kind text not null,
    enabled integer not null,
    primary key (player_id, event_kind)
);

-- Serves the pass on verification: the open invitations sent to an address that
-- no account has taken yet.
create index idx_game_invitations_invited_email on game_invitations (invited_email)
    where invited_email is not null and invited_player_id is null and status = 'pending';
