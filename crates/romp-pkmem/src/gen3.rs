//! Décodeur des Pokémon de génération 3 (format PK3 de 100 octets, en équipe).

use thiserror::Error;

use crate::model::PokemonSnapshot;

pub const PK3_PARTY_SIZE: usize = 100;
pub(crate) const BATTLE_MON_SIZE: usize = 0x58;

const DATA_START: usize = 32;
const DATA_LEN: usize = 48;
const SUBSTRUCT_LEN: usize = 12;

/// Ordre des sous-structures (G, A, E, M) selon `PID % 24`.
const ORDERS: [&[u8; 4]; 24] = [
    b"GAEM", b"GAME", b"GEAM", b"GEMA", b"GMAE", b"GMEA", b"AGEM", b"AGME", b"AEGM", b"AEMG",
    b"AMGE", b"AMEG", b"EGAM", b"EGMA", b"EAGM", b"EAMG", b"EMGA", b"EMAG", b"MGAE", b"MGEA",
    b"MAGE", b"MAEG", b"MEGA", b"MEAG",
];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Gen3Error {
    #[error("taille PK3 invalide : {0} octets (attendu {PK3_PARTY_SIZE})")]
    BadLength(usize),
    #[error("somme de contrôle invalide : calculée {computed:#06x}, stockée {stored:#06x}")]
    BadChecksum { computed: u16, stored: u16 },
    #[error("espèce interne invalide ou emplacement vide : {0}")]
    BadSpecies(u16),
}

/// Statut majeur d'un Pokémon de génération 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    None,
    /// Tours de sommeil restants.
    Sleep(u8),
    Poison,
    Burn,
    Freeze,
    Paralysis,
    BadPoison,
}

