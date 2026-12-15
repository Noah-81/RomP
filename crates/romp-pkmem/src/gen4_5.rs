//! Décode les enregistrements d'équipe chiffrés des jeux DS (PK4 et PK5).

use thiserror::Error;

use crate::model::{Generation, PokemonSnapshot};

pub const PK4_PARTY_SIZE: usize = 236;
pub const PK5_PARTY_SIZE: usize = 220;
const STORED_SIZE: usize = 136;

// Pour chaque bloc dans l'ordre A, B, C, D, donne sa position dans le fichier.
// Voir BoxPokemon_GetDataBlock dans pret/pokeplatinum.
const BLOCK_POSITIONS: [[usize; 4]; 24] = [
    [0, 1, 2, 3],
    [0, 1, 3, 2],
    [0, 2, 1, 3],
    [0, 3, 1, 2],
    [0, 2, 3, 1],
    [0, 3, 2, 1],
    [1, 0, 2, 3],
    [1, 0, 3, 2],
    [2, 0, 1, 3],
    [3, 0, 1, 2],
    [2, 0, 3, 1],
    [3, 0, 2, 1],
    [1, 2, 0, 3],
    [1, 3, 0, 2],
    [2, 1, 0, 3],
    [3, 1, 0, 2],
    [2, 3, 0, 1],
    [3, 2, 0, 1],
    [1, 2, 3, 0],
    [1, 3, 2, 0],
    [2, 1, 3, 0],
    [3, 1, 2, 0],
    [2, 3, 1, 0],
    [3, 2, 1, 0],
];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DecodeError {
    #[error("génération incompatible avec ce format : {0:?}")]
    BadGeneration(Generation),
    #[error("taille invalide : {actual} octets (attendu {expected})")]
    BadLength { actual: usize, expected: usize },
    #[error("somme de contrôle invalide : calculée {computed:#06x}, stockée {stored:#06x}")]
    BadChecksum { computed: u16, stored: u16 },
    #[error("espèce invalide ou emplacement vide : {0}")]
    BadSpecies(u16),
}

/// Décode un PK4 ou PK5 d'équipe chiffré selon la génération du jeu.
///
/// Le checksum couvre les quatre blocs de données. Le jeu ne stocke aucun
/// checksum pour les statistiques d'équipe.
pub fn decode_party(bytes: &[u8], generation: Generation) -> Result<PokemonSnapshot, DecodeError> {
    let (size, max_species) = match generation {
        Generation::Gen4 => (PK4_PARTY_SIZE, 493),
        Generation::Gen5 => (PK5_PARTY_SIZE, 649),
        _ => return Err(DecodeError::BadGeneration(generation)),
    };
    check_length(bytes, size)?;

    let mut buffer = [0; PK4_PARTY_SIZE];
    let data = &mut buffer[..size];
    data.copy_from_slice(bytes);
    let pid = u32_at(data, 0);
    let checksum = u16_at(data, 6);
    let (core, party) = data.split_at_mut(STORED_SIZE);
    decrypt_core::<32>(core, pid, u32::from(checksum))?;
    let species = check_species(core, max_species)?;
    crypt_words(party, pid);

    let name = &core[0x48..0x5E];
    let nickname = if generation == Generation::Gen4 {
        decode_pk4_nickname(name)
    } else {
        decode_nickname(name, |unit| match unit {
            0x246D => Some(0x2642),
            0x246E => Some(0x2640),
            unit => Some(unit),
        })
    };
    Ok(PokemonSnapshot {
        species,
        form: Some(core[0x40] >> 3),
        level: Some(party[4]),
        nickname,
        pid: Some(pid),
        ability: Some(u16::from(core[0x15])),
        current_hp: Some(u16_at(party, 6)),
        max_hp: Some(u16_at(party, 8)),
        shiny: Some(is_shiny(core, pid, 8)),
        is_egg: Some(core[0x3B] & 0x40 != 0),
    })
}

pub(crate) fn check_length(data: &[u8], expected: usize) -> Result<(), DecodeError> {
    let actual = data.len();
    if actual != expected {
        return Err(DecodeError::BadLength { actual, expected });
    }
    Ok(())
}

pub(crate) fn check_species(data: &[u8], max: u16) -> Result<u16, DecodeError> {
    let species = u16_at(data, 8);
    if species == 0 || species > max {
        return Err(DecodeError::BadSpecies(species));
    }
    Ok(species)
}

