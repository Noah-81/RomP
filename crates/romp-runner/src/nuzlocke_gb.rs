//! Suivi Nuzlocke des jeux Game Boy / Game Boy Color (Gen 1 et 2) : le jeu est
//! identifié depuis l'en-tête de la ROM, puis lu dans la WRAM à travers un profil
//! de `romp-pkmem` (pont `pkmem_bridge`). Les messages émis sont ceux du GBA.

use std::borrow::Cow;
use std::fs::File;
use std::io::Read;

use romp_pkmem::catalog::ProfileCatalog;
use romp_pkmem::model::Console;
use romp_pkmem::profile::{AddressExpr, GameProfile};
use romp_pkmem::ram::{MemoryReader, RamError};

use super::gba::Sample;
use super::{EncounterKey, LoadedRom};
use crate::pkmem_bridge::{read_snapshot, FlatMemory};

/// Début de la WRAM sur le bus GB : la vue plate exposée à `FlatMemory` commence ici.
const WRAM_BASE: u32 = 0xC000;
/// Taille de la vue plate : banque 0 (0xC000..0xCFFF) + banque courante (0xD000..0xDFFF).
const WRAM_VIEW: usize = 0x2000;

pub(super) struct Gb {
    profile: GameProfile,
}

impl Gb {
    /// Identifie le jeu depuis l'en-tête de la ROM (titre 0x134..0x143, code éditeur
    /// 0x13F..0x143, flag CGB 0x143) et choisit le profil Gen 1/2 du catalogue.
    /// Aucun profil correspondant : None, pas d'erreur.
    pub fn new(rom: &LoadedRom) -> Option<(String, Self)> {
        let mut header = [0u8; 0x144];
        if let Some(bytes) = &rom.bytes {
            header.copy_from_slice(bytes.get(..0x144)?);
        } else {
            let mut file = File::open(&rom.effective_path).ok()?;
            file.read_exact(&mut header).ok()?;
        }
        let title = std::str::from_utf8(&header[0x134..0x143])
            .ok()?
            .trim_end_matches('\0')
            .trim()
            .to_owned();
        let code = std::str::from_utf8(&header[0x13F..0x143]).ok()?;
        let cgb_flag = header[0x143];
        let catalog = ProfileCatalog::builtin();
        // Gen 1 : pas de code cartouche, le titre identifie le jeu ("POKEMON RED").
        // Gen 2 : le code en 0x13F ("AAUE"...); Crystal n'en a pas et retombe sur
        // le titre ("PM_CRYSTAL" -> "CRYSTAL").
        let profile = [
            code,
            title.as_str(),
            title.strip_prefix("PM_").unwrap_or(&title),
        ]
        .into_iter()
        .filter_map(|key| catalog.find_by_code(key))
        .find(|p| matches!(p.game.console, Console::Gb | Console::Gbc))?;
        // Un profil GBC exige le flag CGB (0x80 = compatible CGB, 0xC0 = exclusif).
        if profile.game.console == Console::Gbc && cgb_flag & 0x80 == 0 {
            return None;
        }
        Some((
            profile.game.code.clone(),
            Self {
                profile: profile.clone(),
            },
        ))
    }

    /// Le profil décrit un adversaire sauvage ; la détection effective dépend de
    /// l'indicateur d'activité du profil (renseigné en Gen 1 seulement).
    pub fn has_battle(&self) -> bool {
        self.profile
            .battle
            .as_ref()
            .is_some_and(|b| b.opponents.is_some())
    }

