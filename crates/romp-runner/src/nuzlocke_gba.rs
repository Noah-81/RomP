use super::{half_word, word, EncounterKey, LoadedRom, POSITIONS};
use romp_pkmem::gen3::{internal_species, looks_clear_pk3, pk3_from_clear};
use romp_pkmem::rominfo::RomSpecies;
use romp_proto::msg::EspeceRom;
use sha1::{Digest, Sha1};
use std::borrow::Cow;
use std::fs;

const EWRAM: u32 = 0x0200_0000;
const IWRAM: u32 = 0x0300_0000;
const PK3_SIZE: usize = 100;
const PARTY_SIZE: usize = 6 * PK3_SIZE;
const BATTLE_MON_SIZE: usize = 0x58;

#[derive(Clone, Copy)]
struct Layout {
    party: u32,
    count: u32,
    enemy: u32,
    in_battle: u32,
    battle_flags: u32,
    battlers: u32,
    indexes: u32,
    positions: u32,
    battle_mons: u32,
    save_block: u32,
    indirect_save_block: bool,
}

const EMERALD: Layout = Layout {
    party: 0x0202_44EC,
    count: 0x0202_44E9,
    enemy: 0x0202_4744,
    in_battle: 0x0300_22C0 + 0x439,
    battle_flags: 0x0202_2FEC,
    battlers: 0x0202_406C,
    indexes: 0x0202_406E,
    positions: 0x0202_4076,
    battle_mons: 0x0202_4084,
    save_block: 0x0300_5D8C,
    indirect_save_block: true,
};

const FIRE_LEAF: Layout = Layout {
    party: 0x0202_4284,
    count: 0x0202_4029,
    enemy: 0x0202_402C,
    in_battle: 0x0300_30F0 + 0x439,
    battle_flags: 0x0202_2B4C,
    battlers: 0x0202_3BCC,
    indexes: 0x0202_3BCE,
    positions: 0x0202_3BD6,
    battle_mons: 0x0202_3BE4,
    save_block: 0x0300_5008,
    indirect_save_block: true,
};

const FIRE_LEAF_FR: Layout = Layout {
    in_battle: 0x0300_3040 + 0x439,
    save_block: 0x0300_4F58,
    ..FIRE_LEAF
};

const RUBY_SAPPHIRE: Layout = Layout {
    party: 0x0300_4360,
    count: 0x0300_4350,
    enemy: 0x0300_45C0,
    in_battle: 0x0300_1770 + 0x43D,
    battle_flags: 0x0202_39F8,
    battlers: 0x0202_4A68,
    indexes: 0x0202_4A6A,
    positions: 0x0202_4A72,
    battle_mons: 0x0202_4A80,
    save_block: 0x0202_5734,
    indirect_save_block: false,
};

const RUBY_SAPPHIRE_FR: Layout = Layout {
    party: 0x0300_4370,
    count: 0x0300_4360,
    enemy: 0x0300_45D0,
    ..RUBY_SAPPHIRE
};

// pret's symbols branches, Ironmon-Tracker GameAddresses and pokebot-gen3's
// language patches. Hashes from libretro-database's No-Intro GBA DAT keep
// hacks sharing a header out of the vanilla battle and map readers.
const VANILLA: &[(&str, Layout, &[&str])] = &[
    (
        "BPEF",
        EMERALD,
        &["ca666651374d89ca439007bed54d839eb7bd14d0"],
    ),
    (
        "BPEE",
        EMERALD,
        &["f3ae088181bf583e55daf962a92bb46f4f1d07b7"],
    ),
    (
        "BPRF",
        FIRE_LEAF_FR,
        &["fc663907256f06a3a09e2d6b967bc9af4919f111"],
    ),
    (
        "BPGF",
        FIRE_LEAF_FR,
        &["4b5758c14d0a07b70ef3ef0bd7fa5e7ce6978672"],
    ),
    (
        "BPRE",
        FIRE_LEAF,
        &[
            "41cb23d8dccc8ebd7c649cd8fbb58eeace6e2fdc",
            "dd5945db9b930750cb39d00c84da8571feebf417",
        ],
    ),
    (
        "BPGE",
        FIRE_LEAF,
        &[
            "574fa542ffebb14be69902d1d36f1ec0a4afd71e",
            "7862c67bdecbe21d1d69ce082ce34327e1c6ed5e",
        ],
    ),
    (
        "AXVF",
        RUBY_SAPPHIRE_FR,
        &[
            "a6ee94202bec0641c55d242757e84dc89336d4cb",
            "ba888dfba231a231cbd60fe228e894b54fb1ed79",
        ],
    ),
    (
        "AXPF",
        RUBY_SAPPHIRE_FR,
        &[
            "c269b5692b2d0e5800ba1ddf117fda95ac648634",
            "860e93f5ea44f4278132f6c1ee5650d07b852fd8",
        ],
    ),
    (
        "AXVE",
        RUBY_SAPPHIRE,
        &[
            "f28b6ffc97847e94a6c21a63cacf633ee5c8df1e",
            "610b96a9c9a7d03d2bafb655e7560ccff1a6d894",
            "5b64eacf892920518db4ec664e62a086dd5f5bc8",
        ],
    ),
    (
        "AXPE",
        RUBY_SAPPHIRE,
        &[
            "3ccbbd45f8553c36463f13b938e833f652b793e4",
            "4722efb8cd45772ca32555b98fd3b9719f8e60a9",
            "89b45fb172e6b55d51fc0e61989775187f6fe63c",
        ],
    ),
];

