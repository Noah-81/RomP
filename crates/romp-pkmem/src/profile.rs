use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::{Console, GameId, Generation};

/// A guest address or an address calculated by reading a guest pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AddressExpr {
    Fixed {
        address: u32,
    },
    Pointer {
        address: u32,
        /// Signed byte offset applied to the pointer value after reading it.
        offset: i32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamOffsets {
    pub count: Option<AddressExpr>,
    /// Start of the records or of a table of pointers to the records.
    pub members: AddressExpr,
    /// Distance in bytes between consecutive records or pointer entries.
    pub stride: NonZeroU32,
    /// When present, dereference each entry and add this signed byte offset.
    pub member_pointer_offset: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BattleOffsets {
    pub active: Option<AddressExpr>,
    pub trainer: Option<AddressExpr>,
    pub player: Option<TeamOffsets>,
    pub opponents: Option<TeamOffsets>,
    pub map: Option<AddressExpr>,
    pub parent_map: Option<AddressExpr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveOffsets {
    /// Base of the save block in guest memory. When absent, offsets are relative to the file.
    pub base: Option<AddressExpr>,
    pub party_count: Option<u32>,
    pub party: Option<u32>,
    pub map: Option<u32>,
    pub parent_map: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameProfile {
    pub game: GameId,
    pub team: Option<TeamOffsets>,
    pub battle: Option<BattleOffsets>,
    pub save: Option<SaveOffsets>,
}

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("invalid TOML profile: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("invalid JSON profile: {0}")]
    Json(#[from] serde_json::Error),
    #[error("game code is empty")]
    EmptyGameCode,
    #[error("generation {generation:?} is incompatible with console {console:?}")]
    IncompatibleConsole {
        generation: Generation,
        console: Console,
    },
    #[error("profile must describe at least one team, battle, or save layout")]
    MissingLayout,
}

impl GameProfile {
    pub fn from_toml(input: &str) -> Result<Self, ProfileError> {
        let profile: Self = toml::from_str(input)?;
        profile.validate()?;
        Ok(profile)
    }

    pub fn from_json(input: &str) -> Result<Self, ProfileError> {
        let profile: Self = serde_json::from_str(input)?;
        profile.validate()?;
        Ok(profile)
    }

    /// Checks the game metadata and layout presence after direct construction or deserialization.
    pub fn validate(&self) -> Result<(), ProfileError> {
        let GameId {
            generation,
            console,
            ref code,
            ..
        } = self.game;
        if code.trim().is_empty() {
            return Err(ProfileError::EmptyGameCode);
        }
        if !matches!(
            (generation, console),
            (
                Generation::Gen1 | Generation::Gen2,
                Console::Gb | Console::Gbc
            ) | (Generation::Gen3, Console::Gba)
                | (Generation::Gen4 | Generation::Gen5, Console::Nds)
                | (Generation::Gen6 | Generation::Gen7, Console::ThreeDs)
        ) {
            return Err(ProfileError::IncompatibleConsole {
                generation,
                console,
            });
        }
        if self.team.is_none() && self.battle.is_none() && self.save.is_none() {
            return Err(ProfileError::MissingLayout);
        }
        Ok(())
    }
}
