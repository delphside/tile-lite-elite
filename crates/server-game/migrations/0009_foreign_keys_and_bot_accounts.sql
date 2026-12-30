-- Foreign keys, the rating key and the bots' accounts (71-08, *Migration*;
-- delphside/tile-lite-elite#253, #66; design authority, 2026-12-13).
--
-- **This migration is not additive and it deletes every game.** Users, their
-- sessions, ratings and rating history are kept: they belong to the player and
-- not to the game. Games are deleted rather than migrated, and the
-- `schema_version` in `snapshot_json` is what makes this the last time
-- (71-08, *So that this is the last deletion*).
--
-- **One file, in the transaction sqlx gives it, with no `-- no-transaction`.**
-- It renames each table it rebuilds to `*_old`, creates the new one, copies the
-- rows and drops the old table. Three things make that safe with foreign keys
-- on:
--
--   1. Every rename comes before any new table is created. No table declares a
--      foreign key until this file, so a rename rewrites no reference; once a
--      new table points at `players`, renaming `players` would rewrite it.
--   2. Parents are created and copied first, so each copy is checked by the
--      foreign keys as it happens. `games` is not rebuilt: it gains no foreign
--      key and none of its columns change, so it is emptied in place. The
--      children point at it, and nothing keyed to a game is copied.
--   3. Old indexes keep their names when their table is renamed, so they are
--      dropped first and the new ones are created once the `*_old` tables are
--      gone.
--
-- `engine_profiles`, `database_size_history` and `_sqlx_migrations` stay as
-- they are, with their rows.
--
-- **What it does not build.** 71-08's *Database* table lists columns and tables
-- no code reads or writes yet. `games.version` and its siblings, and the seat's
-- `state`, `invitation_id` and `hidden_by_player`, are not columns at all: they
-- stay in `snapshot_json`. What comes in the migration after this one, 0010, is
-- `games.last_activity_at`, `players.stats_private`, `push_subscriptions`,
-- `notification_preferences` and the invited-address index. It keeps
-- `game_events` as 0008 made it, with `kind` and `payload_json`.
--
-- **A string a migration cannot raise.** SQLite's `raise()` takes only a
-- literal, so a refusal that must name the account or the object uses
-- `json_extract` with a path built from the name: the error it raises quotes
-- the path.

-- Refuse a trigger or a view: a rename would rewrite it, and nothing in this
-- schema has ever had one.
select json_extract('{}', 'migration 0009 refused: the ' || type || ' ' || name
    || ' would be rewritten by it')
from sqlite_schema
where type in ('trigger', 'view')
limit 1;

-- Refuse a player already holding a bot's display name: one that ends in a space
-- and `(bot)`, in any case and with trailing spaces. Their account would read as
-- a bot's, with an address and a password. Renaming a real player is the
-- owner's decision, so the migration stops before it commits.
select json_extract('{}', 'migration 0009 refused: the account ' || display_name
    || ' (' || id || ') holds a bot name')
from players
where lower(rtrim(display_name)) like '% (bot)'
limit 1;

drop index idx_sessions_token_hash;
drop index idx_sessions_expires_at;
drop index idx_sessions_last_seen_at;
drop index idx_game_invitations_game_id;
drop index idx_game_invitations_invited_player_id;
drop index idx_game_messages_game_id;
drop index idx_rating_history_subject_created_at;
drop index idx_players_display_name_folded;
drop index idx_game_events_version;

alter table players rename to players_old;
alter table sessions rename to sessions_old;
alter table password_reset_tokens rename to password_reset_tokens_old;
alter table player_ratings rename to player_ratings_old;
alter table rating_history rename to rating_history_old;
alter table game_participants rename to game_participants_old;
alter table game_moves rename to game_moves_old;
alter table game_messages rename to game_messages_old;
alter table game_invitations rename to game_invitations_old;
alter table game_events rename to game_events_old;

