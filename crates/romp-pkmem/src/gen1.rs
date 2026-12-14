//! Décodeurs de la génération 1 (Rouge/Bleu/Jaune) pour la mémoire du Game Boy.
//!
//! D'après `pret/pokered` (`macros/ram.asm`, `ram/wram.asm`, `ram/sram.asm`) :
//! `box_struct` fait 33 octets, `party_struct` 44 octets, et toutes les valeurs
//! multi-octets sont big-endian. Les 33 premiers octets sont communs à la
//! boîte et à l'équipe ; l'équipe ajoute le niveau de combat et les stats
//! calculées.

use thiserror::Error;

use crate::model::PokemonSnapshot;

/// Taille d'un Pokémon en boîte (`box_struct`).
pub const BOX_MON_SIZE: usize = 0x21;
/// Taille d'un Pokémon en équipe (`party_struct`).
pub const PARTY_MON_SIZE: usize = 0x2C;
/// Taille d'un champ de nom : 10 caractères utiles + terminateur `0x50`.
pub const NAME_LENGTH: usize = 11;
/// Région équipe complète : count + 6 espèces + `0xFF` + 6 mons + 6 OT + 6 pseudos.
pub const PARTY_SIZE: usize = 1 + 7 + 6 * PARTY_MON_SIZE + 2 * 6 * NAME_LENGTH;
/// Région boîte active complète : count + 20 espèces + `0xFF` + 20 mons + 20 OT + 20 pseudos.
pub const BOX_SIZE: usize = 1 + 21 + 20 * BOX_MON_SIZE + 2 * 20 * NAME_LENGTH;

/// Adresses WRAM (WRAM0) de l'équipe, d'après `pokered.sym`.
pub const WRAM_PARTY_COUNT: u16 = 0xD163;
pub const WRAM_PARTY_SPECIES: u16 = 0xD164;
pub const WRAM_PARTY_MONS: u16 = 0xD16B;
pub const WRAM_PARTY_OT: u16 = 0xD273;
pub const WRAM_PARTY_NICKS: u16 = 0xD2B5;

/// Offsets dans un `.sav` de 32 KiB (SRAM en direct, banque 0) : équipe puis
/// copie vivante de la boîte active.
pub const SAVE_PARTY: usize = 0x2F2C;
pub const SAVE_BOX: usize = 0x30C0;

#[derive(Debug, Error)]
pub enum Gen1Error {
    #[error("tranche trop courte : {got} octets reçus, {want} attendus")]
    TooShort { got: usize, want: usize },
    #[error("espèce inconnue (index interne 0x{0:02X})")]
    UnknownSpecies(u8),
    #[error("niveau {0} hors limites (1-100)")]
    InvalidLevel(u8),
    #[error("PV actuels ({current}) supérieurs aux PV max ({max})")]
    InvalidHp { current: u16, max: u16 },
    #[error("l'équipe contient {0} membres (6 max)")]
    InvalidCount(usize),
}

/// Statut d'un Pokémon, d'après l'octet de statut (0x04 en Gen 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    None,
    /// Sommeil, bits 0-2 : compteur 1-7.
    Sleep(u8),
    Poison,
    Burn,
    Freeze,
    Paralyzed,
}

impl Status {
    pub fn from_byte(byte: u8) -> Self {
        let sleep = byte & 0x07;
        if sleep != 0 {
            Status::Sleep(sleep)
        } else if byte & 0x08 != 0 {
            Status::Poison
        } else if byte & 0x10 != 0 {
            Status::Burn
        } else if byte & 0x20 != 0 {
            Status::Freeze
        } else if byte & 0x40 != 0 {
            Status::Paralyzed
        } else {
            Status::None
        }
    }

    pub fn to_byte(self) -> u8 {
        match self {
            Status::None => 0x00,
            Status::Sleep(n) => n & 0x07,
            Status::Poison => 0x08,
            Status::Burn => 0x10,
            Status::Freeze => 0x20,
            Status::Paralyzed => 0x40,
        }
    }
}

/// DV d'un Pokémon Gen 1, empaquetés sur 2 octets (0x1B-0x1C).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dv {
    pub attack: u8,
    pub defense: u8,
    pub speed: u8,
    pub special: u8,
}

