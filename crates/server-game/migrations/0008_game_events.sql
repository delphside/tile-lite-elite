-- The game log: one row for each change a game has had, in the order it
-- happened (71-03, *One version, moved in one place*; 71-08, *Database*).
--
-- **Additive, and it declares no foreign key.** The destructive migration that
-- rebuilds the tables (one file, later in the same release) renames this table
-- aside with the rest and rebuilds it with its foreign key; a foreign key here
-- would be rewritten by the rename of `games` and the drop of `games_old`
-- would cascade. Until then `persistence::delete_game` deletes a game's rows
-- by hand, as it does for every other table.
--
-- A row is written once, in the transaction that saves the game it describes,
-- and removed only with that game (RET-1).
--
-- `seq` is the log's own per-game sequence, 1 for the first row. `version` is
-- the game's version once the change was made: a hide and a reminder log a row
-- without moving it, so it repeats on those rows and `seq` does not.
-- `kind` is the event's tag (the `kind` of `GameEventDto`, snake case) and
-- `payload_json` the event as `GameEventDto` serialises it.
-- `actor_id` is who made the change: the account that sent the message, the
-- administrator for an administrator's, null for the server's own.
create table game_events (
    game_id text not null,
    seq integer not null,
    version integer not null,
    kind text not null,
    actor_id text,
    payload_json text not null,
    created_at integer not null,
    primary key (game_id, seq)
);

-- The database refuses an event written twice: two rows of a game cannot hold
-- the same version unless neither moved it.
create unique index idx_game_events_version
    on game_events (game_id, version)
    where kind not in ('seat_hidden', 'reminder_sent');
