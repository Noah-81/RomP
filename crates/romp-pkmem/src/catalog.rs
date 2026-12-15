//! Catalogue des profils mémoire embarqués dans le binaire.

use serde::Deserialize;

use crate::profile::{GameProfile, ProfileError};

const BUILTIN: &str = include_str!("../profiles/default.toml");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogFile {
    profile: Vec<GameProfile>,
}

/// Ensemble de profils validés, consultables par code de jeu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileCatalog {
    profiles: Vec<GameProfile>,
}

impl ProfileCatalog {
    /// Profils fournis avec RomP. Le fichier est embarqué à la compilation,
    /// une erreur ici est un bug que les tests attrapent.
    pub fn builtin() -> Self {
        Self::from_toml(BUILTIN).expect("profiles/default.toml invalide")
    }

    /// Charge un catalogue (`[[profile]]` répété) et valide chaque profil.
    pub fn from_toml(input: &str) -> Result<Self, ProfileError> {
        let file: CatalogFile = toml::from_str(input)?;
        for profile in &file.profile {
            profile.validate()?;
        }
        Ok(Self {
            profiles: file.profile,
        })
    }

    pub fn profiles(&self) -> &[GameProfile] {
        &self.profiles
    }

    /// Cherche par code cartouche (ex. `BPEE`), sans tenir compte de la casse.
    pub fn find_by_code(&self, code: &str) -> Option<&GameProfile> {
        let code = code.trim();
        self.profiles
            .iter()
            .find(|p| p.game.code.eq_ignore_ascii_case(code))
    }

    /// Cherche par title ID (3DS), sans tenir compte de la casse. Le title ID
    /// est stocké dans `game.code`, comme le code cartouche des autres consoles.
    pub fn find_by_title_id(&self, title_id: &str) -> Option<&GameProfile> {
        self.find_by_code(title_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Console, Generation};
    use crate::profile::AddressExpr;

    #[test]
    fn builtin_loads_all_gba_profiles() {
        let catalog = ProfileCatalog::builtin();
        assert_eq!(catalog.profiles().len(), 16);
        let gba: Vec<_> = catalog
            .profiles()
            .iter()
            .filter(|p| p.game.console == Console::Gba)
            .collect();
        assert_eq!(gba.len(), 10);
        for p in gba {
            assert_eq!(p.game.generation, Generation::Gen3);
            assert_eq!(p.team.as_ref().unwrap().stride.get(), 100);
        }
    }

    #[test]
    fn builtin_loads_gb_profiles() {
        let catalog = ProfileCatalog::builtin();
        let gb: Vec<_> = catalog
            .profiles()
            .iter()
            .filter(|p| matches!(p.game.console, Console::Gb | Console::Gbc))
            .collect();
        assert_eq!(gb.len(), 6);
        for code in ["POKEMON RED", "POKEMON BLUE", "POKEMON YELLOW"] {
            let p = catalog.find_by_code(code).unwrap();
            assert_eq!(p.game.generation, Generation::Gen1);
            let team = p.team.as_ref().unwrap();
            assert_eq!(team.count, Some(AddressExpr::Fixed { address: 0xD163 }));
            assert_eq!(team.members, AddressExpr::Fixed { address: 0xD16B });
            assert_eq!(team.stride.get(), 44);
            assert_eq!(p.save.as_ref().unwrap().party_count, Some(0x2F2C));
        }
        for code in ["AAUE", "AAXE"] {
            let p = catalog.find_by_code(code).unwrap();
            assert_eq!(p.game.generation, Generation::Gen2);
            assert_eq!(p.team.as_ref().unwrap().stride.get(), 48);
            assert_eq!(p.save.as_ref().unwrap().party_count, Some(0x288A));
        }
        let crystal = catalog.find_by_code("CRYSTAL").unwrap();
        assert_eq!(
            crystal.team.as_ref().unwrap().members,
            AddressExpr::Fixed { address: 0xDA2A }
        );
        assert_eq!(crystal.save.as_ref().unwrap().party_count, Some(0x2865));
    }

    #[test]
    fn finds_emerald_with_runner_addresses() {
        let catalog = ProfileCatalog::builtin();
        let p = catalog.find_by_code("bpee").unwrap();
        let team = p.team.as_ref().unwrap();
        assert_eq!(
            team.count,
            Some(AddressExpr::Fixed {
                address: 0x0202_44E9
            })
        );
        assert_eq!(
            team.members,
            AddressExpr::Fixed {
                address: 0x0202_44EC
            }
        );
        let battle = p.battle.as_ref().unwrap();
        assert_eq!(
            battle.active,
            Some(AddressExpr::Fixed {
                address: 0x0300_26F9
            })
        );
        assert_eq!(
            battle.map,
            Some(AddressExpr::Pointer {
                address: 0x0300_5D8C,
                offset: 4
            })
        );
        assert_eq!(battle.opponents.as_ref().unwrap().stride.get(), 0x58);
    }

    #[test]
    fn french_layouts_differ_from_us() {
        let catalog = ProfileCatalog::builtin();
        let addr = |c: &str| {
            catalog
                .find_by_code(c)
                .unwrap()
                .team
                .as_ref()
                .unwrap()
                .members
        };
        assert_eq!(addr("BPEF"), addr("BPEE"));
        assert_eq!(addr("BPRF"), addr("BPRE"));
        let map = |c: &str| {
            catalog
                .find_by_code(c)
                .unwrap()
                .battle
                .as_ref()
                .unwrap()
                .map
        };
        assert_ne!(map("BPRF"), map("BPRE"));
        assert_ne!(addr("AXVF"), addr("AXVE"));
        // Rubis/Saphir : SaveBlock1 en adresse fixe, +4 pour la carte.
        assert_eq!(
            map("AXVE"),
            Some(AddressExpr::Fixed {
                address: 0x0202_5738
            })
        );
    }

    #[test]
    fn unknown_codes_and_title_ids() {
        let catalog = ProfileCatalog::builtin();
        assert!(catalog.find_by_code("ZZZZ").is_none());
        assert!(catalog.find_by_title_id("0004000000055E00").is_none());
        let custom = ProfileCatalog::from_toml(
            r#"
[[profile]]
[profile.game]
generation = "gen6"
console = "3ds"
code = "0004000000055E00"
[profile.team]
members = { kind = "fixed", address = 0x08CE1CE8 }
stride = 260
"#,
        )
        .unwrap();
        assert!(custom.find_by_title_id("0004000000055e00").is_some());
    }

    #[test]
    fn rejects_invalid_catalog() {
        assert!(ProfileCatalog::from_toml("[[profile]]\n[profile.game]\ngeneration = \"gen3\"\nconsole = \"nds\"\ncode = \"X\"\n[profile.team]\nmembers = { kind = \"fixed\", address = 1 }\nstride = 1\n").is_err());
    }
}
