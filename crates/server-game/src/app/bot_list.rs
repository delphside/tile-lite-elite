//! **The bots the server runs** (71-06b, *The bots the server runs*): the list
//! `TILE_LITE_ELITE_BOTS` names, resolved at start-up into the accounts the
//! bots play as. Each listed bot is one account (a row of `players` with no
//! address and no password, [`persistence::Credentials::Bot`]) playing one
//! engine at one level, so its rating is one strength's, for each edition.
//!
//! **The setting.** Entries are separated by `;`. An entry is
//!
//! ```text
//! ACCOUNT                  greedy-v1 (bot)
//! ACCOUNT=ENGINE           greedy-v1 (bot)=greedy-v1
//! ACCOUNT=ENGINE:LEVEL     greedy-v1 (bot)=greedy-v1:1
//! ```
//!
//! where `ACCOUNT` is the account's display name, which ends in a space and
//! `(bot)`, `ENGINE` is the engine's id (the account's name without its suffix
//! when it is left out, which is how the migration names an engine's account)
//! and `LEVEL` is a level of that engine (its default when it is left out).
//!
//! **Unset, the list is every engine this build carries, at its default
//! level**, and the server makes the account of any of them that does not exist
//! yet: a database that has never rated an engine has no account to find. A
//! list that is set must name accounts that exist, an engine this build carries
//! and a level that engine has, or [`BotList::resolve`] refuses it and the
//! server does not start (G4).

use engine_core::Level;
use game_wire::PlayerId;

use crate::game_state::EngineRegistry;
use crate::persistence;

/// The name of the setting, which every refusal names.
pub const BOTS_SETTING: &str = "TILE_LITE_ELITE_BOTS";

/// One listed bot: the account it plays as, and what plays it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedBot {
    pub account: PlayerId,
    pub display_name: String,
    pub engine_id: String,
    /// The level it plays at: the list's, else the engine's default.
    pub level: Level,
}

impl ListedBot {
    /// What a game's creator names to seat this bot: the account's name without
    /// its ` (bot)`, which is the engine's id for the account the migration
    /// makes.
    pub fn key(&self) -> String {
        crate::display_name::fold_display_name(
            persistence::bot_name_stem(&self.display_name).unwrap_or(&self.display_name),
        )
    }
}

/// Why the bot list is refused: each says which entry and names the setting.
#[derive(Debug)]
pub enum BotListError {
    /// An entry that is not `ACCOUNT[=ENGINE[:LEVEL]]` with a bot's name.
    Malformed {
        entry: String,
    },
    /// No account has the name.
    UnknownAccount {
        name: String,
    },
    /// This build carries no such engine.
    UnknownEngine {
        name: String,
        engine: String,
    },
    /// The engine has no such level.
    LevelOutOfRange {
        name: String,
        engine: String,
        level: u8,
        max: u8,
    },
    /// The account the bot would play as has the name but is a person's, by
    /// its credentials: a name never makes a row a bot's.
    NotABot {
        name: String,
    },
    /// The same account twice: two listings of one account would play one seat
    /// twice.
    Duplicate {
        name: String,
    },
    Database(sqlx::Error),
}

impl std::fmt::Display for BotListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed { entry } => write!(
                f,
                "{BOTS_SETTING}: the entry '{entry}' is not 'ACCOUNT', 'ACCOUNT=ENGINE' or \
                 'ACCOUNT=ENGINE:LEVEL' with an account name that ends in ' (bot)'"
            ),
            Self::UnknownAccount { name } => {
                write!(f, "{BOTS_SETTING}: there is no account named '{name}'")
            }
            Self::NotABot { name } => write!(
                f,
                "{BOTS_SETTING}: the account named '{name}' is a person's, not a bot's"
            ),
            Self::UnknownEngine { name, engine } => write!(
                f,
                "{BOTS_SETTING}: '{name}' names the engine '{engine}', which this build does not carry"
            ),
            Self::LevelOutOfRange {
                name,
                engine,
                level,
                max,
            } => write!(
                f,
                "{BOTS_SETTING}: '{name}' asks the engine '{engine}' for level {level}, \
                 which is outside 1 to {max}"
            ),
            Self::Duplicate { name } => {
                write!(f, "{BOTS_SETTING}: '{name}' is listed more than once")
            }
            Self::Database(error) => {
                write!(f, "{BOTS_SETTING}: the accounts could not be read: {error}")
            }
        }
    }
}

impl std::error::Error for BotListError {}

impl From<sqlx::Error> for BotListError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// The bots the server runs, each with its account.
#[derive(Debug, Clone, Default)]
pub struct BotList {
    bots: Vec<ListedBot>,
}

/// One entry of the setting, parsed and not yet looked up.
struct Entry {
    name: String,
    engine: String,
    level: Option<u8>,
}