pub(super) struct Gba {
    layout: Option<Layout>,
    preferred: Option<Layout>,
    fire_leaf: bool,
    found: Option<u32>,
    /// True quand la dernière équipe émise provient de la conversion « fiche en clair »
    /// (clear_party, format CFRU : Kanto Reforged, Unbound).
    clear_team: bool,
    /// Tables d'espèces extraites de la ROM, analysée UNE FOIS au démarrage quand
    /// aucun layout vanilla n'a été reconnu par SHA-1 (`layout == None`) : permet de
    /// donner à chaque membre son vrai nom et son vrai numéro, lus dans la ROM.
    rom_species: Option<RomSpecies>,
}

#[derive(Default)]
pub(super) struct Sample<'a> {
    pub team: Option<Cow<'a, [u8]>>,
    pub wild: Option<(EncounterKey, Vec<u8>)>,
}

struct Memory<'a> {
    ewram: &'a [u8],
    iwram: &'a [u8],
}

impl<'a> Memory<'a> {
    fn at(&self, address: u32, length: usize) -> Option<&'a [u8]> {
        let (base, bank, bank_len) = match address >> 24 {
            2 => (EWRAM, self.ewram, 0x40000),
            3 => (IWRAM, self.iwram, 0x8000),
            _ => return None,
        };
        let start = (address - base) as usize;
        bank.get(..bank.len().min(bank_len))?
            .get(start..start.checked_add(length)?)
    }

    fn byte(&self, address: u32) -> Option<u8> {
        Some(self.at(address, 1)?[0])
    }

    fn word(&self, address: u32) -> Option<u32> {
        word(self.at(address, 4)?, 0)
    }

    fn party(&self, address: u32, count: u8) -> Option<&'a [u8]> {
        if count > 6 {
            return None;
        }
        let bytes = self
            .at(address, PARTY_SIZE)?
            .get(..usize::from(count) * PK3_SIZE)?;
        bytes
            .as_chunks::<PK3_SIZE>()
            .0
            .iter()
            .all(|record| valid_pk3(record))
            .then_some(bytes)
    }

    /// Lit l'équipe d'un hack à adresse connue dont les fiches sont EN CLAIR
    /// (données non chiffrées, checksum nul), et les convertit en PK3 chiffrés
    /// valides pour que le suivi (valid_pk3) les accepte. N'émet rien si un
    /// invariant tombe : compteur hors de 1..=6, emplacement non vide au-delà du
    /// compteur, ou une fiche qui ne ressemble pas à une fiche en clair.
    fn clear_party(&self, party: u32, count_addr: u32) -> Option<Vec<u8>> {
        let count = self.byte(count_addr)?;
        if !(1..=6).contains(&count) {
            return None;
        }
        let slots = self.at(party, PARTY_SIZE)?.as_chunks::<PK3_SIZE>().0;
        let used = &slots[..usize::from(count)];
        if !used.iter().all(|record| looks_clear_pk3(record)) {
            return None;
        }
        if !slots[usize::from(count)..].iter().all(|r| is_empty_slot(r)) {
            return None;
        }
        let mut out = Vec::with_capacity(usize::from(count) * PK3_SIZE);
        for record in used {
            out.extend_from_slice(&pk3_from_clear(record)?);
        }
        Some(out)
    }

    fn detected_party(&self, address: u32, fire_leaf: bool) -> Option<&'a [u8]> {
        // SaveBlock copies and small hacks use a u32 count directly before the
        // array. Live arrays can have padding or the opposing party in between.
        [4, 3, 16, 0x25B].into_iter().find_map(|offset| {
            let at = address.checked_sub(offset)?;
            let count = if offset == 4 || offset == 16 {
                u8::try_from(self.word(at)?).ok()?
            } else {
                self.byte(at)?
            };
            // FireRed/LeafGreen place the enemy array between the count and the party.
            if count == 0
                || (fire_leaf
                    && offset == 3
                    && self.party(address + PARTY_SIZE as u32, count).is_some())
            {
                return None;
            }
            self.party(address, count)
        })
    }

    fn search_party(&self, fire_leaf: bool) -> Option<(u32, &'a [u8])> {
        for (base, size, bytes) in [(IWRAM, 0x8000, self.iwram), (EWRAM, 0x40000, self.ewram)] {
            for offset in (0..bytes.len().min(size).saturating_sub(PARTY_SIZE - 1)).step_by(4) {
                if bytes[offset + 0x13] & 3 != 2 {
                    continue;
                }
                let address = base + offset as u32;
                if let Some(team) = self.detected_party(address, fire_leaf) {
                    return Some((address, team));
                }
            }
        }
        None
    }
}