impl Status {
    fn from_bits(bits: u32) -> Self {
        // Le sommeil occupe les bits 0 à 2, les autres statuts un bit chacun.
        let sleep = (bits & 0b111) as u8;
        if sleep != 0 {
            Self::Sleep(sleep)
        } else if bits & 0x80 != 0 {
            Self::BadPoison
        } else if bits & 0x40 != 0 {
            Self::Paralysis
        } else if bits & 0x20 != 0 {
            Self::Freeze
        } else if bits & 0x10 != 0 {
            Self::Burn
        } else if bits & 0x08 != 0 {
            Self::Poison
        } else {
            Self::None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gen3Pokemon {
    pub pid: u32,
    pub ot_id: u32,
    /// Numéro du Pokédex national (converti depuis l'index interne).
    pub species: u16,
    pub level: u8,
    pub current_hp: u16,
    pub max_hp: u16,
    pub status: Status,
    pub nickname: String,
    pub is_egg: bool,
}

impl Gen3Pokemon {
    pub fn shiny(&self) -> bool {
        let tid_sid = (self.ot_id >> 16) ^ (self.ot_id & 0xFFFF);
        (tid_sid ^ (self.pid >> 16) ^ (self.pid & 0xFFFF)) < 8
    }

    pub fn to_snapshot(&self) -> PokemonSnapshot {
        PokemonSnapshot {
            species: self.species,
            form: None,
            level: Some(self.level),
            nickname: Some(self.nickname.clone()),
            pid: Some(self.pid),
            // Le talent dépend de l'espèce : il faudrait une table que ce module n'a pas.
            ability: None,
            current_hp: Some(self.current_hp),
            max_hp: Some(self.max_hp),
            shiny: Some(self.shiny()),
            is_egg: Some(self.is_egg),
        }
    }
}

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Index interne gen 3 vers numéro national. Les index 252 à 276 sont vides.
fn national_species(internal: u16) -> Option<u16> {
    match internal {
        1..=251 => Some(internal),
        277..=411 => Some(internal - 25),
        _ => None,
    }
}

/// Décode un caractère de la table propriétaire de la génération 3 (version
/// occidentale). Les ROM françaises utilisent en plus des accents dans les
/// octets 0x01..=0x1F (0x06 = É, 0x1A = è, 0x1B = é, etc.) et la ponctuation
/// ASCII dans 0x21..=0x3F. Tout octet inconnu devient '?' : jamais de panique.
pub(crate) fn decode_char(b: u8) -> char {
    match b {
        0x00 => ' ',
        0x01..=0x15 => "ÀÁÂÇÈÉÊËÌÎÏÒÓÔÕÖÙÚÛÜÝ"
            .chars()
            .nth((b - 0x01) as usize)
            .unwrap_or('?'),
        0x16..=0x1F => "àáâçèéêëìí".chars().nth((b - 0x16) as usize).unwrap_or('?'),
        0x21..=0x2F => "!\"#$%&'()*+,-./"
            .chars()
            .nth((b - 0x21) as usize)
            .unwrap_or('?'),
        0x30..=0x39 => char::from(b'0' + (b - 0x30)),
        0x3A..=0x3F => ":;<=>?".chars().nth((b - 0x3A) as usize).unwrap_or('?'),
        0x61..=0x7A => char::from(b'a' + (b - 0x61)),
        0xA1..=0xAA => char::from(b'0' + (b - 0xA1)),
        0xAB => '!',
        0xAC => '?',
        0xAD => '.',
        0xAE => '-',
        0xAF => '…',
        0xB1 => '\'',
        0xB5 => '♂',
        0xB6 => '♀',
        0xB8 => ',',
        0xBB..=0xD4 => char::from(b'A' + (b - 0xBB)),
        0xD5..=0xEE => char::from(b'a' + (b - 0xD5)),
        0xEF => 'é',
        _ => '?',
    }
}

/// Indique si un octet peut faire partie d'une chaîne de caractères Gen 3
/// occidentale (hors terminateur 0xFF) : accents 0x01..=0x1F, ponctuation et
/// chiffres ASCII 0x21..=0x3F, minuscules 0x61..=0x7A, bloc graphique 0xA1..=0xF4.
pub(crate) fn is_gen3_text_byte(b: u8) -> bool {
    (0x01..=0x1F).contains(&b)
        || (0x21..=0x3F).contains(&b)
        || (0x61..=0x7A).contains(&b)
        || (0xA1..=0xF4).contains(&b)
        || b == 0x00
}

fn decode_nickname(raw: &[u8]) -> String {
    raw.iter()
        .take_while(|&&b| b != 0xFF)
        .map(|&b| decode_char(b))
        .collect()
}

/// Déchiffre et remet dans l'ordre G, A, E, M les 48 octets de données.
fn unshuffle(bytes: &[u8], pid: u32, ot_id: u32) -> [u8; DATA_LEN] {
    let key = pid ^ ot_id;
    let mut plain = [0u8; DATA_LEN];
    for (i, chunk) in bytes[DATA_START..DATA_START + DATA_LEN]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
    {
        let word = u32_at(chunk, 0) ^ key;
        plain[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }

    let order = ORDERS[(pid % 24) as usize];
    let mut out = [0u8; DATA_LEN];
    for (slot, kind) in order.iter().enumerate() {
        let dest = match kind {
            b'G' => 0,
            b'A' => 1,
            b'E' => 2,
            _ => 3,
        };
        out[dest * SUBSTRUCT_LEN..(dest + 1) * SUBSTRUCT_LEN]
            .copy_from_slice(&plain[slot * SUBSTRUCT_LEN..(slot + 1) * SUBSTRUCT_LEN]);
    }
    out
}

/// Jeu de caractères de la génération 3 (version occidentale) : l'espace, puis
/// les caractères graphiques 0xA1..=0xF4. 0xFF est le terminateur de chaîne.
fn is_gen3_char(b: u8) -> bool {
    b == 0x00 || (0xA1..=0xF4).contains(&b)
}

/// Détecte une fiche « en clair » de ROM hack : même champs hors données qu'un PK3
/// vanilla, mais les 48 octets de données ne sont pas chiffrés (ordre fixe
/// G A E M) et le checksum à 0x1C vaut 0. Un PK3 vanilla a un checksum non nul
/// et reste traité par le chemin existant.
pub fn looks_clear_pk3(bytes: &[u8]) -> bool {
    if bytes.len() != PK3_PARTY_SIZE {
        return false;
    }
    if u16_at(bytes, 0x20) == 0
        || !(1..=100).contains(&bytes[0x54])
        || bytes[0x13] & 3 != 2
        || u16_at(bytes, 0x1C) != 0
    {
        return false;
    }
    let hp = u16_at(bytes, 0x56);
    let max_hp = u16_at(bytes, 0x58);
    if hp == 0 || hp > max_hp {
        return false;
    }
    // Surnom valide terminé par 0xFF ; un surnom de 10 caractères n'a pas de
    // terminateur, auquel cas les 10 octets doivent être des caractères valides.
    let nick = &bytes[8..18];
    match nick.iter().position(|&b| b == 0xFF) {
        Some(end) => nick[..end].iter().all(|&b| is_gen3_char(b)),
        None => nick.iter().all(|&b| is_gen3_char(b)),
    }
}

/// Convertit une fiche en clair (données en ordre fixe G A E M, checksum nul) en
/// fiche PK3 chiffrée vanilla équivalente : sous-structures placées selon
/// `PID % 24`, chaque mot de 32 bits XOR la clé `PID ^ OT ID`, et checksum égal à
/// la somme des mots de 16 bits des 48 octets de données EN CLAIR.
pub fn pk3_from_clear(clear: &[u8]) -> Option<[u8; PK3_PARTY_SIZE]> {
    if clear.len() != PK3_PARTY_SIZE {
        return None;
    }
    let mut out = [0u8; PK3_PARTY_SIZE];
    out.copy_from_slice(clear);
    let pid = u32_at(clear, 0);
    let key = pid ^ u32_at(clear, 4);
    let data = &clear[DATA_START..DATA_START + DATA_LEN];
    let order = ORDERS[(pid % 24) as usize];
    for (slot, kind) in order.iter().enumerate() {
        let src = match kind {
            b'G' => 0,
            b'A' => 1,
            b'E' => 2,
            _ => 3,
        } * SUBSTRUCT_LEN;
        for (j, word) in data[src..src + SUBSTRUCT_LEN]
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
        {
            let enc = u32_at(word, 0) ^ key;
            let off = DATA_START + slot * SUBSTRUCT_LEN + j * 4;
            out[off..off + 4].copy_from_slice(&enc.to_le_bytes());
        }
    }
    let checksum = data
        .as_chunks::<2>()
        .0
        .iter()
        .fold(0u16, |sum, c| sum.wrapping_add(u16_at(c, 0)));
    out[0x1C..0x1E].copy_from_slice(&checksum.to_le_bytes());
    Some(out)
}

/// Index d'espèce interne d'une fiche PK3 de 100 octets : le u16 en tête de la
/// sous-structure Growth, après déchiffrement et remise en ordre G A E M.
/// Ne vérifie pas la somme de contrôle (appelé sur des fiches déjà validées
/// ailleurs) ; None si la fiche n'a pas la taille d'un PK3.
pub fn internal_species(bytes: &[u8]) -> Option<u16> {
    if bytes.len() != PK3_PARTY_SIZE {
        return None;
    }
    let data = unshuffle(bytes, u32_at(bytes, 0), u32_at(bytes, 4));
    Some(u16_at(&data, 0))
}

/// Décode un Pokémon d'équipe de 100 octets, en vérifiant la somme de contrôle.
pub fn decode_party(bytes: &[u8]) -> Result<Gen3Pokemon, Gen3Error> {
    if bytes.len() != PK3_PARTY_SIZE {
        return Err(Gen3Error::BadLength(bytes.len()));
    }
    let pid = u32_at(bytes, 0);
    let ot_id = u32_at(bytes, 4);
    let data = unshuffle(bytes, pid, ot_id);

    let computed = data
        .as_chunks::<2>()
        .0
        .iter()
        .fold(0u16, |sum, c| sum.wrapping_add(u16_at(c, 0)));
    let stored = u16_at(bytes, 28);
    if computed != stored {
        return Err(Gen3Error::BadChecksum { computed, stored });
    }

    // Growth commence à 0 : l'espèce interne est son premier mot.
    let internal = u16_at(&data, 0);
    let species = national_species(internal).ok_or(Gen3Error::BadSpecies(internal))?;
    // Misc commence à 24 : le mot d'IV, d'œuf et de talent est à +4.
    let is_egg = u32_at(&data, 3 * SUBSTRUCT_LEN + 4) & (1 << 30) != 0;

    Ok(Gen3Pokemon {
        pid,
        ot_id,
        species,
        level: bytes[84],
        current_hp: u16_at(bytes, 86),
        max_hp: u16_at(bytes, 88),
        status: Status::from_bits(u32_at(bytes, 80)),
        nickname: decode_nickname(&bytes[8..18]),
        is_egg,
    })
}

/// Décode la copie RAM d'un combattant, dont les champs sont en clair.
pub(crate) fn decode_battle(bytes: &[u8; BATTLE_MON_SIZE]) -> Result<PokemonSnapshot, Gen3Error> {
    let internal = u16_at(bytes, 0);
    let species = national_species(internal).ok_or(Gen3Error::BadSpecies(internal))?;
    let mut snapshot = Gen3Pokemon {
        pid: u32_at(bytes, 0x48),
        ot_id: u32_at(bytes, 0x54),
        species,
        level: bytes[0x2A],
        current_hp: u16_at(bytes, 0x28),
        max_hp: u16_at(bytes, 0x2C),
        status: Status::from_bits(u32_at(bytes, 0x4C)),
        nickname: decode_nickname(&bytes[0x30..0x3B]),
        is_egg: bytes[0x17] & 0x40 != 0,
    }
    .to_snapshot();
    snapshot.ability = Some(u16::from(bytes[0x20]));
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Construit un PK3 chiffré, pour tester le décodeur de bout en bout.
    fn build(pid: u32, ot_id: u32, internal_species: u16, egg: bool) -> [u8; PK3_PARTY_SIZE] {
        let mut sub = [[0u8; SUBSTRUCT_LEN]; 4]; // G, A, E, M
        sub[0][0..2].copy_from_slice(&internal_species.to_le_bytes());
        sub[1][0..2].copy_from_slice(&33u16.to_le_bytes());
        sub[2][0] = 252;
        let iv = 0x1234_5678 | (u32::from(egg) << 30);
        sub[3][4..8].copy_from_slice(&iv.to_le_bytes());

        let checksum = sub
            .iter()
            .flatten()
            .copied()
            .collect::<Vec<u8>>()
            .as_chunks::<2>()
            .0
            .iter()
            .fold(0u16, |s, c| s.wrapping_add(u16_at(c, 0)));

        let mut b = [0u8; PK3_PARTY_SIZE];
        b[0..4].copy_from_slice(&pid.to_le_bytes());
        b[4..8].copy_from_slice(&ot_id.to_le_bytes());
        let name = [0xC2, 0xD9, 0xE0, 0xE0, 0xE3, 0xFF]; // « Hello »
        b[8..8 + name.len()].copy_from_slice(&name);
        b[28..30].copy_from_slice(&checksum.to_le_bytes());

        let key = pid ^ ot_id;
        for (slot, kind) in ORDERS[(pid % 24) as usize].iter().enumerate() {
            let idx = match kind {
                b'G' => 0,
                b'A' => 1,
                b'E' => 2,
                _ => 3,
            };
            for (j, w) in sub[idx].as_chunks::<4>().0.iter().enumerate() {
                let enc = u32_at(w, 0) ^ key;
                let off = DATA_START + slot * SUBSTRUCT_LEN + j * 4;
                b[off..off + 4].copy_from_slice(&enc.to_le_bytes());
            }
        }
        b[80..84].copy_from_slice(&0x40u32.to_le_bytes()); // paralysie
        b[84] = 42;
        b[86..88].copy_from_slice(&77u16.to_le_bytes());
        b[88..90].copy_from_slice(&120u16.to_le_bytes());
        b
    }

    #[test]
    fn decodes_every_substructure_order() {
        for pid in 0..24u32 {
            let b = build(24_000 + pid, 0xDEAD_BEEF, 25, false);
            let p = decode_party(&b).unwrap_or_else(|e| panic!("pid%24={pid} : {e}"));
            assert_eq!(p.species, 25);
            assert_eq!(p.level, 42);
            assert_eq!(p.current_hp, 77);
            assert_eq!(p.max_hp, 120);
            assert_eq!(p.status, Status::Paralysis);
            assert!(!p.is_egg);
        }
    }

    #[test]
    fn nickname_and_snapshot() {
        let b = build(0x0000_0007, 0x0001_0002, 25, true);
        let p = decode_party(&b).unwrap();
        assert_eq!(p.nickname, "Hello");
        assert!(p.is_egg);
        let s = p.to_snapshot();
        assert_eq!(s.species, 25);
        assert_eq!(s.pid, Some(7));
        assert_eq!(s.is_egg, Some(true));
        assert_eq!(s.max_hp, Some(120));
    }

    #[test]
    fn maps_internal_species_to_national() {
        // 277 interne = Arcko, n° 252 au Pokédex national.
        let b = build(5, 9, 277, false);
        assert_eq!(decode_party(&b).unwrap().species, 252);
        let b = build(5, 9, 411, false);
        assert_eq!(decode_party(&b).unwrap().species, 386);
        let b = build(5, 9, 260, false);
        assert_eq!(decode_party(&b), Err(Gen3Error::BadSpecies(260)));
    }

    #[test]
    fn detects_corruption_and_bad_length() {
        let mut b = build(11, 22, 25, false);
        b[40] ^= 0xFF;
        assert!(matches!(
            decode_party(&b),
            Err(Gen3Error::BadChecksum { .. })
        ));
        assert_eq!(decode_party(&b[..80]), Err(Gen3Error::BadLength(80)));
    }

    #[test]
    fn clear_round_trip_restores_encrypted_pk3() {
        // Une fiche vanilla chiffrée, déchiffrée à la main (données en clair en
        // ordre G A E M, checksum nul), puis reconstituée par pk3_from_clear,
        // redonne exactement les octets d'origine.
        for pid in [0u32, 7, 24_003, 0xDEAD_BEEF] {
            let ot_id = 0x1234_5678u32;
            let mut enc = build(pid, ot_id, 246, false);
            enc[0x12] = 2;
            enc[0x13] = 2;
            let mut clear = enc;
            clear[DATA_START..DATA_START + DATA_LEN].copy_from_slice(&unshuffle(&enc, pid, ot_id));
            clear[0x1C..0x1E].fill(0);
            assert!(looks_clear_pk3(&clear), "pid={pid:#x}");
            assert!(!looks_clear_pk3(&enc), "vanilla rejeté, pid={pid:#x}");
            assert_eq!(pk3_from_clear(&clear), Some(enc));
        }
        assert_eq!(pk3_from_clear(&[0u8; 99]), None);
    }

    #[test]
    fn decodes_full_western_charset() {
        assert_eq!(decode_char(0x00), ' ');
        assert_eq!(decode_char(0x06), 'É'); // Évoli en ROM française
        assert_eq!(decode_char(0x1A), 'è'); // Salamèche
        assert_eq!(decode_char(0x1B), 'é'); // Mélofée
        assert_eq!(decode_char(0x27), '\''); // apostrophe
        assert_eq!(decode_char(0xAD), '.'); // « M. Mime »
        assert_eq!(decode_char(0xB5), '♂'); // Nidoran♂
        assert_eq!(decode_char(0xB6), '♀'); // Nidoran♀
        assert_eq!(decode_char(0xBB), 'A');
        assert_eq!(decode_char(0xD5), 'a');
        assert_eq!(decode_char(0xA1), '0');
        assert_eq!(decode_char(0xF5), '?'); // inconnu : jamais de panique
        assert_eq!(decode_char(0xFF), '?');
        for b in 0..=0xFFu8 {
            assert!(
                is_gen3_text_byte(b)
                    == matches!(b, 0x00..=0x1F | 0x21..=0x3F | 0x61..=0x7A | 0xA1..=0xF4)
            );
        }
    }

    #[test]
    fn status_and_shiny() {
        assert_eq!(Status::from_bits(0), Status::None);
        assert_eq!(Status::from_bits(3), Status::Sleep(3));
        assert_eq!(Status::from_bits(0x08), Status::Poison);
        assert_eq!(Status::from_bits(0x10), Status::Burn);
        assert_eq!(Status::from_bits(0x20), Status::Freeze);
        assert_eq!(Status::from_bits(0x80), Status::BadPoison);

        let mut p = decode_party(&build(0x0001_0002, 0x0003_0000, 25, false)).unwrap();
        // (0 ^ 3) ^ (1 ^ 2) = 0 < 8
        assert!(p.shiny());
        p.pid = 0x1000_0002;
        assert!(!p.shiny());
    }
}