pub(crate) fn u16_at(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

pub(crate) fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

pub(crate) fn is_shiny(data: &[u8], pid: u32, threshold: u16) -> bool {
    let xor = u16_at(data, 0x0C) ^ u16_at(data, 0x0E) ^ (pid as u16) ^ ((pid >> 16) as u16);
    xor < threshold
}

pub(crate) fn crypt_words(data: &mut [u8], mut seed: u32) {
    let (words, rest) = data.as_chunks_mut::<2>();
    debug_assert!(rest.is_empty());
    for word in words {
        seed = seed.wrapping_mul(0x41C6_4E6D).wrapping_add(0x6073);
        *word = (u16::from_le_bytes(*word) ^ ((seed >> 16) as u16)).to_le_bytes();
    }
}

pub(crate) fn decrypt_core<const BLOCK_SIZE: usize>(
    data: &mut [u8],
    permutation_key: u32,
    seed: u32,
) -> Result<(), DecodeError> {
    let stored = u16_at(data, 6);
    let body = &mut data[8..];
    debug_assert_eq!(body.len(), 4 * BLOCK_SIZE);
    crypt_words(body, seed);
    // L'ordre des blocs ne change pas la somme des mots de 16 bits.
    let computed = body.as_chunks::<2>().0.iter().fold(0u16, |sum, &word| {
        sum.wrapping_add(u16::from_le_bytes(word))
    });
    if computed != stored {
        return Err(DecodeError::BadChecksum { computed, stored });
    }

    let selector = (((permutation_key >> 13) & 31) % 24) as usize;
    let (body, _) = body.as_chunks_mut::<BLOCK_SIZE>();
    let mut blocks = [[0; BLOCK_SIZE]; 4];
    for (block, &position) in blocks.iter_mut().zip(&BLOCK_POSITIONS[selector]) {
        *block = body[position];
    }
    body.copy_from_slice(&blocks);
    Ok(())
}

pub(crate) fn decode_nickname(
    bytes: &[u8],
    decode_unit: impl Fn(u16) -> Option<u16>,
) -> Option<String> {
    let name: Option<Vec<_>> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .take_while(|&unit| unit != 0 && unit != 0xFFFF)
        .map(decode_unit)
        .collect();
    String::from_utf16(&name?).ok()
}

fn decode_pk4_nickname(bytes: &[u8]) -> Option<String> {
    // Génération 4 : les codes internationaux diffèrent des points de code Unicode.
    // La table coréenne est distincte. Un code inconnu rend le surnom indisponible.
    const SYMBOLS_JP: &str =
        "！？、。…・／「」『』（）♂♀＋ー×÷＝～：；．，♠♣♥♦★◎○□△◇＠♪％☀☁☂☃①②③④⑤⑥⑦円♈♉♊♋♌♍♎♏←↑↓→►＆";
    const SYMBOLS_INT: &str =
        "ŒœŞşªº⑩⑪⑫$¡¿!?,.…･/‘’“”„«»()♂♀+-*#=&~:;⑯⑰⑱⑲⑳⑴⑵⑶⑷⑸@⑹%⑺⑻⑼⑽⑾⑿⒀⒁⒂⒃⒄ ⒅⒆⒇⒈⒉⒊⒋⒌⒍°_＿⒎⒏";
    decode_nickname(bytes, |unit| {
        let mapped = match unit {
            0x01 => 0x3000,
            0x02..=0x4E => 0x3041 + (unit - 0x02),
            0x4F => 0x308F,
            0x50..=0x51 => 0x3092 + (unit - 0x50),
            0x52..=0x9E => 0x30A1 + (unit - 0x52),
            0x9F => 0x30EF,
            0xA0..=0xA1 => 0x30F2 + (unit - 0xA0),
            0xA2..=0xAB => 0xFF10 + (unit - 0xA2),
            0xAC..=0xC5 => 0xFF21 + (unit - 0xAC),
            0xC6..=0xDF => 0xFF41 + (unit - 0xC6),
            0xE1..=0x120 => SYMBOLS_JP.chars().nth(usize::from(unit - 0xE1))? as u16,
            0x121..=0x12A => u16::from(b'0') + (unit - 0x121),
            0x12B..=0x144 => u16::from(b'A') + (unit - 0x12B),
            0x145..=0x15E => u16::from(b'a') + (unit - 0x145),
            0x176 => 0x2467,
            0x196 => 0x2468,
            0x15F..=0x19E => 0x00C0 + (unit - 0x15F),
            0x19F..=0x1EC => SYMBOLS_INT.chars().nth(usize::from(unit - 0x19F))? as u16,
            _ => return None,
        };
        Some(mapped)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Construit l'enregistrement en partant de la disposition chiffrée
    // attendue, sans utiliser la table ni le déchiffreur de production.
    pub(crate) fn encrypt_fixture(
        clear: &[u8],
        block_size: usize,
        block_order: [usize; 4],
        core_seed: impl FnOnce(u16) -> u32,
    ) -> Vec<u8> {
        let core_end = 8 + 4 * block_size;
        let mut data = clear.to_vec();
        let sum: u32 = clear[8..core_end]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u32::from(pair[0]) + (u32::from(pair[1]) << 8))
            .sum();
        let checksum = sum as u16;
        data[6..8].copy_from_slice(&checksum.to_le_bytes());
        for (physical, logical) in block_order.into_iter().enumerate() {
            let source = 8 + logical * block_size;
            let destination = 8 + physical * block_size;
            data[destination..destination + block_size]
                .copy_from_slice(&clear[source..source + block_size]);
        }
        let encrypt = |bytes: &mut [u8], seed: u32| {
            let mut state = u64::from(seed);
            for pair in bytes.as_chunks_mut::<2>().0 {
                state = (state * 1_103_515_245 + 24_691) % (1 << 32);
                let word = u16::from_le_bytes(*pair);
                *pair = (word ^ ((state >> 16) as u16)).to_le_bytes();
            }
        };
        let party_seed = u32::from_le_bytes(clear[..4].try_into().unwrap());
        encrypt(&mut data[8..core_end], core_seed(checksum));
        encrypt(&mut data[core_end..], party_seed);
        data
    }

    fn fixture(size: usize, species: u16, nickname: [u16; 3], shiny_xor: u16) -> Vec<u8> {
        let pid = 0x1235_0010u32; // Sélecteur 8 : B, C, A, D dans la sauvegarde.
        let mut clear = vec![0; size];
        clear[..4].copy_from_slice(&pid.to_le_bytes());
        clear[8..0x0A].copy_from_slice(&species.to_le_bytes());
        clear[0x0C..0x0E].copy_from_slice(&0x0010u16.to_le_bytes());
        clear[0x0E..0x10].copy_from_slice(&(0x1235u16 ^ shiny_xor).to_le_bytes());
        clear[0x15] = 26;
        clear[0x3B] = 0x40;
        clear[0x40] = 0x13;
        for (i, code) in nickname.into_iter().enumerate() {
            clear[0x48 + i * 2..0x4A + i * 2].copy_from_slice(&code.to_le_bytes());
        }
        clear[0x8C] = 12;
        clear[0x90..0x92].copy_from_slice(&37u16.to_le_bytes());
        encrypt_fixture(&clear, 32, [1, 2, 0, 3], u32::from)
    }

    #[test]
    fn decodes_encrypted_pk4_and_pk5_party_records() {
        for (generation, species, size, nickname, shiny_xor) in [
            (
                Generation::Gen4,
                479,
                PK4_PARTY_SIZE,
                [0x12B, 0x167, 0xFFFF],
                7,
            ),
            (
                Generation::Gen5,
                649,
                PK5_PARTY_SIZE,
                [0x41, 0xC8, 0xFFFF],
                8,
            ),
        ] {
            let data = fixture(size, species, nickname, shiny_xor);
            assert_eq!(
                decode_party(&data, generation).unwrap(),
                PokemonSnapshot {
                    species,
                    form: Some(2),
                    level: Some(12),
                    nickname: Some("AÈ".into()),
                    pid: Some(0x1235_0010),
                    ability: Some(26),
                    current_hp: Some(0),
                    max_hp: Some(37),
                    shiny: Some(shiny_xor < 8),
                    is_egg: Some(true),
                }
            );
        }
    }

    #[test]
    fn rejects_wrong_size_corruption_and_empty_slots() {
        let mut data = fixture(PK5_PARTY_SIZE, 25, [0x41, 0xFFFF, 0], 0);
        assert!(matches!(
            decode_party(&data, Generation::Gen4),
            Err(DecodeError::BadLength { .. })
        ));
        data[8] ^= 0x80;
        assert!(matches!(
            decode_party(&data, Generation::Gen5),
            Err(DecodeError::BadChecksum { .. })
        ));
        let empty = fixture(PK5_PARTY_SIZE, 0, [0, 0, 0], 0);
        assert_eq!(
            decode_party(&empty, Generation::Gen5),
            Err(DecodeError::BadSpecies(0))
        );
    }
}