impl Gba {
    pub fn new(rom: &LoadedRom) -> Option<(String, Self)> {
        let bytes = match &rom.bytes {
            Some(bytes) => Cow::Borrowed(bytes.as_slice()),
            None => Cow::Owned(fs::read(&rom.effective_path).ok()?),
        };
        let code = std::str::from_utf8(bytes.get(0xAC..0xB0)?).ok()?;
        if bytes.get(0xB2) != Some(&0x96)
            || !code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return None;
        }
        let revision = *bytes.get(0xBC)?;
        let candidate = VANILLA.iter().find_map(|&(product, layout, hashes)| {
            (code == product)
                .then(|| {
                    hashes
                        .get(usize::from(revision))
                        .map(|&hash| (layout, hash))
                })
                .flatten()
        });
        let layout = candidate
            .filter(|&(_, hash)| {
                if bytes.len() != 0x1000000 {
                    return false;
                }
                let digest = Sha1::digest(&bytes);
                let actual = digest
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>();
                actual == hash
            })
            .map(|(layout, _)| layout);
        // ROM hack (SHA-1 non reconnu) : les tables d'espèces de la ROM sont
        // analysées une seule fois ici (~60 ms pour 32 Mo), jamais dans la boucle
        // de lecture. Une ROM reconnue par SHA-1 n'est pas analysée.
        let rom_species = if layout.is_none() {
            romp_pkmem::rominfo::analyze(&bytes)
        } else {
            None
        };
        Some((
            code.to_owned(),
            Self {
                layout,
                preferred: candidate.map(|(layout, _)| layout),
                fire_leaf: code.starts_with("BPR") || code.starts_with("BPG"),
                found: None,
                clear_team: false,
                rom_species,
            },
        ))
    }

    /// True quand la dernière équipe émise provient de la conversion « fiche en clair »
    /// (format CFRU : Kanto Reforged, Unbound). Un SHA-1 non reconnu ne suffit PAS :
    /// les ROM randomisées (hash inconnu mais fiches chiffrées vanilla, lues via
    /// `preferred` ou par balayage) gardent hack = false et donc le mode Nuzlocke complet.
    pub fn is_hack(&self) -> bool {
        self.clear_team
    }

    /// Espèces de l'équipe lues dans les tables de la ROM analysée : une entrée par
    /// fiche de 100 octets, dans le même ordre que les fiches. Vide quand la ROM est
    /// reconnue par SHA-1 (`layout` connu) ou n'a pas pu être analysée : l'Atelier
    /// garde alors son comportement habituel.
    pub(super) fn especes_rom(&self, team: &[u8]) -> Vec<EspeceRom> {
        if self.layout.is_some() {
            return Vec::new();
        }
        let Some(sp) = &self.rom_species else {
            return Vec::new();
        };
        team.as_chunks::<PK3_SIZE>()
            .0
            .iter()
            .map(|record| {
                // Fiche en clair (CFRU) : l'index interne est le u16 à +0x20. Les
                // fiches en clair émises sont d'abord converties en PK3 chiffrés
                // (pk3_from_clear), donc le déchiffrement de Growth redonne
                // exactement ce u16 ; les fiches chiffrées vanilla (ROM randomisée)
                // passent par le même déchiffrement du décodeur gen3.
                let internal = if looks_clear_pk3(record) {
                    half_word(record, 0x20).unwrap_or(0)
                } else {
                    internal_species(record).unwrap_or(0)
                };
                match sp.resolve(internal) {
                    Some(r) if r.national_trusted => EspeceRom {
                        national: r.national,
                        nom: r.name,
                    },
                    // Numéro national pas fiable (numérotation propre au hack) :
                    // on transmet quand même le vrai nom lu dans la ROM.
                    Some(r) => EspeceRom {
                        national: 0,
                        nom: r.name,
                    },
                    None => EspeceRom {
                        national: 0,
                        nom: String::new(),
                    },
                }
            })
            .collect()
    }

    pub fn has_battle(&self) -> bool {
        // Faux pour les hacks sans layout vanilla : on n'a alors aucun moyen de
        // lire les combattants, donc les PV de l'équipe ne sont pas rafraîchis
        // en direct pendant un combat (ils ne bougent qu'après le combat).
        // Limite connue de ces ROM.
        self.layout.is_some()
    }

    pub fn read<'a>(
        &mut self,
        ewram: &'a [u8],
        iwram: &'a [u8],
        team_due: bool,
        encounter_due: bool,
    ) -> Sample<'a> {
        let mem = Memory { ewram, iwram };
        // Seul un équipe lue en clair (CFRU) passe is_hack ; toute autre source
        // (layout vanilla, `preferred` chiffré, balayage) reste hack = false.
        self.clear_team = false;
        if let Some(layout) = self.layout {
            if let Some(team) = mem
                .byte(layout.count)
                .and_then(|count| mem.party(layout.party, count))
            {
                let mut sample = Sample {
                    team: Some(Cow::Borrowed(team)),
                    wild: None,
                };
                let Some(battle) = Battle::new(&mem, layout, team) else {
                    return sample;
                };
                if encounter_due {
                    sample.wild = battle.wild(layout);
                }
                if team_due || sample.wild.is_some() {
                    sample.team = Some(battle.with_hp(team));
                }
                return sample;
            }
        }
        if !team_due {
            return Sample::default();
        }
        // A hack can keep the live party address even with a different ROM hash.
        if let Some(l) = self.preferred {
            let count = mem.byte(l.count);
            if let Some(team) = count
                .and_then(|c| mem.party(l.party, c))
                .filter(|team| !team.is_empty())
            {
                return Sample {
                    team: Some(Cow::Borrowed(team)),
                    wild: None,
                };
            }
            // ROM hacks à base connue (BPRE 32 Mo : Kanto Reforged, Pokémon
            // Unbound) dont les fiches d'équipe sont stockées en clair :
            // on les convertit en PK3 valides plutôt que de les rejeter.
            // Seule cette source passe le critère hack (voir is_hack).
            if let Some(team) = mem.clear_party(l.party, l.count) {
                self.clear_team = true;
                return Sample {
                    team: Some(Cow::Owned(team)),
                    wild: None,
                };
            }
        }
        // Keep a validated address between reads. An incomplete write sends no
        // sample; a reappearing, valid party is picked up on the next due read.
        let kept = self
            .found
            .and_then(|address| Some((address, mem.detected_party(address, self.fire_leaf)?)));
        let found = kept.or_else(|| mem.search_party(self.fire_leaf));
        self.found = found.map(|(address, _)| address);
        Sample {
            team: found.map(|(_, bytes)| Cow::Borrowed(bytes)),
            wild: None,
        }
    }
}