impl Dv {
    pub fn from_bytes(bytes: [u8; 2]) -> Self {
        Dv {
            attack: bytes[0] >> 4,
            defense: bytes[0] & 0x0F,
            speed: bytes[1] >> 4,
            special: bytes[1] & 0x0F,
        }
    }

    /// Le DV de PV n'est pas stocké : il est dérivé des quatre autres.
    pub fn hp(&self) -> u8 {
        ((self.attack & 1) << 3)
            | ((self.defense & 1) << 2)
            | ((self.speed & 1) << 1)
            | (self.special & 1)
    }
}

/// Un Pokémon Gen 1 décodé. Les champs après `pp_ups` n'existent qu'en équipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gen1Pokemon {
    /// Index interne Gen 1 (ordre de développement, pas le numéro National).
    pub species_index: u8,
    /// Numéro du Pokédex National (1-151).
    pub national_dex: u16,
    pub current_hp: u16,
    /// Niveau "box" (0x03), restauré à la sortie du PC.
    pub box_level: u8,
    pub status: Status,
    pub type1: u8,
    pub type2: u8,
    pub catch_rate: u8,
    pub moves: [u8; 4],
    pub ot_id: u16,
    pub experience: u32,
    pub ev_hp: u16,
    pub ev_attack: u16,
    pub ev_defense: u16,
    pub ev_speed: u16,
    pub ev_special: u16,
    pub dvs: Dv,
    /// PP restants (6 bits de poids faible de chaque octet 0x1D-0x20).
    pub pp: [u8; 4],
    /// PP Up appliqués (2 bits de poids fort).
    pub pp_ups: [u8; 4],
    /// Niveau "équipe" (0x21), celui utilisé en combat ; absent en boîte.
    pub level: Option<u8>,
    pub max_hp: Option<u16>,
    pub attack: Option<u16>,
    pub defense: Option<u16>,
    pub speed: Option<u16>,
    pub special: Option<u16>,
}

impl Gen1Pokemon {
    /// Décode un `box_struct` (33 octets).
    pub fn decode_box(data: &[u8]) -> Result<Self, Gen1Error> {
        Self::decode(data, false)
    }

    /// Décode un `party_struct` (44 octets).
    pub fn decode_party(data: &[u8]) -> Result<Self, Gen1Error> {
        Self::decode(data, true)
    }

    fn decode(data: &[u8], party: bool) -> Result<Self, Gen1Error> {
        let want = if party { PARTY_MON_SIZE } else { BOX_MON_SIZE };
        if data.len() < want {
            return Err(Gen1Error::TooShort {
                got: data.len(),
                want,
            });
        }
        let species_index = data[0x00];
        let national_dex = internal_index_to_national(species_index)
            .ok_or(Gen1Error::UnknownSpecies(species_index))?;
        let current_hp = u16_be(data, 0x01);
        let box_level = data[0x03];
        let status = Status::from_byte(data[0x04]);
        let moves = [data[0x08], data[0x09], data[0x0A], data[0x0B]];
        let ot_id = u16_be(data, 0x0C);
        let experience = u24_be(data, 0x0E);
        let ev_hp = u16_be(data, 0x11);
        let ev_attack = u16_be(data, 0x13);
        let ev_defense = u16_be(data, 0x15);
        let ev_speed = u16_be(data, 0x17);
        let ev_special = u16_be(data, 0x19);
        let dvs = Dv::from_bytes([data[0x1B], data[0x1C]]);
        let mut pp = [0u8; 4];
        let mut pp_ups = [0u8; 4];
        for (i, slot) in pp.iter_mut().zip(pp_ups.iter_mut()).enumerate() {
            let byte = data[0x1D + i];
            *slot.0 = byte & 0x3F;
            *slot.1 = byte >> 6;
        }
        let (level, max_hp, attack, defense, speed, special) = if party {
            let level = data[0x21];
            if !(1..=100).contains(&level) {
                return Err(Gen1Error::InvalidLevel(level));
            }
            let max_hp = u16_be(data, 0x22);
            if current_hp > max_hp {
                return Err(Gen1Error::InvalidHp {
                    current: current_hp,
                    max: max_hp,
                });
            }
            (
                Some(level),
                Some(max_hp),
                Some(u16_be(data, 0x24)),
                Some(u16_be(data, 0x26)),
                Some(u16_be(data, 0x28)),
                Some(u16_be(data, 0x2A)),
            )
        } else {
            if !(1..=100).contains(&box_level) {
                return Err(Gen1Error::InvalidLevel(box_level));
            }
            (None, None, None, None, None, None)
        };
        Ok(Gen1Pokemon {
            species_index,
            national_dex,
            current_hp,
            box_level,
            status,
            type1: data[0x05],
            type2: data[0x06],
            catch_rate: data[0x07],
            moves,
            ot_id,
            experience,
            ev_hp,
            ev_attack,
            ev_defense,
            ev_speed,
            ev_special,
            dvs,
            pp,
            pp_ups,
            level,
            max_hp,
            attack,
            defense,
            speed,
            special,
        })
    }