-- Every game is deleted, and with it every row keyed to a game (none of those
-- is copied below).
delete from games;

-- ---- Parents ---------------------------------------------------------------

-- `email` and `password_hash` are nullable because a bot's account has neither.
-- The rule that an account is a human with both or a bot with neither is
-- Rust's, not a check here (71-09).
create table players (
    id text primary key,
    display_name text not null unique,
    email text,
    email_verification_code_hash text,
    email_verification_sent_at integer,
    email_verified_at integer,
    password_hash text,
    created_at integer not null,
    updated_at integer not null,
    last_seen_at integer,
    preferences_json text,
    display_name_folded text
);
create unique index idx_players_display_name_folded on players (display_name_folded);

insert into players (
    id, display_name, email, email_verification_code_hash,
    email_verification_sent_at, email_verified_at, password_hash, created_at,
    updated_at, last_seen_at, preferences_json, display_name_folded
)
select id, display_name, email, email_verification_code_hash,
    email_verification_sent_at, email_verified_at, password_hash, created_at,
    updated_at, last_seen_at, preferences_json, display_name_folded
from players_old;

-- One account for each engine that has rating rows, named `<engine> (bot)`
-- (71-09, *A bot account's `players` row*): the listed bot finds it by that
-- name. It has no address and no password. Its identifier is a random UUID, as
-- a person's is. Created before the rating tables are copied, which move each
-- engine's rows to it.
insert into players (
    id, display_name, display_name_folded, created_at, updated_at
)
select
    lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) || '-4'
        || substr(lower(hex(randomblob(2))), 2) || '-'
        || substr('89ab', 1 + (abs(random()) % 4), 1)
        || substr(lower(hex(randomblob(2))), 2) || '-' || lower(hex(randomblob(6))),
    engine || ' (bot)', lower(engine || ' (bot)'),
    cast(strftime('%s', 'now') as integer), cast(strftime('%s', 'now') as integer)
from (
    select subject_id as engine from player_ratings_old where subject_kind = 'engine'
    union
    select subject_id from rating_history_old where subject_kind = 'engine'
);

-- ---- Children of players ---------------------------------------------------

create table sessions (
    id text primary key,
    player_id text not null references players (id) on delete cascade,
    token_hash text,
    created_at integer not null,
    last_seen_at integer not null,
    expires_at integer,
    stay_logged_in integer not null default 0
);
create index idx_sessions_token_hash on sessions (token_hash);
create index idx_sessions_expires_at on sessions (expires_at);
create index idx_sessions_last_seen_at on sessions (last_seen_at);

insert into sessions (
    id, player_id, token_hash, created_at, last_seen_at, expires_at, stay_logged_in
)
select id, player_id, token_hash, created_at, last_seen_at, expires_at, stay_logged_in
from sessions_old;

-- Not copied: a token is short-lived, so a player with one pending asks for
-- another.
create table password_reset_tokens (
    id text primary key,
    player_id text not null references players (id) on delete cascade,
    token_hash text not null,
    created_at integer not null,
    expires_at integer not null,
    consumed_at integer
);

-- The rating's key is the account and the edition (`games.variant`), so a bot
-- is rated like anybody else. Every existing row becomes the `official`
-- edition's (English, International); the other editions start at 1500, which is
-- no row.
--
-- A `player` row whose account is gone is not copied, here or in the history
-- below: before 0.4.11, deleting an account left them behind, and DEL-7 says
-- they go with it. Any other row this file copies that names no account stops
-- the migration.
create table player_ratings (
    player_id text not null references players (id) on delete cascade,
    edition text not null,
    rating real not null default 1500,
    games_rated integer not null default 0,
    updated_at integer not null,
    primary key (player_id, edition)
);

insert into player_ratings (player_id, edition, rating, games_rated, updated_at)
select
    case old.subject_kind when 'engine' then bot.id else old.subject_id end,
    'official', old.rating, old.games_rated, old.updated_at
