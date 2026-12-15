use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The `AppMsg::FastForward` speed that runs the game as fast as the computer allows.
pub const FAST_FORWARD_UNLIMITED: u8 = u8::MAX;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PadState {
    pub buttons: u16,
    pub axes: [i16; 6],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AppMsg {
    Pad {
        port: u8,
        state: PadState,
    },
    Pointer {
        x: i16,
        y: i16,
        pressed: bool,
    },
    Mouse {
        dx: i16,
        dy: i16,
        buttons: u8,
    },
    PortDevice {
        port: u8,
        device: u32,
    },
    Key {
        code: u32,
        character: u32,
        modifiers: u16,
        down: bool,
    },
    Pause(bool),
    /// Plays the game faster than normal: 0 for normal speed, n for n times normal speed, and
    /// `FAST_FORWARD_UNLIMITED` for as fast as the computer allows.
    FastForward(u8),
    Volume(u8),
    SaveSlot(u8),
    LoadSlot(u8),
    Shutdown,
    Reset,
    /// Puts in the game's disc with this index, counting from 0.
    ChangeDisc(u32),
    /// Signs in to RetroAchievements and starts tracking the loaded game.
    Achievements {
        username: String,
        token: String,
        hardcore: bool,
        console_id: u32,
        /// RomM's RetroAchievements hash for the game, which spares hashing disc images.
        hash: Option<String>,
    },
    ListAchievements,
    /// The answer to an `AchievementsRequest`, fetched by the app.
    AchievementsResponse {
        id: u64,
        status: i32,
        body: Vec<u8>,
    },
    WatchNuzlocke(NuzlockeLayouts),
    /// Changes a core option while the game runs. The runner applies it through the usual
    /// libretro variable update, so the core re-reads it on its next frame; no restart.
    SetOption {
        key: String,
        value: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NuzlockeLayouts {
    #[serde(rename = "jeux")]
    pub games: BTreeMap<String, NuzlockeLayout>,
    #[serde(rename = "familles")]
    pub families: BTreeMap<String, NuzlockeLayout>,
    /// 3DS games, keyed by their 16-hex-digit title id. `default` keeps older
    /// jeux_direct.json files (without this key) loadable; older runners deserialize the
    /// postcard message into the two fields they know and ignore the rest.
    #[serde(rename = "jeux_3ds", default)]
    pub games_3ds: BTreeMap<String, NuzlockeLayout3ds>,
}

/// A 3DS game's live-team candidates: the title id is known only at run time, so the
/// runner gets candidate addresses for the party's first object and tries them in RAM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NuzlockeLayout3ds {
    #[serde(rename = "jeu")]
    pub game: String,
    pub gen: u8,
    #[serde(rename = "equipes")]
    pub teams: Vec<u32>,
    pub verifie: bool,
    /// The in-battle structure, for live HP during battles. `default` keeps older
    /// jeux_direct.json files (without this field) loadable; older runners ignore the
    /// unknown field in newer files.
    #[serde(rename = "combat", default)]
    pub battle: Option<NuzlockeBattle3ds>,
    /// The current zone's u16 virtual address, for wild encounters. `default` keeps older
    /// jeux_direct.json files loadable; older runners ignore the unknown field.
    #[serde(rename = "zone", default)]
    pub zone: Option<u32>,
    /// Gen 7 only: the battle type byte's address, 0 for a wild battle. Same compatibility.
    #[serde(rename = "type_combat", default)]
    pub type_combat: Option<u32>,
}

/// Where a Gen 6/7 battle keeps its battlers in clear text: `bases` battle bases (wild then
/// trainer in Gen 6, a single shared base in Gen 7), each read as `blocks` blocks of `stride`
/// bytes with { u16 species +4, u16 max HP +6, u16 HP +8, u8 level +0x10, u8 slot +0x11
/// (0-5 the player's side) }. Gen 7 also has two flags, because the last battle stays in
/// memory: `in_battle` must be non-zero while a battle runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NuzlockeBattle3ds {
    pub bases: Vec<u32>,
    #[serde(rename = "pas")]
    pub stride: u32,
    #[serde(rename = "blocs")]
    pub blocks: u32,
    #[serde(rename = "en_combat", default)]
    pub in_battle: Option<u32>,
    #[serde(rename = "combat_dresseur", default)]
    pub trainer_flag: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NuzlockeLayout {
    pub gen: u8,
    #[serde(rename = "pointeur")]
    pub pointer: Option<u32>,
    #[serde(rename = "decalage")]
    pub offset: Option<u32>,
    #[serde(rename = "equipe")]
    pub team: u32,
    #[serde(rename = "combat")]
    pub battle_status: Option<u32>,
    #[serde(rename = "equipe_combat")]
    pub battle_team: Option<u32>,
    #[serde(rename = "adversaire")]
    pub opponent: Option<u32>,
    #[serde(rename = "dresseur_adverse")]
    pub opponent_trainer: Option<u32>,
    #[serde(rename = "carte")]
    pub map: Option<u32>,
    #[serde(rename = "carte_parent")]
    pub parent_map: Option<u32>,
    /// Gen 5 only: the main battle data table (mainBattleDataPtr), whose first six u32
    /// point to the player's BattleMon structures while a battle signature is present.
    /// `default` keeps older jeux_direct.json files (without this field) loadable; older
    /// runners ignore the unknown field in newer files.
    #[serde(rename = "table_combat", default)]
    pub battle_table: Option<u32>,
}

/// One team member's species as read from the ROM itself (GBA hack follow-up):
/// the true national number and the true name, taken from the ROM's own tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EspeceRom {
    /// National number; 0 when it is not reliable (index past the ROM's
    /// trusted range, unknown index, placeholder slot).
    pub national: u16,
    /// Name read in the ROM; empty when unknown.
    pub nom: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NuzlockeTeam {
    pub code: String,
    pub bytes: Vec<u8>,
    /// True only when the team comes from a GBA hack whose party records are stored in
    /// clear text (CFRU format: Kanto Reforged, Unbound): the Atelier then answers a
    /// plain team follow-up, without the Nuzlocke mode. An unrecognized SHA-1 alone
    /// (randomized ROM with vanilla encrypted records) keeps hack = false.
    /// `default` is a safety net; app and runner always share the same
    /// version, so the field is present on the wire.
    #[serde(default)]
    pub hack: bool,
    /// Species read from the ROM, one entry per team record, in the same order as
    /// `bytes`' records. Empty when the ROM could not be analyzed or the game is not
    /// concerned (official ROM, GB/GBC, DS, 3DS). `default` is the same safety net.
    #[serde(default)]
    pub especes: Vec<EspeceRom>,
}

/// One wild opponent of a 3DS battle, as the Atelier's horde format wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NuzlockeAdversaire {
    pub national: u16,
    pub niveau: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NuzlockeEncounter {
    pub team: NuzlockeTeam,
    pub opponent: Vec<u8>,
    pub map: u16,
    pub parent_map: u16,
    /// 3DS only: the wild opponents as (national, level), one to five (a horde sends them
    /// all; a SOS battle sends only the first). When set, `opponent` stays empty and
    /// `map` is the zone number. `default` keeps older runners' messages (without this
    /// field) loadable; older apps ignore the unknown trailing field.
    #[serde(default)]
    pub adversaires: Option<Vec<NuzlockeAdversaire>>,
}

/// One achievement as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementInfo {
    pub id: u32,
    pub title: String,
    pub description: String,
    pub points: u32,
    pub badge_url: String,
    pub badge_locked_url: String,
    pub unlocked: bool,
    pub progress: String,
}

/// Something that happened while tracking achievements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AchievementEvent {
    SignedIn,
    SignInFailed(String),
    GameLoaded {
        title: String,
        achievements: u32,
    },
    GameUnavailable(String),
    Unlocked {
        id: u32,
        title: String,
        description: String,
        points: u32,
        badge_url: String,
    },
    Mastered,
    LeaderboardStarted {
        title: String,
        description: String,
    },
    LeaderboardFailed {
        title: String,
    },
    LeaderboardSubmitted {
        title: String,
        score: String,
    },
    Progress {
        title: String,
        badge_url: String,
        progress: String,
    },
    ProgressHidden,
    Tracker {
        id: u32,
        display: String,
    },
    TrackerHidden {
        id: u32,
    },
    Challenge {
        id: u32,
        badge_url: String,
    },
    ChallengeHidden {
        id: u32,
    },
    Offline,
    Online,
    Reset,
    ServerError(String),
    /// Hardcore was switched off for this session, and why.
    HardcoreOff(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RunnerMsg {
    Started {
        core_name: String,
        core_version: String,
        fps: f64,
        sample_rate: f64,
    },
    Controllers {
        ports: Vec<Vec<(String, u32)>>,
    },
    Rotation(u8),
    /// The game's discs, for cores that can change them, and the one that's in.
    Discs {
        count: u32,
        current: u32,
    },
    /// How hard a port's strong and weak motors rumble now, 0 for still.
    Rumble {
        port: u32,
        strong: u16,
        weak: u16,
    },
    SramWritten,
    StateWritten {
        slot: u8,
        ok: bool,
    },
    StateLoaded {
        slot: u8,
        ok: bool,
    },
    Exited {
        error: Option<String>,
    },
    /// A request to RetroAchievements; the sandboxed runner has no network of its own.
    AchievementsRequest {
        id: u64,
        url: String,
        post: Option<String>,
        content_type: Option<String>,
        agent: String,
    },
    Achievement(AchievementEvent),
    AchievementList(Vec<AchievementInfo>),
    /// Vulkan stopped working or never started, and why; the runner stops after saying so.
    VulkanFailed {
        reason: String,
    },
    /// The game's disc is being unpacked from its archive before the core can start, and how far
    /// along that is.
    Unpacking {
        percent: u8,
    },
    NuzlockeTeam(Option<NuzlockeTeam>),
    NuzlockeEncounter(Option<NuzlockeEncounter>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nuzlocke_layout_tolerates_missing_and_unknown_fields() {
        // An older jeux_direct.json, without table_combat, still loads.
        let old = r#"{"gen":5,"pointeur":null,"decalage":null,"equipe":2312500,"combat":1908504,
            "equipe_combat":null,"adversaire":null,"dresseur_adverse":2523966,"carte":2467378,
            "carte_parent":2467380}"#;
        let layout: NuzlockeLayout = serde_json::from_str(old).unwrap();
        assert_eq!(layout.battle_table, None);
        // An older runner ignores the new field of a newer file (serde skips unknown fields).
        let new = r#"{"gen":5,"pointeur":null,"decalage":null,"equipe":2312500,"combat":1908504,
            "equipe_combat":null,"adversaire":null,"dresseur_adverse":2523966,"carte":2467378,
            "carte_parent":2467380,"table_combat":2525624}"#;
        let layout: NuzlockeLayout = serde_json::from_str(new).unwrap();
        assert_eq!(layout.battle_table, Some(2525624));
    }

    #[test]
    fn jeux_3ds_loads_from_json_and_older_files_stay_loadable() {
        let json = r#"{
            "jeux": {}, "familles": {},
            "jeux_3ds": {
                "0004000000055E00": {"jeu": "X/Y", "gen": 6, "equipes": [147725544, 147725560], "verifie": true,
                    "zone": 135801068,
                    "combat": {"bases": [136330960, 136337888], "pas": 580, "blocs": 12,
                               "en_combat": null, "combat_dresseur": null}},
                "0004000000175E00": {"jeu": "Soleil/Lune", "gen": 7, "equipes": [874077712], "verifie": false,
                    "zone": 874003654, "type_combat": 874286252,
                    "combat": {"bases": [805316464], "pas": 816, "blocs": 24,
                               "en_combat": 874286285, "combat_dresseur": 874286252}}
            }
        }"#;
        let layouts: NuzlockeLayouts = serde_json::from_str(json).unwrap();
        assert_eq!(layouts.games_3ds.len(), 2);
        let y = &layouts.games_3ds["0004000000055E00"];
        assert_eq!(
            (y.game.as_str(), y.gen, y.teams.as_slice(), y.verifie),
            ("X/Y", 6u8, [0x08CE1CE8u32, 0x08CE1CF8].as_slice(), true)
        );
        assert_eq!(y.zone, Some(0x081828EC));
        assert_eq!(y.type_combat, None);
        assert_eq!(
            y.battle,
            Some(NuzlockeBattle3ds {
                bases: vec![0x08203ED0, 0x082059E0],
                stride: 580,
                blocks: 12,
                in_battle: None,
                trainer_flag: None,
            })
        );
        let moon = &layouts.games_3ds["0004000000175E00"];
        assert!(!moon.verifie);
        assert_eq!(moon.zone, Some(0x34183CC6));
        assert_eq!(moon.type_combat, Some(0x341C8CAC));
        assert_eq!(
            moon.battle,
            Some(NuzlockeBattle3ds {
                bases: vec![0x30002770],
                stride: 816,
                blocks: 24,
                in_battle: Some(0x341C8CCD),
                trainer_flag: Some(0x341C8CAC),
            })
        );
        // An older jeux_direct.json, without jeux_3ds, still loads.
        let old = r#"{"jeux": {}, "familles": {}}"#;
        let layouts: NuzlockeLayouts = serde_json::from_str(old).unwrap();
        assert!(layouts.games_3ds.is_empty());
        // An older entry, without combat/zone/type_combat, still loads.
        let old_entry = r#"{"jeu": "X/Y", "gen": 6, "equipes": [147725544], "verifie": true}"#;
        let entry: NuzlockeLayout3ds = serde_json::from_str(old_entry).unwrap();
        assert_eq!(entry.battle, None);
        assert_eq!(entry.zone, None);
        assert_eq!(entry.type_combat, None);
    }

    #[test]
    fn an_encounter_with_adversaires_round_trips_and_older_ones_stay_loadable() {
        let encounter = NuzlockeEncounter {
            team: NuzlockeTeam {
                code: "0004000000055E00".into(),
                bytes: vec![1, 2, 3],
                hack: false,
                especes: Vec::new(),
            },
            opponent: Vec::new(),
            map: 259,
            parent_map: 0,
            adversaires: Some(vec![
                NuzlockeAdversaire {
                    national: 16,
                    niveau: 3,
                },
                NuzlockeAdversaire {
                    national: 519,
                    niveau: 4,
                },
            ]),
        };
        let bytes =
            postcard::to_stdvec(&RunnerMsg::NuzlockeEncounter(Some(encounter.clone()))).unwrap();
        let back: RunnerMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back, RunnerMsg::NuzlockeEncounter(Some(encounter)));
        // A DS encounter (adversaires = None) round-trips the same way, and an older app
        // reading the new message simply leaves the trailing field unread.
        let ds = NuzlockeEncounter {
            team: NuzlockeTeam {
                code: "CPUF".into(),
                bytes: vec![9],
                hack: false,
                especes: Vec::new(),
            },
            opponent: vec![7; 236],
            map: 343,
            parent_map: 343,
            adversaires: None,
        };
        let bytes = postcard::to_stdvec(&RunnerMsg::NuzlockeEncounter(Some(ds.clone()))).unwrap();
        let back: RunnerMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back, RunnerMsg::NuzlockeEncounter(Some(ds)));
    }

    #[test]
    fn a_hack_team_round_trips_through_postcard() {
        // L'app et le runner sont toujours la même version (l'app lance son propre
        // binaire runner), donc le champ `hack` est toujours présent sur le fil ;
        // `serde(default)` ne sert que de filet pour un message tronqué.
        let team = NuzlockeTeam {
            code: "BPEE".into(),
            bytes: vec![1, 2, 3],
            hack: true,
            especes: Vec::new(),
        };
        let bytes = postcard::to_stdvec(&RunnerMsg::NuzlockeTeam(Some(team.clone()))).unwrap();
        let back: RunnerMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back, RunnerMsg::NuzlockeTeam(Some(team)));
    }

    #[test]
    fn a_team_with_especes_round_trips_through_postcard() {
        // Le champ `especes` (espèces lues dans la ROM d'un hack GBA) suit le même
        // chemin postcard que le reste du paquet.
        let team = NuzlockeTeam {
            code: "BPRE".into(),
            bytes: vec![0; 100],
            hack: false,
            especes: vec![
                EspeceRom {
                    national: 246,
                    nom: "Embrylex".into(),
                },
                EspeceRom {
                    national: 0,
                    nom: String::new(),
                },
            ],
        };
        let bytes = postcard::to_stdvec(&RunnerMsg::NuzlockeTeam(Some(team.clone()))).unwrap();
        let back: RunnerMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back, RunnerMsg::NuzlockeTeam(Some(team.clone())));
        // Une équipe sans espèces (jeu reconnu) a un vecteur vide sur le fil.
        let plain = NuzlockeTeam {
            especes: Vec::new(),
            ..team
        };
        let bytes = postcard::to_stdvec(&RunnerMsg::NuzlockeTeam(Some(plain.clone()))).unwrap();
        let back: RunnerMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back, RunnerMsg::NuzlockeTeam(Some(plain)));
    }

    #[test]
    fn an_older_runner_ignores_jeux_3ds_in_the_postcard_message() {
        // A new app sends the three fields; a runner whose NuzlockeLayouts knows only jeux
        // and familles still parses the message, as postcard leaves the trailing field unread.
        let mut layouts = NuzlockeLayouts::default();
        layouts.games.insert(
            "CPUF".into(),
            NuzlockeLayout {
                gen: 4,
                pointer: None,
                offset: None,
                team: 180,
                battle_status: None,
                battle_team: None,
                opponent: None,
                opponent_trainer: None,
                map: None,
                parent_map: None,
                battle_table: None,
            },
        );
        layouts.games_3ds.insert(
            "0004000000055E00".into(),
            NuzlockeLayout3ds {
                game: "X/Y".into(),
                gen: 6,
                teams: vec![0x08CE1CE8],
                verifie: true,
                battle: None,
                zone: Some(0x081828EC),
                type_combat: None,
            },
        );
        let bytes = postcard::to_stdvec(&AppMsg::WatchNuzlocke(layouts)).unwrap();
        // AppMsg::WatchNuzlocke is variant 16, so the layout table starts after its tag.
        assert_eq!(bytes[0], 16);
        #[derive(serde::Deserialize)]
        struct LegacyLayouts {
            games: BTreeMap<String, NuzlockeLayout>,
            families: BTreeMap<String, NuzlockeLayout>,
        }
        let legacy: LegacyLayouts = postcard::from_bytes(&bytes[1..]).unwrap();
        assert!(legacy.games.contains_key("CPUF"));
        assert!(legacy.families.is_empty());
    }
}
