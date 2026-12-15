use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Generation {
    Gen1,
    Gen2,
    Gen3,
    Gen4,
    Gen5,
    Gen6,
    Gen7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Console {
    Gb,
    Gbc,
    Gba,
    Nds,
    #[serde(rename = "3ds")]
    ThreeDs,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameId {
    pub generation: Generation,
    pub console: Console,
    /// Cartridge code, title ID, or a stable identifier for games without either.
    pub code: String,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    LiveMemory,
    SaveFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// The source was identified by a heuristic.
    Inferred,
    /// The source was identified and the decoded data was validated.
    Verified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PokemonSnapshot {
    /// National Pokédex number, independent of the game's internal species index.
    pub species: u16,
    pub form: Option<u8>,
    pub level: Option<u8>,
    pub nickname: Option<String>,
    /// Personality value, introduced in Gen 3.
    pub pid: Option<u32>,
    pub ability: Option<u16>,
    pub current_hp: Option<u16>,
    pub max_hp: Option<u16>,
    pub shiny: Option<bool>,
    pub is_egg: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamSnapshot {
    pub game: GameId,
    pub source: SourceKind,
    pub confidence: Confidence,
    /// Occupied party slots in game order.
    pub members: Vec<PokemonSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncounterSnapshot {
    pub game: GameId,
    pub source: SourceKind,
    pub confidence: Confidence,
    /// Game-specific map or zone at the start of the encounter.
    pub map: Option<u16>,
    pub parent_map: Option<u16>,
    /// Opponents seen when the encounter started, in game order.
    pub opponents: Vec<PokemonSnapshot>,
}