from player_ratings_old old
left join players bot
    on old.subject_kind = 'engine' and bot.display_name = old.subject_id || ' (bot)'
where old.subject_kind <> 'player' or old.subject_id in (select id from players);

-- A point outlives its game: `game_id` is null once the game is deleted (#66),
-- and is null for every row copied, because every game is deleted.
create table rating_history (
    id text primary key,
    player_id text not null references players (id) on delete cascade,
    edition text not null,
    game_id text references games (id) on delete set null,
    rating_before real not null,
    rating_after real not null,
    created_at integer not null
);
create index idx_rating_history_player_edition_created_at
    on rating_history (player_id, edition, created_at);
-- Deleting a game sets `game_id` to null on its points: without this index that
-- is a scan of the whole table for each game.
create index idx_rating_history_game_id on rating_history (game_id);

insert into rating_history (
    id, player_id, edition, game_id, rating_before, rating_after, created_at
)
select old.id,
    case old.subject_kind when 'engine' then bot.id else old.subject_id end,
    'official', null, old.rating_before, old.rating_after, old.created_at
from rating_history_old old
left join players bot
    on old.subject_kind = 'engine' and bot.display_name = old.subject_id || ' (bot)'
where old.subject_kind <> 'player' or old.subject_id in (select id from players);

-- ---- Children of games (nothing is copied) ---------------------------------

-- A seat is keyed by its id, which the start never changes. Its kind, its name
-- and its engine are not here: the seat names its account, and what a bot is
-- comes from that account.
create table game_participants (
    game_id text not null references games (id) on delete cascade,
    seat_id integer not null,
    seat_number integer not null,
    player_id text references players (id) on delete set null,
    score integer not null default 0,
    joined_at integer not null,
    outcome text,
    bingo_count integer not null default 0,
    primary key (game_id, seat_id)
);

create table game_moves (
    id text primary key,
    game_id text not null references games (id) on delete cascade,
    move_number integer not null,
    seat_number integer not null,
    move_type text not null,
    payload_json text not null,
    score_delta integer not null default 0,
    created_at integer not null,
    unique (game_id, move_number)
);

create table game_messages (
    id text primary key,
    game_id text not null references games (id) on delete cascade,
    player_id text references players (id) on delete set null,
    body text not null,
    created_at integer not null
);
create index idx_game_messages_game_id on game_messages (game_id);

create table game_invitations (
    id text primary key,
    game_id text not null references games (id) on delete cascade,
    invited_player_id text references players (id) on delete cascade,
    inviting_player_id text not null references players (id) on delete cascade,
    seat_id integer not null,
    status text not null,
    created_at integer not null,
    responded_at integer,
    invited_email text
);
create index idx_game_invitations_game_id on game_invitations (game_id);
create index idx_game_invitations_invited_player_id on game_invitations (invited_player_id);

-- `actor_id` names no foreign key: an administrator's change has the
-- administrator as its actor, and the administrator is not an account.
create table game_events (
    game_id text not null references games (id) on delete cascade,
    seq integer not null,
    version integer not null,
    kind text not null,
    actor_id text,
    payload_json text not null,
    created_at integer not null,
    primary key (game_id, seq)
);
create unique index idx_game_events_version
    on game_events (game_id, version)
    where kind not in ('seat_hidden', 'reminder_sent');

-- ---- Done with the old tables ----------------------------------------------

drop table game_events_old;
drop table game_invitations_old;
drop table game_messages_old;
drop table game_moves_old;
drop table game_participants_old;
drop table rating_history_old;
drop table player_ratings_old;
drop table password_reset_tokens_old;
drop table sessions_old;
drop table players_old;

-- The check that decides whether the migration commits: `pragma foreign_key_check`
-- only reports, and a constraint on a count refuses. A violation fails the file,
-- so sqlx rolls the whole of it back.
create temp table fk_ok (n integer check (n = 0));
insert into fk_ok select count(*) from pragma_foreign_key_check;
drop table fk_ok;