/// Emplacement d'équipe vide : tous les octets à zéro, sauf éventuellement un
/// 0xFF à 0x55 (marqueur Pokérus) que le jeu laisse dans les emplacements vides.
fn is_empty_slot(record: &[u8]) -> bool {
    record
        .iter()
        .enumerate()
        .all(|(i, &b)| b == 0 || (i == 0x55 && b == 0xFF))
}

fn valid_pk3(record: &[u8]) -> bool {
    if record[0x13] & 3 != 2
        || !(1..=7).contains(&record[0x12])
        || !(1..=100).contains(&record[0x54])
    {
        return false;
    }
    let hp = half_word(record, 0x56).unwrap();
    let max_hp = half_word(record, 0x58).unwrap();
    if max_hp == 0 || hp > max_hp {
        return false;
    }
    let pid = word(record, 0).unwrap();
    let key = pid ^ word(record, 4).unwrap();
    let growth = usize::from(POSITIONS[(pid % 24) as usize * 4]) * 12;
    let species = half_word(record, 0x20 + growth as u32).unwrap() ^ key as u16;
    let checksum = record[0x20..0x50]
        .as_chunks::<4>()
        .0
        .iter()
        .fold(0u16, |sum, encrypted| {
            let data = u32::from_le_bytes(*encrypted) ^ key;
            sum.wrapping_add(data as u16)
                .wrapping_add((data >> 16) as u16)
        });
    species != 0 && Some(checksum) == half_word(record, 0x1C)
}

struct Battle<'a> {
    mem: &'a Memory<'a>,
    players: Vec<(usize, &'a [u8])>,
    opponents: Vec<&'a [u8]>,
}

impl<'a> Battle<'a> {
    fn new(mem: &'a Memory<'a>, layout: Layout, team: &[u8]) -> Option<Self> {
        if mem.byte(layout.in_battle)? & 2 == 0 {
            return None;
        }
        let count = mem.byte(layout.battlers)?;
        if !matches!(count, 2 | 4) {
            return None;
        }
        let mut battle = Self {
            mem,
            players: Vec::new(),
            opponents: Vec::new(),
        };
        for index in 0..u32::from(count) {
            let position = mem.byte(layout.positions + index)?;
            let mon = mem.at(
                layout.battle_mons + index * BATTLE_MON_SIZE as u32,
                BATTLE_MON_SIZE,
            )?;
            if position & 1 != 0 {
                battle.opponents.push(mon);
                continue;
            }
            let slot = usize::from(half_word(mem.at(layout.indexes + 2 * index, 2)?, 0)?);
            if team
                .as_chunks::<PK3_SIZE>()
                .0
                .get(slot)
                .is_some_and(|pk3| matches_mon(pk3, mon))
            {
                battle.players.push((slot, mon));
            }
        }
        (!battle.players.is_empty()).then_some(battle)
    }

