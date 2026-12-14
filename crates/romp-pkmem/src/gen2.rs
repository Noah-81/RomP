//! Décodeurs de la génération 2 (Or/Argent/Cristal) pour la mémoire du Game Boy.
//!
//! D'après `pret/pokegold` (`macros/ram.asm`, `ram/wram.asm`, `ram/sram.asm`) :
//! `box_struct` fait 32 octets, `party_struct` 48 octets, et toutes les données
//! Pokémon multi-octets sont BIG-endian (y compris dans le `.sav`), sauf le
//! checksum global qui est little-endian. L'octet espèce du struct est
//! directement le numéro du Pokédex National (1-251) ; dans la liste
//! d'espèces qui précède les structs (équipe et boîte), un œuf vaut 0xFD,
//! et une espèce 0 dans le struct signifie une case vide / invalide.
//!
//! Ce module est volontairement autonome : statut, DV et charmap sont
//! redéfinis ici plutôt que importés de `gen1`.

use thiserror::Error;

use crate::model::PokemonSnapshot;

/// Taille d'un Pokémon en boîte (`box_struct`).
pub const BOX_MON_SIZE: usize = 0x20;
/// Taille d'un Pokémon en équipe (`party_struct`).
pub const PARTY_MON_SIZE: usize = 0x30;
/// Taille d'un champ de nom : 10 caractères utiles + terminateur `0x50`.
pub const NAME_LENGTH: usize = 11;
/// Région équipe complète : count + 6 espèces + `0xFF` + 6 mons + 6 OT + 6 pseudos.
pub const PARTY_SIZE: usize = 1 + 7 + 6 * PARTY_MON_SIZE + 2 * 6 * NAME_LENGTH;
/// Région boîte active complète : count + 20 espèces + `0xFF` + 20 mons + 20 OT + 20 pseudos.
pub const BOX_SIZE: usize = 1 + 21 + 20 * BOX_MON_SIZE + 2 * 20 * NAME_LENGTH;

/// Adresses WRAM (WRAMX banque 1) de l'équipe, d'après `pokegold.sym`.
pub const WRAM_PARTY_COUNT: u16 = 0xDA22;
pub const WRAM_PARTY_SPECIES: u16 = 0xDA23;
pub const WRAM_PARTY_MONS: u16 = 0xDA2A;
pub const WRAM_PARTY_OT: u16 = 0xDB4A;
pub const WRAM_PARTY_NICKS: u16 = 0xDB8C;

/// Offsets dans un `.sav` de 32 KiB pour Or/Argent international.
pub const SAVE_PARTY: usize = 0x288A;
pub const SAVE_BOX: usize = 0x2D6C;
/// Variante Crystal international.
pub const CRYSTAL_SAVE_PARTY: usize = 0x2865;
pub const CRYSTAL_SAVE_BOX: usize = 0x2D10;

#[derive(Debug, Error)]
pub enum Gen2Error {
    #[error("tranche trop courte : {got} octets reçus, {want} attendus")]
    TooShort { got: usize, want: usize },
    #[error("case vide ou invalide (espèce 0 dans le struct)")]
    EmptySlot,
    #[error("espèce {0} hors limites (1-251)")]
    UnknownSpecies(u8),
    #[error("niveau {0} hors limites (1-100)")]
    InvalidLevel(u8),
    #[error("PV actuels ({current}) supérieurs aux PV max ({max})")]
    InvalidHp { current: u16, max: u16 },
    #[error("l'équipe contient {0} membres (6 max)")]
    InvalidCount(usize),
}

/// Statut d'un Pokémon, d'après l'octet de statut (0x20 en Gen 2, équipe seule).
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

/// DV d'un Pokémon Gen 2, même packing qu'en Gen 1 sur 2 octets (0x15-0x16).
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