    pub fn to_snapshot(&self, nickname: Option<String>) -> PokemonSnapshot {
        PokemonSnapshot {
            species: self.national_dex,
            form: None,
            level: Some(self.level.unwrap_or(self.box_level)),
            nickname,
            pid: None,
            ability: None,
            current_hp: Some(self.current_hp),
            max_hp: self.max_hp,
            shiny: None,
            is_egg: Some(false),
        }
    }
}

/// Un membre de l'équipe avec ses noms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartyMember {
    pub pokemon: Gen1Pokemon,
    pub ot_name: String,
    pub nickname: String,
}

/// Décode une région équipe complète (`data` commence au `count`) : count,
/// 6 espèces + `0xFF`, 6 `party_struct`, 6 noms d'OT, 6 pseudos.
pub fn decode_party_list(data: &[u8]) -> Result<Vec<PartyMember>, Gen1Error> {
    if data.len() < PARTY_SIZE {
        return Err(Gen1Error::TooShort {
            got: data.len(),
            want: PARTY_SIZE,
        });
    }
    let count = data[0] as usize;
    if count > 6 {
        return Err(Gen1Error::InvalidCount(count));
    }
    let mons = 1 + 7;
    let ots = mons + 6 * PARTY_MON_SIZE;
    let nicks = ots + 6 * NAME_LENGTH;
    let mut members = Vec::with_capacity(count);
    for i in 0..count {
        let pokemon = Gen1Pokemon::decode_party(&data[mons + i * PARTY_MON_SIZE..])?;
        let ot_name = decode_name(&data[ots + i * NAME_LENGTH..ots + (i + 1) * NAME_LENGTH]);
        let nickname = decode_name(&data[nicks + i * NAME_LENGTH..nicks + (i + 1) * NAME_LENGTH]);
        members.push(PartyMember {
            pokemon,
            ot_name,
            nickname,
        });
    }
    Ok(members)
}