    fn with_hp<'team>(&self, team: &'team [u8]) -> Cow<'team, [u8]> {
        let mut bytes = Cow::Borrowed(team);
        for &(slot, mon) in &self.players {
            let hp = half_word(mon, 0x28).unwrap();
            let max_hp = half_word(mon, 0x2C).unwrap();
            let offset = slot * PK3_SIZE + 0x56;
            if max_hp != 0 && hp <= max_hp {
                bytes.to_mut()[offset..offset + 2].copy_from_slice(&hp.to_le_bytes());
                bytes.to_mut()[offset + 2..offset + 4].copy_from_slice(&max_hp.to_le_bytes());
            }
        }
        bytes
    }

    fn wild(&self, layout: Layout) -> Option<(EncounterKey, Vec<u8>)> {
        let flags = self.mem.word(layout.battle_flags)?;
        // Ordinary wild battles, Safari, roamers and wild legendaries. Trainer,
        // link, tutorial and demo flags are outside this mask.
        const WILD_FLAGS: u32 = 0x7485;
        if flags & !WILD_FLAGS != 0 {
            return None;
        }
        let opponent = self.mem.at(layout.enemy, PK3_SIZE)?;
        if !valid_pk3(opponent) || !self.opponents.iter().any(|mon| matches_mon(opponent, mon)) {
            return None;
        }
        let save = if layout.indirect_save_block {
            self.mem.word(layout.save_block)?
        } else {
            layout.save_block
        };
        let location = self.mem.at(save.checked_add(4)?, 2)?;
        let map = u16::from_be_bytes(location.try_into().ok()?);
        Some((
            EncounterKey {
                pid: word(opponent, 0)?,
                map,
                parent_map: map,
            },
            opponent.to_vec(),
        ))
    }
}