    /// Lit l'équipe et la rencontre courantes. L'équipe renvoyée est les octets bruts
    /// des enregistrements (ce que le paquet NuzlockeTeam transporte et que
    /// l'Atelier décode) ; le `TeamSnapshot` ne sert que de validation du décodage.
    pub fn read(&self, bank0: &[u8], bank1: &[u8]) -> Sample<'static> {
        // mGBA expose la WRAM du mode GB via sa memory map libretro, pas via
        // RETRO_MEMORY_SYSTEM_RAM (qui renvoie NULL en mode GB) : banque 0 en
        // 0xC000, banque courante en 0xD000. On les recopie dans une vue plate
        // indexée depuis 0xC000. En GBC, 0xD000 montre la banque sélectionnée (1 au
        // démarrage) : c'est celle où pokered/pokegold placent leurs structures,
        // et les banques 2-7 (mappées en 0x10000+) ne sont jamais adressées par
        // les profils.
        let mut wram = [0u8; WRAM_VIEW];
        let n0 = bank0.len().min(0x1000);
        let n1 = bank1.len().min(0x1000);
        wram[..n0].copy_from_slice(&bank0[..n0]);
        wram[0x1000..0x1000 + n1].copy_from_slice(&bank1[..n1]);
        let reader = GbWram {
            flat: FlatMemory::new(&wram),
        };
        let (team, encounter) = read_snapshot(&self.profile, &reader);
        let team = team.and_then(|snap| raw_team(&self.profile, &reader, snap.members.len()));
        let wild = encounter.and_then(|enc| {
            let opponents = self.profile.battle.as_ref()?.opponents.as_ref()?;
            let opponent = enc.opponents.first()?;
            let base = resolve(&reader, opponents.members)?;
            let mut bytes = vec![0u8; opponents.stride.get() as usize];
            reader.read_bytes(u64::from(base), &mut bytes).ok()?;
            // Pas de PID en Gen 1/2 : espèce et niveau servent de clé de dédoublonnage.
            let pid = (u32::from(opponent.species) << 8) | u32::from(opponent.level.unwrap_or(0));
            let map = enc.map.unwrap_or(0);
            Some((
                EncounterKey {
                    pid,
                    map,
                    parent_map: enc.parent_map.unwrap_or(map),
                },
                bytes,
            ))
        });
        Sample {
            team: team.map(Cow::Owned),
            wild,
        }
    }
}

/// Les octets bruts de l'équipe (compteur x stride) à l'adresse du profil.
fn raw_team(profile: &GameProfile, reader: &GbWram<'_>, count: usize) -> Option<Vec<u8>> {
    let layout = profile.team.as_ref()?;
    let count_addr = resolve(reader, layout.count?)?;
    let mut count_byte = [0u8; 1];
    reader
        .read_bytes(u64::from(count_addr), &mut count_byte)
        .ok()?;
    if usize::from(count_byte[0]) != count {
        return None;
    }
    let base = resolve(reader, layout.members)?;
    let len = count.checked_mul(layout.stride.get() as usize)?;
    let mut bytes = vec![0u8; len];
    reader.read_bytes(u64::from(base), &mut bytes).ok()?;
    Some(bytes)
}

/// Résout une adresse de profil (fixe ou pointeur) en adresse du bus GB.
fn resolve(reader: &GbWram<'_>, expr: AddressExpr) -> Option<u32> {
    match expr {
        AddressExpr::Fixed { address } => Some(address),
        AddressExpr::Pointer { address, offset } => {
            let mut pointer = [0u8; 4];
            reader.read_bytes(u64::from(address), &mut pointer).ok()?;
            u32::from_le_bytes(pointer).checked_add_signed(offset)
        }
    }
}

/// Traduit les adresses du bus GB (0xC000 et au-delà) en offsets de la vue plate.
struct GbWram<'a> {
    flat: FlatMemory<'a>,
}