/// Convertit un index interne Gen 1 en numéro du Pokédex National.
/// Table d'après `pokered/constants/pokemon_constants.asm` ; les trois index
/// glitch (0xB6-0xB8) sont associés à l'espèce fossile/spectre correspondante.
/// Retourne `None` pour 0x00 (case vide) et les index hors table.
pub fn internal_index_to_national(index: u8) -> Option<u16> {
    const TABLE: &[(u8, u16)] = &[
        (0x01, 112),
        (0x02, 115),
        (0x03, 32),
        (0x04, 35),
        (0x05, 21),
        (0x06, 100),
        (0x07, 34),
        (0x08, 80),
        (0x09, 2),
        (0x0A, 103),
        (0x0B, 108),
        (0x0C, 102),
        (0x0D, 88),
        (0x0E, 94),
        (0x0F, 29),
        (0x10, 31),
        (0x11, 104),
        (0x12, 111),
        (0x13, 131),
        (0x14, 59),
        (0x15, 151),
        (0x16, 130),
        (0x17, 90),
        (0x18, 72),
        (0x19, 92),
        (0x1A, 123),
        (0x1B, 120),
        (0x1C, 9),
        (0x1D, 127),
        (0x1E, 114),
        (0x21, 58),
        (0x22, 95),
        (0x23, 22),
        (0x24, 16),
        (0x25, 79),
        (0x26, 64),
        (0x27, 75),
        (0x28, 113),
        (0x29, 67),
        (0x2A, 122),
        (0x2B, 106),
        (0x2C, 107),
        (0x2D, 24),
        (0x2E, 47),
        (0x2F, 54),
        (0x30, 96),
        (0x31, 76),
        (0x33, 126),
        (0x35, 125),
        (0x36, 82),
        (0x37, 109),
        (0x39, 56),
        (0x3A, 86),
        (0x3B, 50),
        (0x3C, 128),
        (0x40, 83),
        (0x41, 48),
        (0x42, 149),
        (0x46, 84),
        (0x47, 60),
        (0x48, 124),
        (0x49, 146),
        (0x4A, 144),
        (0x4B, 145),
        (0x4C, 132),
        (0x4D, 52),
        (0x4E, 98),
        (0x52, 37),
        (0x53, 38),
        (0x54, 25),
        (0x55, 26),
        (0x58, 147),
        (0x59, 148),
        (0x5A, 140),
        (0x5B, 141),
        (0x5C, 116),
        (0x5D, 117),
        (0x60, 27),
        (0x61, 28),
        (0x62, 138),
        (0x63, 139),
        (0x64, 39),
        (0x65, 40),
        (0x66, 133),
        (0x67, 136),
        (0x68, 135),
        (0x69, 134),
        (0x6A, 66),
        (0x6B, 41),
        (0x6C, 23),
        (0x6D, 46),
        (0x6E, 61),
        (0x6F, 62),
        (0x70, 13),
        (0x71, 14),
        (0x72, 15),
        (0x74, 85),
        (0x75, 57),
        (0x76, 51),
        (0x77, 49),
        (0x78, 87),
        (0x7B, 10),
        (0x7C, 11),
        (0x7D, 12),
        (0x7E, 68),
        (0x80, 55),
        (0x81, 97),
        (0x82, 42),
        (0x83, 150),
        (0x84, 143),
        (0x85, 129),
        (0x88, 89),
        (0x8A, 99),
        (0x8B, 91),
        (0x8D, 101),
        (0x8E, 36),
        (0x8F, 110),
        (0x90, 53),
        (0x91, 105),
        (0x93, 93),
        (0x94, 63),
        (0x95, 65),
        (0x96, 17),
        (0x97, 18),
        (0x98, 121),
        (0x99, 1),
        (0x9A, 3),
        (0x9B, 73),
        (0x9D, 118),
        (0x9E, 119),
        (0xA3, 77),
        (0xA4, 78),
        (0xA5, 19),
        (0xA6, 20),
        (0xA7, 33),
        (0xA8, 30),
        (0xA9, 74),
        (0xAA, 137),
        (0xAB, 142),
        (0xAD, 81),
        (0xB0, 4),
        (0xB1, 7),
        (0xB2, 5),
        (0xB3, 8),
        (0xB4, 6),
        (0xB6, 141),
        (0xB7, 142),
        (0xB8, 105),
        (0xB9, 43),
        (0xBA, 44),
        (0xBB, 45),
        (0xBC, 69),
        (0xBD, 70),
        (0xBE, 71),
    ];
    TABLE
        .binary_search_by_key(&index, |&(i, _)| i)
        .ok()
        .map(|pos| TABLE[pos].1)
}

/// Décode un champ de nom de 11 octets avec la table de caractères Gen 1
/// (`constants/charmap.asm`) : lecture jusqu'au terminateur `0x50` inclus.
pub fn decode_name(field: &[u8]) -> String {
    let mut out = String::new();
    for &b in field {
        match b {
            0x50 => break,
            0x7F => out.push(' '),
            0x80..=0x99 => out.push((b - 0x80 + b'A') as char),
            0x9A => out.push('('),
            0x9B => out.push(')'),
            0x9C => out.push(':'),
            0x9D => out.push(';'),
            0x9E => out.push('['),
            0x9F => out.push(']'),
            0xA0..=0xB9 => out.push((b - 0xA0 + b'a') as char),
            0xBA => out.push('é'),
            0xBB..=0xBF => out.push_str(["'d", "'l", "'s", "'t", "'v"][(b - 0xBB) as usize]),
            0xE0 => out.push('\''),
            0xE1 => out.push_str("PK"),
            0xE2 => out.push_str("MN"),
            0xE3 => out.push('-'),
            0xE6 => out.push('?'),
            0xE7 => out.push('!'),
            0xE8 => out.push('.'),
            0xEF => out.push('♂'),
            0xF3 => out.push('/'),
            0xF4 => out.push(','),
            0xF5 => out.push('♀'),
            0xF6..=0xFF => out.push((b - 0xF6 + b'0') as char),
            _ => out.push('?'),
        }
    }
    out
}

