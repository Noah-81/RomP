//! Shared Pokémon snapshots and declarative memory profiles for generations 1 to 7.

pub mod catalog;
pub mod gen1;
pub mod gen2;
pub mod gen3;
pub mod gen4_5;
pub mod gen6_7;
pub mod model;
pub mod profile;
pub mod ram;
pub mod rominfo;
pub mod save;
pub mod species_names;

#[cfg(test)]
mod tests {
    use crate::model::{
        Confidence, Console, EncounterSnapshot, Generation, PokemonSnapshot, SourceKind,
        TeamSnapshot,
    };
    use crate::profile::{AddressExpr, GameProfile, ProfileError};

    // Synthetic offsets exercise the format without implying a verified game layout.
    const PROFILE: &str = r#"
[game]
generation = "gen5"
console = "nds"
code = "TEST"

[team]
count = { kind = "fixed", address = 0x02001000 }
members = { kind = "pointer", address = 0x02002000, offset = -16 }
stride = 220

[battle]
active = { kind = "fixed", address = 0x02003000 }

[save]
party = 0x100
"#;

    #[test]
    fn loads_toml_profile_and_round_trips_snapshots() {
        let profile = GameProfile::from_toml(PROFILE).unwrap();
        assert_eq!(profile.game.generation, Generation::Gen5);
        assert_eq!(profile.game.console, Console::Nds);
        assert_eq!(profile.game.code, "TEST");
        assert_eq!(profile.game.revision, None);

        let team = profile.team.as_ref().unwrap();
        assert_eq!(
            team.count,
            Some(AddressExpr::Fixed {
                address: 0x0200_1000,
            })
        );
        assert_eq!(
            team.members,
            AddressExpr::Pointer {
                address: 0x0200_2000,
                offset: -16,
            }
        );
        assert_eq!(team.stride.get(), 220);
        assert_eq!(
            profile.battle.as_ref().unwrap().active,
            Some(AddressExpr::Fixed {
                address: 0x0200_3000,
            })
        );
        assert_eq!(profile.save.as_ref().unwrap().party, Some(0x100));

        let toml = toml::to_string(&profile).unwrap();
        assert_eq!(GameProfile::from_toml(&toml).unwrap(), profile);
        let json = serde_json::to_string(&profile).unwrap();
        assert_eq!(GameProfile::from_json(&json).unwrap(), profile);

        let pokemon: PokemonSnapshot =
            serde_json::from_str(r#"{"species":495,"level":5,"current_hp":0}"#).unwrap();
        assert_eq!(pokemon.pid, None);
        assert_eq!(pokemon.current_hp, Some(0));
        let team = TeamSnapshot {
            game: profile.game.clone(),
            source: SourceKind::SaveFile,
            confidence: Confidence::Verified,
            members: vec![pokemon.clone()],
        };
        let encounter = EncounterSnapshot {
            game: profile.game,
            source: SourceKind::LiveMemory,
            confidence: Confidence::Inferred,
            map: Some(33),
            parent_map: None,
            opponents: vec![pokemon],
        };
        let json = serde_json::to_string(&(team.clone(), encounter.clone())).unwrap();
        let decoded: (TeamSnapshot, EncounterSnapshot) = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, (team, encounter));
    }

    #[test]
    fn rejects_invalid_profiles() {
        assert!(matches!(
            GameProfile::from_toml(&PROFILE.replace("nds", "gba")),
            Err(ProfileError::IncompatibleConsole { .. })
        ));
        assert!(matches!(
            GameProfile::from_toml(&PROFILE.replace("stride = 220", "stride = 0")),
            Err(ProfileError::Toml(_))
        ));
        assert!(matches!(
            GameProfile::from_toml(&PROFILE.replace("offset = -16", "offest = -16")),
            Err(ProfileError::Toml(_))
        ));
    }
}