fn matches_mon(pk3: &[u8], mon: &[u8]) -> bool {
    half_word(mon, 0) != Some(0)
        && pk3[0x54] == mon[0x2A]
        && pk3[..4] == mon[0x48..0x4C]
        && pk3[4..8] == mon[0x54..0x58]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nuzlocke::{Source, Watch};
    use romp_proto::msg::RunnerMsg;

    fn pk3(pid: u32) -> [u8; PK3_SIZE] {
        let mut record = [0; PK3_SIZE];
        record[..4].copy_from_slice(&pid.to_le_bytes());
        let ot = 0x0102_0304u32;
        record[4..8].copy_from_slice(&ot.to_le_bytes());
        record[0x12] = 3;
        record[0x13] = 2;
        let key = pid ^ ot;
        let growth = usize::from(POSITIONS[(pid % 24) as usize * 4]) * 12;
        for chunk in record[0x20..0x50].as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&key.to_le_bytes());
        }
        record[0x20 + growth..0x24 + growth].copy_from_slice(&(key ^ 25).to_le_bytes());
        record[0x1C..0x1E].copy_from_slice(&25u16.to_le_bytes());
        record[0x54] = 5;
        record[0x56] = 19;
        record[0x58] = 22;
        record
    }

    fn set(ram: &mut [u8], address: u32, data: &[u8]) {
        let offset = (address & 0x00FF_FFFF) as usize;
        ram[offset..offset + data.len()].copy_from_slice(data);
    }

    #[test]
    fn gba_fallback_requires_every_member_and_reacquires() {
        let mut gba = Gba {
            layout: None,
            preferred: None,
            fire_leaf: false,
            found: None,
            clear_team: false,
            rom_species: None,
        };
        let mut ewram = vec![0; 0x40000];
        let first = pk3(8);
        let mut corrupt = pk3(17);
        corrupt[0x34] ^= 0x20;
        set(&mut ewram, EWRAM + 0x100, &[2, 0, 0, 0]);
        set(&mut ewram, EWRAM + 0x104, &first);
        set(&mut ewram, EWRAM + 0x168, &corrupt);
        assert!(gba.read(&ewram, &[], true, false).team.is_none());
        let second = pk3(17);
        set(&mut ewram, EWRAM + 0x168, &second);
        assert_eq!(
            gba.read(&ewram, &[], true, false).team.as_deref(),
            Some([first, second].concat().as_slice())
        );
        ewram[0x100..0x364].fill(0);
        let iwram_party = IWRAM + 0x2010;
        let mut iwram = vec![0; 0x8000];
        set(&mut iwram, iwram_party - 16, &[1, 0, 0, 0]);
        set(&mut iwram, iwram_party, &second);
        assert_eq!(
            gba.read(&ewram, &iwram, true, false).team.as_deref(),
            Some(second.as_slice())
        );
        assert_eq!(gba.found, Some(iwram_party));
    }

    fn battler(pk3: &[u8], hp: u8) -> [u8; BATTLE_MON_SIZE] {
        let mut mon = [0; BATTLE_MON_SIZE];
        mon[0] = 25;
        mon[0x28] = hp;
        mon[0x2A] = pk3[0x54];
        mon[0x2C] = pk3[0x58];
        mon[0x48..0x4C].copy_from_slice(&pk3[..4]);
        mon[0x54..0x58].copy_from_slice(&pk3[4..8]);
        mon
    }

    #[test]
    fn gba_battle_hp_and_wild_require_active_matching_battlers() {
        let layout = EMERALD;
        let mut watch = Watch::with_source(
            "BPEF".into(),
            Source::Gba(Gba {
                layout: Some(layout),
                preferred: Some(layout),
                fire_leaf: false,
                found: None,
                clear_team: false,
                rom_species: None,
            }),
        );
        let mut ewram = vec![0; 0x40000];
        let mut iwram = vec![0; 0x8000];
        let player = pk3(21);
        let opponent = pk3(22);
        set(&mut ewram, layout.count, &[1]);
        set(&mut ewram, layout.party, &player);
        set(&mut ewram, layout.enemy, &opponent);
        set(&mut ewram, layout.battlers, &[2]);
        set(&mut ewram, layout.positions, &[0, 1]);
        set(&mut ewram, layout.battle_mons, &battler(&player, 9));
        let enemy_mon = layout.battle_mons + BATTLE_MON_SIZE as u32;
        set(&mut ewram, enemy_mon, &battler(&opponent, 22));
        let save = EWRAM + 0x30000;
        set(&mut iwram, layout.save_block, &save.to_le_bytes());
        set(&mut ewram, save + 4, &[3, 1]);

        let [Some(RunnerMsg::NuzlockeTeam(Some(team))), None] =
            watch.update_gba(&ewram, &iwram, true, true)
        else {
            panic!("team outside battle")
        };
        assert_eq!(team.bytes, player);
        set(&mut iwram, layout.in_battle, &[2]);
        set(&mut ewram, layout.battle_flags, &[8]);
        let [Some(RunnerMsg::NuzlockeTeam(Some(team))), None] =
            watch.update_gba(&ewram, &iwram, true, true)
        else {
            panic!("HP during trainer battle")
        };
        assert_eq!(team.bytes[0x56], 9);
        assert_eq!(ewram[(layout.party - EWRAM) as usize + 0x56], 19);

        set(&mut ewram, layout.battle_flags, &[0]);
        set(&mut ewram, enemy_mon, &battler(&player, 22));
        assert_eq!(watch.update_gba(&ewram, &iwram, false, true), [None, None]);
        set(&mut ewram, enemy_mon, &battler(&opponent, 22));
        assert_eq!(watch.update_gba(&ewram, &iwram, false, true), [None, None]);
        let [None, Some(RunnerMsg::NuzlockeEncounter(Some(wild)))] =
            watch.update_gba(&ewram, &iwram, false, true)
        else {
            panic!("confirmed wild encounter")
        };
        assert_eq!((wild.map, wild.parent_map), (0x0301, 0x0301));
        assert_eq!(wild.opponent, opponent);
        assert_eq!(watch.update_gba(&ewram, &iwram, false, true), [None, None]);
        set(&mut iwram, layout.in_battle, &[0]);
        assert!(watch.update_gba(&ewram, &iwram, true, true)[0].is_some());
        assert_eq!(
            watch.update_gba(&ewram, &iwram, false, true),
            [None, Some(RunnerMsg::NuzlockeEncounter(None))]
        );
    }

    #[test]
    fn gba_is_hack_only_for_a_clear_party_team() {
        // Un layout non reconnu par SHA-1 ne suffit pas : le critère hack ne vise que
        // les équipes lues en clair (CFRU). Fiches chiffrées au hash inconnu = false.
        let mut gba = Gba {
            layout: None,
            preferred: Some(FIRE_LEAF),
            fire_leaf: true,
            found: None,
            clear_team: false,
            rom_species: None,
        };
        assert!(!gba.is_hack());
        // Fiches chiffrées vanilla, hash inconnu (ROM randomisée lue via `preferred`) :
        // hack = false, le mode Nuzlocke complet est conservé.
        let mut ewram = vec![0; 0x40000];
        set(&mut ewram, FIRE_LEAF.count, &[1]);
        set(&mut ewram, FIRE_LEAF.party, &pk3(5));
        assert!(gba.read(&ewram, &[], true, false).team.is_some());
        assert!(!gba.is_hack());
        // Fiches en clair (CFRU) : hack = true.
        let zone = clear_zone("kanto");
        let mut ewram = vec![0; 0x40000];
        set(&mut ewram, FIRE_LEAF.count, &zone[..1]);
        set(&mut ewram, FIRE_LEAF.party, &zone[1..]);
        assert!(gba.read(&ewram, &[], true, false).team.is_some());
        assert!(gba.is_hack());
    }

    #[test]
    fn team_packet_marks_hack_only_for_a_clear_party_team() {
        // Hack CFRU (layout None, équipe en clair) : le paquet part avec hack = true.
        let zone = clear_zone("kanto");
        let mut watch = Watch::with_source(
            "BPRF".into(),
            Source::Gba(Gba {
                layout: None,
                preferred: Some(FIRE_LEAF),
                fire_leaf: true,
                found: None,
                clear_team: false,
                rom_species: None,
            }),
        );
        let mut ewram = vec![0; 0x40000];
        set(&mut ewram, FIRE_LEAF.count, &zone[..1]);
        set(&mut ewram, FIRE_LEAF.party, &zone[1..]);
        let [Some(RunnerMsg::NuzlockeTeam(Some(team))), None] =
            watch.update_gba(&ewram, &[], true, false)
        else {
            panic!("équipe émise pour le hack en clair");
        };
        assert!(team.hack);
        // ROM vanilla reconnue (layout Some) : hack = false.
        let layout = EMERALD;
        let mut watch = Watch::with_source(
            "BPEE".into(),
            Source::Gba(Gba {
                layout: Some(layout),
                preferred: Some(layout),
                fire_leaf: false,
                found: None,
                clear_team: false,
                rom_species: None,
            }),
        );
        let mut ewram = vec![0; 0x40000];
        set(&mut ewram, layout.count, &[1]);
        set(&mut ewram, layout.party, &pk3(5));
        let [Some(RunnerMsg::NuzlockeTeam(Some(team))), None] =
            watch.update_gba(&ewram, &[], true, false)
        else {
            panic!("équipe émise pour la ROM vanilla");
        };
        assert!(!team.hack);
        // ROM modifiée au hash inconnu mais fiches chiffrées vanilla (randomisée) :
        // hack = false, le mode Nuzlocke complet est conservé côté Atelier.
        let mut watch = Watch::with_source(
            "BPRF".into(),
            Source::Gba(Gba {
                layout: None,
                preferred: Some(FIRE_LEAF),
                fire_leaf: true,
                found: None,
                clear_team: false,
                rom_species: None,
            }),
        );
        let mut ewram = vec![0; 0x40000];
        set(&mut ewram, FIRE_LEAF.count, &[1]);
        set(&mut ewram, FIRE_LEAF.party, &pk3(5));
        let [Some(RunnerMsg::NuzlockeTeam(Some(team))), None] =
            watch.update_gba(&ewram, &[], true, false)
        else {
            panic!("équipe émise pour la ROM randomisée");
        };
        assert!(!team.hack);
    }

    #[test]
    fn gba_hack_reusing_vanilla_header_has_no_battle_layout() {
        let mut bytes = vec![0; 0x1000000];
        bytes[0xAC..0xB0].copy_from_slice(b"BPEE");
        bytes[0xB2] = 0x96;
        let rom = LoadedRom {
            effective_path: "game.gba".into(),
            bytes: Some(bytes),
        };
        let (code, mut gba) = Gba::new(&rom).unwrap();
        assert_eq!(code, "BPEE");
        assert!(!gba.has_battle());
        let mut ewram = vec![0; 0x40000];
        let relocated_party = 0x0202_3A98;
        let starter = pk3(5);
        set(&mut ewram, relocated_party - 3, &[1]);
        set(&mut ewram, relocated_party, &starter);
        set(&mut ewram, relocated_party + PARTY_SIZE as u32, &pk3(11));
        assert_eq!(
            gba.read(&ewram, &[], true, false).team.as_deref(),
            Some(starter.as_slice())
        );
        assert_eq!(gba.found, Some(relocated_party));
        // Équipe chiffrée trouvée par balayage (hash inconnu) : pas un hack CFRU.
        assert!(!gba.is_hack());
    }

    /// Zones RAM d'équipe extraites des états mGBA de Kanto Reforged et Pokémon
    /// Unbound (compteur à 0x02024029, 600 octets à 0x02024284) : octet de
    /// compteur suivi des 600 octets, comme dans les fixtures de romp-pkmem.
    fn clear_zone(name: &str) -> &'static [u8] {
        match name {
            "unbound" => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../romp-pkmem/tests/fixtures/unbound_equipe.bin"
            )),
            "kanto" => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../romp-pkmem/tests/fixtures/kanto_reforged_equipe.bin"
            )),
            _ => unreachable!(),
        }
    }

    #[test]
    fn gba_hack_with_clear_party_emits_valid_pk3_team() {
        // (fixture, espèce, niveau, PV) attendus après conversion.
        for (name, species, level, hp) in [("unbound", 246u16, 10u8, 33u16), ("kanto", 1, 5, 19)] {
            let zone = clear_zone(name);
            let mut gba = Gba {
                layout: None,
                preferred: Some(FIRE_LEAF),
                fire_leaf: true,
                found: None,
                clear_team: false,
                rom_species: None,
            };
            let mut ewram = vec![0; 0x40000];
            set(&mut ewram, FIRE_LEAF.count, &zone[..1]);
            set(&mut ewram, FIRE_LEAF.party, &zone[1..]);
            let team = gba
                .read(&ewram, &[], true, false)
                .team
                .expect("équipe émise pour le hack en clair");
            assert!(gba.is_hack()); // fiches en clair (CFRU) : critère hack rempli
            assert_eq!(team.len(), usize::from(zone[0]) * PK3_SIZE);
            let record = &team[..PK3_SIZE];
            // L'équipe émise passe le validateur vanilla existant.
            assert!(valid_pk3(record));
            let decoded = romp_pkmem::gen3::decode_party(record).unwrap();
            assert_eq!(decoded.species, species);
            assert_eq!(decoded.level, level);
            assert_eq!(decoded.current_hp, hp);
            assert_eq!(decoded.max_hp, hp);
        }
    }

    /// ROM synthétique au format attendu par `rominfo::analyze` : en-tête GBA avec
    /// pointeur 0x144 vers une table de 252 noms (« ?????????? » puis « ESP1 » à
    /// « ESP251 »), table « index interne -> national » valant 1..=251. Assez pour
    /// que `resolve(i)` rende { national: i, nom: "ESP{i}" } pour 1..=251, fiable
    /// jusqu'à l'index 251 (préfixe Gen 3).
    fn rom_synthetique() -> Vec<u8> {
        const N: usize = 251;
        const ENTRY: usize = 11;
        let names_off = 0x200usize;
        let nat_off = (names_off + (N + 1) * ENTRY + 1) & !1;
        let mut rom = vec![0xFFu8; nat_off + N * 2 + 16];
        rom[0xAC..0xB8].copy_from_slice(b"BPRE01\x96\x00\x00\x00\x00\x00");
        rom[0x144..0x148].copy_from_slice(&(0x0800_0000u32 + names_off as u32).to_le_bytes());
        // Pointeur 0x148 incohérent : la borne par la table des attaques est ignorée.
        rom[0x148..0x14C].copy_from_slice(&0x0800_0100u32.to_le_bytes());
        let enc = |s: &str| -> Vec<u8> {
            s.chars()
                .map(|c| match c {
                    'A'..='Z' => 0xBB + (c as u8 - b'A'),
                    '0'..='9' => 0xA1 + (c as u8 - b'0'),
                    '?' => 0xAC,
                    _ => panic!("caractère non encodable en test : {c}"),
                })
                .collect()
        };
        for i in 0..=N {
            let name = if i == 0 {
                "??????????".to_string()
            } else {
                format!("ESP{i}")
            };
            let raw = enc(&name);
            let start = names_off + i * ENTRY;
            rom[start..start + raw.len()].copy_from_slice(&raw);
            rom[start + raw.len()] = 0xFF;
        }
        for k in 0..N {
            rom[nat_off + 2 * k..nat_off + 2 * k + 2]
                .copy_from_slice(&((k + 1) as u16).to_le_bytes());
        }
        rom
    }

    #[test]
    fn gba_hack_especes_lues_dans_la_rom() {
        // Fiche en clair d'Unbound (Embrylex, index interne 246 à +0x20) : convertie
        // en PK3 chiffré à l'émission, le déchiffrement de Growth redonne 246, que
        // l'analyse de la ROM synthétique résout en national 246 avec un vrai nom.
        let sp =
            romp_pkmem::rominfo::analyze(&rom_synthetique()).expect("ROM synthétique analysable");
        let zone = clear_zone("unbound");
        let mut watch = Watch::with_source(
            "BPRE".into(),
            Source::Gba(Gba {
                layout: None,
                preferred: Some(FIRE_LEAF),
                fire_leaf: true,
                found: None,
                clear_team: false,
                rom_species: Some(sp.clone()),
            }),
        );
        let mut ewram = vec![0; 0x40000];
        set(&mut ewram, FIRE_LEAF.count, &zone[..1]);
        set(&mut ewram, FIRE_LEAF.party, &zone[1..]);
        let [Some(RunnerMsg::NuzlockeTeam(Some(team))), None] =
            watch.update_gba(&ewram, &[], true, false)
        else {
            panic!("équipe émise pour le hack en clair");
        };
        assert_eq!(team.especes.len(), 1);
        assert_eq!(team.especes[0].national, 246);
        assert_eq!(team.especes[0].nom, "ESP246");
        // Fiche chiffrée vanilla (ROM randomisée, ex. Run & Bun) : la sous-structure
        // Growth est déchiffrée comme le fait le décodeur gen3.
        let gba = Gba {
            layout: None,
            preferred: Some(FIRE_LEAF),
            fire_leaf: true,
            found: None,
            clear_team: false,
            rom_species: Some(sp.clone()),
        };
        let especes = gba.especes_rom(&pk3(5));
        assert_eq!(especes.len(), 1);
        assert_eq!(especes[0].national, 25); // pk3(5) porte l'espèce interne 25
        assert_eq!(especes[0].nom, "ESP25");
        // ROM reconnue par SHA-1 (layout Some) : aucune espèce, même avec une analyse.
        let gba = Gba {
            layout: Some(EMERALD),
            preferred: Some(EMERALD),
            fire_leaf: false,
            found: None,
            clear_team: false,
            rom_species: Some(sp),
        };
        assert!(gba.especes_rom(&pk3(5)).is_empty());
        // ROM non analysable : vecteur vide.
        let gba = Gba {
            layout: None,
            rom_species: None,
            ..gba
        };
        assert!(gba.especes_rom(&pk3(5)).is_empty());
    }

    #[test]
    fn gba_clear_party_emits_nothing_when_invariants_fail() {
        let zone = clear_zone("unbound");
        let mut gba = Gba {
            layout: None,
            preferred: Some(FIRE_LEAF),
            fire_leaf: true,
            found: None,
            clear_team: false,
            rom_species: None,
        };
        let mut ewram = vec![0; 0x40000];
        set(&mut ewram, FIRE_LEAF.count, &zone[..1]);
        set(&mut ewram, FIRE_LEAF.party, &zone[1..]);
        // Emplacement au-delà du compteur non vide : aucune émission douteuse.
        let dirty = FIRE_LEAF.party + PK3_SIZE as u32;
        ewram[(dirty - EWRAM) as usize] = 1;
        assert!(gba.read(&ewram, &[], true, false).team.is_none());
        // Compteur hors de 1..=6 : idem.
        set(&mut ewram, FIRE_LEAF.count, &[7]);
        assert!(gba.read(&ewram, &[], true, false).team.is_none());
    }
}