fn parse_entry(raw: &str) -> Result<Entry, BotListError> {
    let malformed = || BotListError::Malformed {
        entry: raw.trim().to_string(),
    };
    let raw = raw.trim();
    let (name, tail) = match raw.rsplit_once('=') {
        Some((name, tail)) => (name.trim(), Some(tail.trim())),
        None => (raw, None),
    };
    // A bot's account is named as `bot_name_stem` reads it: a name that only
    // looks like one (`is_bot_display_name`) names no account of a listed bot.
    let stem = persistence::bot_name_stem(name).ok_or_else(malformed)?;
    let (engine, level) = match tail {
        None => (stem.to_string(), None),
        Some(tail) => match tail.split_once(':') {
            Some((engine, level)) => (
                engine.trim().to_string(),
                Some(level.trim().parse::<u8>().map_err(|_| malformed())?),
            ),
            None => (tail.to_string(), None),
        },
    };
    if engine.is_empty() {
        return Err(malformed());
    }
    Ok(Entry {
        name: name.to_string(),
        engine,
        level,
    })
}

impl BotList {
    /// Resolves the setting's value against the accounts and the engines this
    /// build carries. `None` is the setting unset: every engine at its default
    /// level, its account made where it is missing.
    pub async fn resolve(
        setting: Option<&str>,
        db: &sqlx::Pool<sqlx::Sqlite>,
        engines: &EngineRegistry,
    ) -> Result<Self, BotListError> {
        let Some(setting) = setting.filter(|value| !value.trim().is_empty()) else {
            return Self::every_engine(db, engines).await;
        };
        let mut bots: Vec<ListedBot> = Vec::new();
        for raw in setting.split(';').filter(|raw| !raw.trim().is_empty()) {
            let entry = parse_entry(raw)?;
            let engine =
                engines
                    .find(&entry.engine)
                    .ok_or_else(|| BotListError::UnknownEngine {
                        name: entry.name.clone(),
                        engine: entry.engine.clone(),
                    })?;
            let level =
                match entry.level {
                    None => engine.default_level(),
                    Some(asked) => engine_core::check_level(Level(asked), engine.max_level())
                        .map_err(|_| BotListError::LevelOutOfRange {
                            name: entry.name.clone(),
                            engine: entry.engine.clone(),
                            level: asked,
                            max: engine.max_level().0,
                        })?,
                };
            let account = persistence::get_player_by_name(db, &entry.name)
                .await?
                .filter(persistence::PlayerRecord::is_bot)
                .ok_or_else(|| BotListError::UnknownAccount {
                    name: entry.name.clone(),
                })?;
            if bots.iter().any(|listed| listed.account.0 == account.id) {
                return Err(BotListError::Duplicate { name: entry.name });
            }
            bots.push(ListedBot {
                account: PlayerId(account.id),
                display_name: account.display_name,
                engine_id: entry.engine,
                level,
            });
        }
        Ok(Self { bots })
    }

    /// Every engine the build carries at its default level, each under the
    /// account the migration names `<engine> (bot)`, made here where there is
    /// none.
    async fn every_engine(
        db: &sqlx::Pool<sqlx::Sqlite>,
        engines: &EngineRegistry,
    ) -> Result<Self, BotListError> {
        let mut bots = Vec::new();
        for engine in &engines.engines {
            let id = engine.metadata().id.clone();
            let name = persistence::bot_display_name(&id);
            let account = match persistence::get_player_by_name(db, &name).await? {
                // Found by its name, but by its credentials a person's: the
                // name is no proof of a bot.
                Some(account) if !account.is_bot() => {
                    return Err(BotListError::NotABot { name });
                }
                Some(account) => account,
                None => {
                    persistence::create_bot_player(db, &uuid::Uuid::new_v4().to_string(), &name)
                        .await?
                }
            };
            bots.push(ListedBot {
                account: PlayerId(account.id),
                display_name: account.display_name,
                engine_id: id,
                level: engine.default_level(),
            });
        }
        Ok(Self { bots })
    }

    /// The listed bot an account is, if it is one.
    pub fn by_account(&self, account: &str) -> Option<&ListedBot> {
        self.bots.iter().find(|bot| bot.account.0 == account)
    }

    /// **The one resolution of a bot seat's name, for both routes that seat a
    /// bot** (`POST /games` and a game's `SeatAdded` message): by account id
    /// first, else by [`Self::named`].
    pub fn find_for_seat(&self, name: &str) -> Option<&ListedBot> {
        self.by_account(name).or_else(|| self.named(name))
    }

    /// The listed bot a seat's request names: by its key first (the account's
    /// name without ` (bot)`), else the first that plays the engine of that
    /// id.
    pub fn named(&self, name: &str) -> Option<&ListedBot> {
        let folded = crate::display_name::fold_display_name(name.trim());
        self.bots
            .iter()
            .find(|bot| bot.key() == folded)
            .or_else(|| self.bots.iter().find(|bot| bot.engine_id == name))
    }

    /// Whether the account is a listed bot's.
    pub fn lists(&self, account: &str) -> bool {
        self.by_account(account).is_some()
    }

    pub fn bots(&self) -> &[ListedBot] {
        &self.bots
    }
}