/// Un Pokémon Gen 2 décodé. Les champs de statut et de stats calculées
/// n'existent qu'en équipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gen2Pokemon {
    /// Numéro du Pokédex National directement (1-251). Vaut 0 uniquement pour
    /// une case vide, ce qui est rejeté au décodage ; un œuf garde l'espèce
    /// réelle ici et n'est repéré que par le 0xFD de la liste d'espèces.
    pub species: u8,
    /// Mis à `true` par `decode_party_list` quand la liste d'espèces vaut 0xFD.
    pub is_egg: bool,
    pub held_item: u8,
    pub moves: [u8; 4],
    pub ot_id: u16,
    pub experience: u32,
    pub ev_hp: u16,
    pub ev_attack: u16,
    pub ev_defense: u16,
    pub ev_speed: u16,
    /// Alimente à la fois l'Attaque Spéciale et la Défense Spéciale.
    pub ev_special: u16,
    pub dvs: Dv,
    /// PP restants (6 bits de poids faible de chaque octet 0x17-0x1A).
    pub pp: [u8; 4],
    /// PP Up appliqués (2 bits de poids fort).
    pub pp_ups: [u8; 4],
    /// Amitié (ou cycles d'œuf si œuf).
    pub friendship: u8,
    /// Statut Pokérus (0x00 = sain).
    pub pokerus: u8,
    /// Données de capture (heure/niveau/sexe de l'OT, lieu en Crystal).
    pub catch_data: u16,
    /// Niveau (0x1F), présent en boîte comme en équipe.
    pub level: u8,
    /// Statut (0x20), présent uniquement en équipe.
    pub status: Option<Status>,
    pub current_hp: Option<u16>,
    pub max_hp: Option<u16>,
    pub attack: Option<u16>,
    pub defense: Option<u16>,
    pub speed: Option<u16>,
    pub sp_attack: Option<u16>,
    pub sp_defense: Option<u16>,
}

impl Gen2Pokemon {
    /// Décode un `box_struct` (32 octets, big-endian).
    pub fn decode_box(data: &[u8]) -> Result<Self, Gen2Error> {
        Self::decode(data, false)
    }

    /// Décode un `party_struct` (48 octets, big-endian).
    pub fn decode_party(data: &[u8]) -> Result<Self, Gen2Error> {
        Self::decode(data, true)
    }

    fn decode(data: &[u8], party: bool) -> Result<Self, Gen2Error> {
        let want = if party { PARTY_MON_SIZE } else { BOX_MON_SIZE };
        if data.len() < want {
            return Err(Gen2Error::TooShort {
                got: data.len(),
                want,
            });
        }
        let species = data[0x00];
        if species == 0 {
            return Err(Gen2Error::EmptySlot);
        }
        if species > 251 {
            return Err(Gen2Error::UnknownSpecies(species));
        }
        // Le struct contient l'espèce réelle même pour un œuf : le marqueur
        // 0xFD ne figure que dans la liste d'espèces, géré par l'appelant.
        let is_egg = false;
        let moves = [data[0x02], data[0x03], data[0x04], data[0x05]];
        let ot_id = u16_be(data, 0x06);
        let experience = u24_be(data, 0x08);
        let ev_hp = u16_be(data, 0x0B);
        let ev_attack = u16_be(data, 0x0D);
        let ev_defense = u16_be(data, 0x0F);
        let ev_speed = u16_be(data, 0x11);
        let ev_special = u16_be(data, 0x13);
        let dvs = Dv::from_bytes([data[0x15], data[0x16]]);
        let mut pp = [0u8; 4];
        let mut pp_ups = [0u8; 4];
        for (i, slot) in pp.iter_mut().zip(pp_ups.iter_mut()).enumerate() {
            let byte = data[0x17 + i];
            *slot.0 = byte & 0x3F;
            *slot.1 = byte >> 6;
        }
        let friendship = data[0x1B];
        let pokerus = data[0x1C];
        let catch_data = u16_be(data, 0x1D);
        let level = data[0x1F];
        if !(1..=100).contains(&level) {
            return Err(Gen2Error::InvalidLevel(level));
        }
        let (status, current_hp, max_hp, attack, defense, speed, sp_attack, sp_defense) = if party {
            let current_hp = u16_be(data, 0x22);
            let max_hp = u16_be(data, 0x24);
            if current_hp > max_hp {
                return Err(Gen2Error::InvalidHp {
                    current: current_hp,
                    max: max_hp,
                });
            }
            (
                Some(Status::from_byte(data[0x20])),
                Some(current_hp),
                Some(max_hp),
                Some(u16_be(data, 0x26)),
                Some(u16_be(data, 0x28)),
                Some(u16_be(data, 0x2A)),
                Some(u16_be(data, 0x2C)),
                Some(u16_be(data, 0x2E)),
            )
        } else {
            (None, None, None, None, None, None, None, None)
        };
        Ok(Gen2Pokemon {
            species,
            is_egg,
            held_item: data[0x01],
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
            friendship,
            pokerus,
            catch_data,
            level,
            status,
            current_hp,
            max_hp,
            attack,
            defense,
            speed,
            sp_attack,
            sp_defense,
        })
    }