fn u16_be(data: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([data[off], data[off + 1]])
}

fn u24_be(data: &[u8], off: usize) -> u32 {
    u32::from(data[off]) << 16 | u32::from(data[off + 1]) << 8 | u32::from(data[off + 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pikachu (index interne 0x54) niveau 50, 90/120 PV, empoisonné.
    fn pikachu_party_bytes() -> [u8; PARTY_MON_SIZE] {
        let mut b = [0u8; PARTY_MON_SIZE];
        b[0x00] = 0x54;
        b[0x02] = 90; // PV actuels 90, big-endian (0x00 0x5A)
        b[0x03] = 50; // niveau box
        b[0x04] = 0x08; // statut : PSN
        b[0x21] = 50; // niveau équipe
        b[0x23] = 120; // PV max 120, big-endian (0x00 0x78)
        b[0x25] = 80; // attaque 80, big-endian
        b[0x27] = 60; // défense 60, big-endian
        b[0x29] = 110; // vitesse 110, big-endian
        b[0x2B] = 70; // spécial 70, big-endian
        b[0x0C] = 0x12;
        b[0x0D] = 0x34; // ID OT 0x1234, big-endian
        b[0x0E] = 0x01;
        b[0x0F] = 0x00;
        b[0x10] = 0x00; // expérience 65536, big-endian
        b[0x11] = 0xFF;
        b[0x12] = 0xFF; // EV PV 65535, big-endian
        b
    }

    /// Surnom "PIKA" en charmap Gen 1, suivi de garbage après le terminateur.
    fn pika_nickname() -> [u8; NAME_LENGTH] {
        let mut n = [0xFFu8; NAME_LENGTH];
        n[0] = 0x8F; // P
        n[1] = 0x88; // I
        n[2] = 0x8A; // K
        n[3] = 0x80; // A
        n[4] = 0x50; // terminateur
        n
    }

    #[test]
    fn decodes_party_pokemon() {
        let mon = Gen1Pokemon::decode_party(&pikachu_party_bytes()).unwrap();
        assert_eq!(mon.species_index, 0x54);
        assert_eq!(mon.national_dex, 25);
        assert_eq!(mon.level, Some(50));
        assert_eq!(mon.box_level, 50);
        assert_eq!(mon.current_hp, 90);
        assert_eq!(mon.max_hp, Some(120));
        assert_eq!(mon.status, Status::Poison);
        assert_eq!(mon.ot_id, 0x1234);
        assert_eq!(mon.experience, 65536);
        assert_eq!(mon.ev_hp, 65535);
        assert_eq!(mon.attack, Some(80));
        assert_eq!(mon.defense, Some(60));
        assert_eq!(mon.speed, Some(110));
        assert_eq!(mon.special, Some(70));

        let snap = mon.to_snapshot(Some(decode_name(&pika_nickname())));
        assert_eq!(snap.species, 25);
        assert_eq!(snap.level, Some(50));
        assert_eq!(snap.current_hp, Some(90));
        assert_eq!(snap.max_hp, Some(120));
        assert_eq!(snap.nickname.as_deref(), Some("PIKA"));
    }

    #[test]
    fn decodes_party_list_with_nicknames() {
        let mut region = vec![0u8; PARTY_SIZE];
        region[0] = 1; // count
        region[1] = 0x54; // espèce du membre 0
        region[7] = 0xFF; // terminateur de la liste d'espèces
        let mon = pikachu_party_bytes();
        region[8..8 + PARTY_MON_SIZE].copy_from_slice(&mon);
        let nick = pika_nickname();
        let nicks = 8 + 6 * PARTY_MON_SIZE + 6 * NAME_LENGTH;
        region[nicks..nicks + NAME_LENGTH].copy_from_slice(&nick);

        let members = decode_party_list(&region).unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].pokemon.national_dex, 25);
        assert_eq!(members[0].nickname, "PIKA");
        assert_eq!(members[0].pokemon.status, Status::Poison);
    }

    #[test]
    fn decodes_box_pokemon_without_computed_stats() {
        let mut b = [0u8; BOX_MON_SIZE];
        b[0x00] = 0x99; // index interne Bulbasaur -> National 1
        b[0x02] = 30; // PV actuels 30, big-endian
        b[0x03] = 12; // niveau box, seul niveau disponible
        b[0x04] = 0x03; // sommeil, compteur 3
        let mon = Gen1Pokemon::decode_box(&b).unwrap();
        assert_eq!(mon.national_dex, 1);
        assert_eq!(mon.level, None);
        assert_eq!(mon.max_hp, None);
        assert_eq!(mon.status, Status::Sleep(3));
        assert_eq!(mon.to_snapshot(None).level, Some(12));
    }

    #[test]
    fn status_round_trips_through_byte() {
        for (byte, status) in [
            (0x00, Status::None),
            (0x07, Status::Sleep(7)),
            (0x08, Status::Poison),
            (0x10, Status::Burn),
            (0x20, Status::Freeze),
            (0x40, Status::Paralyzed),
        ] {
            assert_eq!(Status::from_byte(byte), status);
            assert_eq!(Status::from_byte(status.to_byte()), status);
        }
    }

    #[test]
    fn dv_hp_is_derived_from_the_other_dvs() {
        let max = Dv::from_bytes([0xFF, 0xFF]);
        assert_eq!(
            max,
            Dv {
                attack: 15,
                defense: 15,
                speed: 15,
                special: 15
            }
        );
        assert_eq!(max.hp(), 15);
        let zero = Dv::from_bytes([0x00, 0x00]);
        assert_eq!(zero.hp(), 0);
        // Seuls les bits de poids faible comptent pour le DV PV.
        assert_eq!(Dv::from_bytes([0x00, 0x01]).hp(), 0b0001);
        assert_eq!(Dv::from_bytes([0x10, 0x00]).hp(), 0b1000);
    }

    #[test]
    fn species_table_covers_national_dex_1_to_151() {
        assert_eq!(internal_index_to_national(0x00), None);
        assert_eq!(internal_index_to_national(0xFF), None);
        assert_eq!(internal_index_to_national(0x01), Some(112)); // Rhyhorn -> Rhydon
        assert_eq!(internal_index_to_national(0x15), Some(151)); // Mew
        assert_eq!(internal_index_to_national(0x99), Some(1)); // Bulbasaur
        assert_eq!(internal_index_to_national(0xB8), Some(105)); // spectre -> Marowak
        let mut nationals: Vec<u16> = (0x01..=0xFFu8)
            .filter_map(internal_index_to_national)
            .filter(|&n| (1..=151).contains(&n))
            .collect();
        nationals.sort_unstable();
        nationals.dedup();
        assert_eq!(nationals, (1..=151).collect::<Vec<u16>>());
    }

    #[test]
    fn decodes_name_charmap_until_terminator() {
        // "SALUT" en majuscules + espace + "1", terminateur, puis du garbage.
        let mut n = [0xEEu8; NAME_LENGTH];
        n[0] = 0x92; // S
        n[1] = 0x80; // A
        n[2] = 0x8B; // L
        n[3] = 0x94; // U
        n[4] = 0x93; // T
        n[5] = 0x7F; // espace
        n[6] = 0xF7; // 1
        n[7] = 0x50;
        assert_eq!(decode_name(&n), "SALUT 1");
    }

    #[test]
    fn rejects_invalid_records() {
        assert!(matches!(
            Gen1Pokemon::decode_party(&[0u8; 10]),
            Err(Gen1Error::TooShort { .. })
        ));
        let mut b = pikachu_party_bytes();
        b[0x00] = 0xFF; // index glitch hors table
        assert!(matches!(
            Gen1Pokemon::decode_party(&b),
            Err(Gen1Error::UnknownSpecies(0xFF))
        ));
        let mut b = pikachu_party_bytes();
        b[0x21] = 0; // niveau invalide
        assert!(matches!(
            Gen1Pokemon::decode_party(&b),
            Err(Gen1Error::InvalidLevel(0))
        ));
        let mut b = pikachu_party_bytes();
        b[0x23] = 10; // PV max 10 < PV actuels 90, big-endian
        assert!(matches!(
            Gen1Pokemon::decode_party(&b),
            Err(Gen1Error::InvalidHp { .. })
        ));
    }
}