impl MemoryReader for GbWram<'_> {
    fn read_bytes(&self, address: u64, out: &mut [u8]) -> Result<(), RamError> {
        let offset = address
            .checked_sub(u64::from(WRAM_BASE))
            .ok_or(RamError::Read {
                address,
                size: out.len(),
            })?;
        self.flat.read_bytes(offset, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nuzlocke::{Detect, Source, Watch};
    use romp_proto::msg::RunnerMsg;

    /// Construit un Watch GB directement depuis un profil, comme les tests GBA.
    fn watch_with(profile: GameProfile) -> Watch {
        Watch::with_source(profile.game.code.clone(), Source::Gb(Gb { profile }))
    }

    fn rom_gb(title: &str, code: &str, cgb: u8) -> LoadedRom {
        let mut bytes = vec![0u8; 0x200];
        bytes[0x134..0x134 + title.len()].copy_from_slice(title.as_bytes());
        let code = &code.as_bytes()[..code.len().min(4)];
        bytes[0x13F..0x13F + code.len()].copy_from_slice(code);
        bytes[0x143] = cgb;
        LoadedRom {
            effective_path: "rom.gb".into(),
            bytes: Some(bytes),
        }
    }

    /// Enregistrement d'équipe Gen 1 (44 octets) : espèce interne en 0, PV en 1
    /// (big-endian), niveau en 0x21, PV max en 0x22.
    fn gen1_mon(species_index: u8, level: u8, hp: u16, max: u16) -> [u8; 44] {
        let mut m = [0u8; 44];
        m[0] = species_index;
        m[1..3].copy_from_slice(&hp.to_be_bytes());
        m[0x21] = level;
        m[0x22..0x24].copy_from_slice(&max.to_be_bytes());
        m
    }

    /// Enregistrement d'équipe Gen 2 (48 octets) : espèce (nationale) en 0, niveau
    /// en 0x1F, PV en 0x22 et PV max en 0x24 (big-endian).
    fn gen2_mon(species: u8, level: u8, hp: u16, max: u16) -> [u8; 48] {
        let mut m = [0u8; 48];
        m[0] = species;
        m[0x1F] = level;
        m[0x22..0x24].copy_from_slice(&hp.to_be_bytes());
        m[0x24..0x26].copy_from_slice(&max.to_be_bytes());
        m
    }

    /// Combattant adverse Gen 1 (29 octets lus) : espèce interne en 0, PV en 1,
    /// niveau en 14, PV max en 15 (big-endian).
    fn gen1_foe(species_index: u8, level: u8, hp: u16, max: u16) -> [u8; 29] {
        let mut m = [0u8; 29];
        m[0] = species_index;
        m[1..3].copy_from_slice(&hp.to_be_bytes());
        m[14] = level;
        m[15..17].copy_from_slice(&max.to_be_bytes());
        m
    }

    /// Combattant adverse Gen 2 (32 octets lus) : espèce en 0, niveau en 13,
    /// PV en 16 et PV max en 18 (big-endian).
    fn gen2_foe(species: u8, level: u8, hp: u16, max: u16) -> [u8; 32] {
        let mut m = [0u8; 32];
        m[0] = species;
        m[13] = level;
        m[16..18].copy_from_slice(&hp.to_be_bytes());
        m[18..20].copy_from_slice(&max.to_be_bytes());
        m
    }

    /// Plante des octets à une adresse du bus GB, à cheval sur les deux banques
    /// comme en vrai (0xC000..0xCFFF en banque 0, 0xD000.. en banque 1).
    fn plant(bank0: &mut [u8], bank1: &mut [u8], bus: u32, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            let off = bus as usize - 0xC000 + i;
            if off < 0x1000 {
                bank0[off] = b;
            } else {
                bank1[off - 0x1000] = b;
            }
        }
    }

    #[test]
    fn la_vue_plate_demarre_a_c000() {
        let mut wram = vec![0u8; WRAM_VIEW];
        wram[0x123] = 0xAB; // bus 0xC123, banque 0
        wram[0x1163] = 0xCD; // bus 0xD163, banque 1
        let reader = GbWram {
            flat: FlatMemory::new(&wram),
        };
        let mut out = [0u8; 1];
        reader.read_bytes(0xC123, &mut out).unwrap();
        assert_eq!(out[0], 0xAB);
        reader.read_bytes(0xD163, &mut out).unwrap();
        assert_eq!(out[0], 0xCD);
        // Avant 0xC000 ou au-delà de la vue : lecture refusée.
        assert!(reader.read_bytes(0xBFFF, &mut out).is_err());
        assert!(reader.read_bytes(0xE000, &mut out).is_err());
    }

    #[test]
    fn identifie_le_jeu_depuis_lentete_de_la_rom() {
        let (code, _) = Gb::new(&rom_gb("POKEMON RED", "", 0x00)).unwrap();
        assert_eq!(code, "POKEMON RED");
        let (code, _) = Gb::new(&rom_gb("POKEMON GOLD", "AAUE", 0xC0)).unwrap();
        assert_eq!(code, "AAUE");
        // Crystal : pas de code cartouche, le titre PM_CRYSTAL mène au profil CRYSTAL.
        let (code, _) = Gb::new(&rom_gb("PM_CRYSTAL", "", 0xC0)).unwrap();
        assert_eq!(code, "CRYSTAL");
        // Un profil GBC exige le flag CGB en 0x143.
        assert!(Gb::new(&rom_gb("POKEMON GOLD", "AAUE", 0x00)).is_none());
        // Aucun profil correspondant : None, pas d'erreur.
        assert!(Gb::new(&rom_gb("ZELDA", "", 0x00)).is_none());
        assert!(Gb::new(&LoadedRom {
            effective_path: "x".into(),
            bytes: Some(vec![0; 0x100]),
        })
        .is_none());
        // Bout en bout via le Watch.
        let watch = Watch::new_gb(&rom_gb("POKEMON RED", "", 0x00)).unwrap();
        assert!(watch.is_gb());
        assert!(Watch::new_gb(&rom_gb("ZELDA", "", 0x00)).is_none());
    }

    #[test]
    fn lit_equipe_rouge_et_rencontre_sauvage() {
        let catalog = ProfileCatalog::builtin();
        let profile = catalog.find_by_code("POKEMON RED").unwrap().clone();
        let mut watch = watch_with(profile);
        let mut bank0 = vec![0u8; 0x1000];
        let mut bank1 = vec![0u8; 0x1000];
        // Équipe Rouge : compteur à 0xD163, membres à 0xD16B (stride 44).
        bank1[0x163] = 2;
        let first = gen1_mon(0x54, 12, 30, 35); // Pikachu niveau 12
        let second = gen1_mon(0x99, 5, 10, 20);
        bank1[0x16B..0x16B + 44].copy_from_slice(&first);
        bank1[0x16B + 44..0x16B + 88].copy_from_slice(&second);
        let [team, encounter] = watch.update_gb(&bank0, &bank1, true, false);
        assert!(matches!(&team, Some(RunnerMsg::NuzlockeTeam(Some(t)))
                if t.code == "POKEMON RED" && t.bytes.len() == 88 && t.bytes[..44] == first[..]));
        assert_eq!(encounter, None);
        // Même lecture : aucun message.
        assert_eq!(watch.update_gb(&bank0, &bank1, true, false), [None, None]);
        // Combat sauvage : indicateur à 0xD057, adversaire à 0xCFE5 (banque 0),
        // carte sur 1 octet à 0xD35E.
        bank1[0x57] = 1;
        // L'adversaire à 0xCFE5 déborde de 2 octets sur la banque 1.
        let foe = gen1_foe(0x99, 7, 15, 15);
        plant(&mut bank0, &mut bank1, 0xCFE5, &foe);
        bank1[0x35E] = 3;
        // Deux lectures stables avant l'envoi, comme pour le GBA.
        assert_eq!(watch.update_gb(&bank0, &bank1, false, true), [None, None]);
        let [_, encounter] = watch.update_gb(&bank0, &bank1, false, true);
        assert!(matches!(
            encounter,
            Some(RunnerMsg::NuzlockeEncounter(Some(e)))
                if e.map == 3 && e.parent_map == 3 && e.opponent[..29] == foe[..]
        ));
        // Troisième lecture, même adversaire : rien de plus.
        assert_eq!(watch.update_gb(&bank0, &bank1, false, true), [None, None]);
        // Hors combat, un « clear » part après deux lectures stables.
        bank1[0x57] = 0;
        assert_eq!(watch.update_gb(&bank0, &bank1, false, true), [None, None]);
        assert_eq!(
            watch.update_gb(&bank0, &bank1, false, true),
            [None, Some(RunnerMsg::NuzlockeEncounter(None))]
        );
    }

    #[test]
    fn lit_equipe_or_et_rencontre_sauvage() {
        let catalog = ProfileCatalog::builtin();
        let mut profile = catalog.find_by_code("AAUE").unwrap().clone();
        // Le profil Or du catalogue n'a pas d'indicateur d'activité ; le test en
        // ajoute un pour exercer la détection de rencontre.
        profile.battle.as_mut().unwrap().active = Some(AddressExpr::Fixed { address: 0xD100 });
        let mut watch = watch_with(profile);
        let bank0 = vec![0u8; 0x1000];
        let mut bank1 = vec![0u8; 0x1000];
        // Équipe Or : compteur à 0xDA22, membres à 0xDA2A (stride 48).
        bank1[0xA22] = 1;
        let mon = gen2_mon(25, 15, 32, 32);
        bank1[0xA2A..0xA2A + 48].copy_from_slice(&mon);
        let [team, encounter] = watch.update_gb(&bank0, &bank1, true, false);
        assert!(matches!(&team, Some(RunnerMsg::NuzlockeTeam(Some(t)))
                if t.code == "AAUE" && t.bytes == mon.to_vec()));
        assert_eq!(encounter, None);
        // Combat : indicateur à 0xD100, adversaire à 0xD0EF (32 octets lus),
        // carte sur 2 octets big-endian à 0xDA00.
        bank1[0x100] = 1;
        let foe = gen2_foe(16, 5, 12, 14);
        bank1[0x0EF..0x0EF + 32].copy_from_slice(&foe);
        bank1[0xA00..0xA02].copy_from_slice(&0x0301u16.to_be_bytes());
        assert_eq!(watch.update_gb(&bank0, &bank1, false, true), [None, None]);
        let [_, encounter] = watch.update_gb(&bank0, &bank1, false, true);
        assert!(matches!(
            encounter,
            Some(RunnerMsg::NuzlockeEncounter(Some(e)))
                if e.map == 0x0301 && e.parent_map == 0x0301 && e.opponent[..32] == foe[..]
        ));
    }

    #[test]
    fn une_source_non_gb_ne_lit_rien() {
        let mut watch = Watch::with_source(
            "XXXX".into(),
            Source::Detect(Detect {
                family: None,
                gen: 4,
                found: None,
            }),
        );
        assert_eq!(
            watch.update_gb(&[0; 0x1000], &[0; 0x1000], true, true),
            [None, None]
        );
    }
}