    pub fn to_snapshot(&self, nickname: Option<String>) -> PokemonSnapshot {
        PokemonSnapshot {
            species: u16::from(self.species),
            form: None,
            level: Some(self.level),
            nickname,
            pid: None,
            ability: None,
            current_hp: self.current_hp,
            max_hp: self.max_hp,
            shiny: None,
            is_egg: Some(self.is_egg),
        }
    }
}

/// Un membre de l'équipe avec ses noms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartyMember {
    pub pokemon: Gen2Pokemon,
    pub ot_name: String,
    pub nickname: String,
}

/// Décode une région équipe complète (`data` commence au `count`) : count,
/// 6 espèces + `0xFF` (0xFD = œuf), 6 `party_struct`, 6 noms d'OT, 6 pseudos.
/// La liste d'espèces fait foi pour les œufs : un struct d'œuf contient
/// l'espèce réelle, seul l'octet 0xFD de la liste marque l'œuf.
pub fn decode_party_list(data: &[u8]) -> Result<Vec<PartyMember>, Gen2Error> {
    if data.len() < PARTY_SIZE {
        return Err(Gen2Error::TooShort {
            got: data.len(),
            want: PARTY_SIZE,
        });
    }
    let count = data[0] as usize;
    if count > 6 {
        return Err(Gen2Error::InvalidCount(count));
    }
    let mons = 1 + 7;
    let ots = mons + 6 * PARTY_MON_SIZE;
    let nicks = ots + 6 * NAME_LENGTH;
    let mut members = Vec::with_capacity(count);
    for i in 0..count {
        let mut pokemon = Gen2Pokemon::decode_party(&data[mons + i * PARTY_MON_SIZE..])?;
        pokemon.is_egg = data[1 + i] == 0xFD;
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

/// Décode un champ de nom de 11 octets avec la table de caractères Gen 2
/// (identique à la Gen 1 sur la plage standard) : lecture jusqu'au
/// terminateur `0x50` inclus.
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

    /// Pikachu (National 25 = index direct) niveau 50, 90/120 PV, paralysé.
    fn pikachu_party_bytes() -> [u8; PARTY_MON_SIZE] {
        let mut b = [0u8; PARTY_MON_SIZE];
        b[0x00] = 25; // espèce = numéro National
        b[0x01] = 0x00; // objet tenu
        b[0x06] = 0x12;
        b[0x07] = 0x34; // ID OT 0x1234, big-endian
        b[0x1F] = 50; // niveau
        b[0x20] = 0x40; // statut : PAR
        b[0x22] = 0x00;
        b[0x23] = 90; // PV actuels 90, big-endian
        b[0x24] = 0x00;
        b[0x25] = 120; // PV max 120
        b[0x26] = 0x00;
        b[0x27] = 80; // attaque
        b[0x28] = 0x00;
        b[0x29] = 60; // défense
        b[0x2A] = 0x00;
        b[0x2B] = 110; // vitesse
        b[0x2C] = 0x00;
        b[0x2D] = 70; // attaque spéciale
        b[0x2E] = 0x00;
        b[0x2F] = 65; // défense spéciale
        b
    }

    /// Surnom "PIKA" en charmap Gen 2, suivi de garbage après le terminateur.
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
        let mon = Gen2Pokemon::decode_party(&pikachu_party_bytes()).unwrap();
        assert_eq!(mon.species, 25);
        assert!(!mon.is_egg);
        assert_eq!(mon.level, 50);
        assert_eq!(mon.current_hp, Some(90));
        assert_eq!(mon.max_hp, Some(120));
        assert_eq!(mon.status, Some(Status::Paralyzed));
        assert_eq!(mon.ot_id, 0x1234);

        let snap = mon.to_snapshot(Some(decode_name(&pika_nickname())));
        assert_eq!(snap.species, 25);
        assert_eq!(snap.level, Some(50));
        assert_eq!(snap.current_hp, Some(90));
        assert_eq!(snap.max_hp, Some(120));
        assert_eq!(snap.nickname.as_deref(), Some("PIKA"));
        assert_eq!(snap.is_egg, Some(false));
    }

    #[test]
    fn decodes_party_list_with_nicknames() {
        let mut region = vec![0u8; PARTY_SIZE];
        region[0] = 1; // count
        region[1] = 25; // espèce du membre 0
        region[7] = 0xFF; // terminateur de la liste d'espèces
        let mon = pikachu_party_bytes();
        region[8..8 + PARTY_MON_SIZE].copy_from_slice(&mon);
        let nick = pika_nickname();
        let nicks = 8 + 6 * PARTY_MON_SIZE + 6 * NAME_LENGTH;
        region[nicks..nicks + NAME_LENGTH].copy_from_slice(&nick);

        let members = decode_party_list(&region).unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].pokemon.species, 25);
        assert_eq!(members[0].nickname, "PIKA");
        assert_eq!(members[0].pokemon.status, Some(Status::Paralyzed));
    }

    #[test]
    fn decodes_box_pokemon_without_status_or_computed_stats() {
        let mut b = [0u8; BOX_MON_SIZE];
        b[0x00] = 150; // Mewtwo, index = National direct
        b[0x1F] = 70; // niveau présent aussi en boîte
        let mon = Gen2Pokemon::decode_box(&b).unwrap();
        assert_eq!(mon.species, 150);
        assert_eq!(mon.level, 70);
        assert_eq!(mon.status, None);
        assert_eq!(mon.current_hp, None);
        assert_eq!(mon.max_hp, None);
    }

    #[test]
    fn zero_species_is_an_empty_slot_not_an_egg() {
        let mut b = [0u8; BOX_MON_SIZE];
        b[0x00] = 0x00; // case vide
        b[0x1F] = 5;
        assert!(matches!(
            Gen2Pokemon::decode_box(&b),
            Err(Gen2Error::EmptySlot)
        ));
    }

    #[test]
    fn egg_is_marked_by_0xfd_in_the_species_list() {
        let mut region = vec![0u8; PARTY_SIZE];
        region[0] = 1; // count
        region[1] = 0xFD; // œuf dans la liste d'espèces
        region[7] = 0xFF; // terminateur de la liste d'espèces
        let mut mon = pikachu_party_bytes();
        mon[0x00] = 25; // le struct contient l'espèce réelle
        region[8..8 + PARTY_MON_SIZE].copy_from_slice(&mon);

        let members = decode_party_list(&region).unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].pokemon.species, 25);
        assert!(members[0].pokemon.is_egg);
        assert_eq!(members[0].pokemon.to_snapshot(None).is_egg, Some(true));
        assert_eq!(members[0].pokemon.to_snapshot(None).species, 25);
    }

    #[test]
    fn status_round_trips_through_byte() {
        for (byte, status) in [
            (0x00, Status::None),
            (0x05, Status::Sleep(5)),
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
        assert_eq!(max.hp(), 15);
        assert_eq!(Dv::from_bytes([0x00, 0x00]).hp(), 0);
        assert_eq!(Dv::from_bytes([0x00, 0x01]).hp(), 0b0001);
    }

    #[test]
    fn decodes_name_charmap_until_terminator() {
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
            Gen2Pokemon::decode_party(&[0u8; 10]),
            Err(Gen2Error::TooShort { .. })
        ));
        let mut b = pikachu_party_bytes();
        b[0x00] = 0; // case vide
        assert!(matches!(
            Gen2Pokemon::decode_party(&b),
            Err(Gen2Error::EmptySlot)
        ));
        let mut b = pikachu_party_bytes();
        b[0x00] = 252; // espèce hors limites
        assert!(matches!(
            Gen2Pokemon::decode_party(&b),
            Err(Gen2Error::UnknownSpecies(252))
        ));
        let mut b = pikachu_party_bytes();
        b[0x1F] = 0; // niveau invalide
        assert!(matches!(
            Gen2Pokemon::decode_party(&b),
            Err(Gen2Error::InvalidLevel(0))
        ));
        let mut b = pikachu_party_bytes();
        b[0x24] = 0x00;
        b[0x25] = 10; // PV max < PV actuels
        assert!(matches!(
            Gen2Pokemon::decode_party(&b),
            Err(Gen2Error::InvalidHp { .. })
        ));
    }
}
