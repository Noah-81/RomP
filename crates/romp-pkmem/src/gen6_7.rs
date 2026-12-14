//! Décode les enregistrements PK6 et PK7 chiffrés des jeux 3DS.

pub use crate::gen4_5::DecodeError;
use crate::gen4_5::{
    check_length, check_species, crypt_words, decode_nickname, decrypt_core, is_shiny, u16_at,
    u32_at,
};
use crate::model::{Generation, PokemonSnapshot};

pub const PK67_STORED_SIZE: usize = 232;
pub const PK67_PARTY_SIZE: usize = PK67_STORED_SIZE + 28;

/// Décode un PK6 ou PK7 d'équipe chiffré, avec son extension de 28 octets.
///
/// Le checksum couvre les quatre blocs de données. Le jeu ne stocke aucun
/// checksum pour les statistiques d'équipe.
pub fn decode_party(bytes: &[u8], generation: Generation) -> Result<PokemonSnapshot, DecodeError> {
    check_length(bytes, PK67_PARTY_SIZE)?;
    decode(bytes, generation)
}

/// Décode un PK6 ou PK7 de boîte chiffré. Le niveau et les PV restent absents.
pub fn decode_stored(bytes: &[u8], generation: Generation) -> Result<PokemonSnapshot, DecodeError> {
    check_length(bytes, PK67_STORED_SIZE)?;
    decode(bytes, generation)
}

fn decode(bytes: &[u8], generation: Generation) -> Result<PokemonSnapshot, DecodeError> {
    let max_species = match generation {
        Generation::Gen6 => 721,
        Generation::Gen7 => 807,
        _ => return Err(DecodeError::BadGeneration(generation)),
    };
    let mut buffer = [0; PK67_PARTY_SIZE];
    let data = &mut buffer[..bytes.len()];
    data.copy_from_slice(bytes);

    let encryption_constant = u32_at(data, 0);
    let (core, party) = data.split_at_mut(PK67_STORED_SIZE);
    decrypt_core::<56>(core, encryption_constant, encryption_constant)?;
    let species = check_species(core, max_species)?;
    let pid = u32_at(core, 0x18);
    let nickname = decode_nickname(&core[0x40..0x5A], |unit| match unit {
        0xE08E => Some(0x2642),
        0xE08F => Some(0x2640),
        // Les noms d'espèce chinois de la génération 7 peuvent employer
        // des glyphes privés qui nécessitent une table de conversion dédiée.
        0xE800..=0xEE26 if generation == Generation::Gen7 => None,
        unit => Some(unit),
    });

    let mut pokemon = PokemonSnapshot {
        species,
        form: Some(core[0x1D] >> 3),
        level: None,
        nickname,
        pid: Some(pid),
        ability: Some(u16::from(core[0x14])),
        current_hp: None,
        max_hp: None,
        shiny: Some(is_shiny(core, pid, 16)),
        is_egg: Some(core[0x77] & 0x40 != 0),
    };
    if !party.is_empty() {
        // Le même EC initialise un nouveau flux LCG pour l'extension d'équipe.
        crypt_words(party, encryption_constant);
        pokemon.level = Some(party[4]);
        pokemon.current_hp = Some(u16_at(party, 8));
        pokemon.max_hp = Some(u16_at(party, 10));
    }
    Ok(pokemon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen4_5::tests::encrypt_fixture;

    const EC: u32 = 0x1233_6042; // Sélecteur 27, donc permutation 3.
    const PID: u32 = 0x693A_000Bu32;

    fn fixture(species: u16, shiny_xor: u16) -> Vec<u8> {
        let mut clear = [0; PK67_PARTY_SIZE];
        clear[..4].copy_from_slice(&EC.to_le_bytes());
        clear[8..0x0A].copy_from_slice(&species.to_le_bytes());
        clear[0x0C..0x0E].copy_from_slice(&0x000Bu16.to_le_bytes());
        clear[0x0E..0x10].copy_from_slice(&(0x693Au16 ^ shiny_xor).to_le_bytes());
        clear[0x14] = 65;
        clear[0x18..0x1C].copy_from_slice(&PID.to_le_bytes());
        clear[0x1D] = 0x09;
        clear[0x40..0x44].copy_from_slice(&[0xE9, 0, 0x8F, 0xE0]);
        clear[0x77] = 0x40;
        clear[0xEC] = 27;
        clear[0xF0..0xF2].copy_from_slice(&143u16.to_le_bytes());
        clear[0xF2..0xF4].copy_from_slice(&157u16.to_le_bytes());
        encrypt_fixture(&clear, 56, [0, 2, 3, 1], |_| EC)
    }

    #[test]
    fn decodes_pk6_and_pk7_with_separate_pid_and_encryption_constant() {
        for (generation, species, shiny_xor) in
            [(Generation::Gen6, 721, 15), (Generation::Gen7, 807, 16)]
        {
            let data = fixture(species, shiny_xor);
            assert_eq!(
                decode_party(&data, generation).unwrap(),
                PokemonSnapshot {
                    species,
                    form: Some(1),
                    level: Some(27),
                    nickname: Some("é♀".into()),
                    pid: Some(PID),
                    ability: Some(65),
                    current_hp: Some(143),
                    max_hp: Some(157),
                    shiny: Some(shiny_xor < 16),
                    is_egg: Some(true),
                }
            );
        }
    }

    #[test]
    fn checks_stored_length_species_and_checksum() {
        let mut data = fixture(807, 0);
        let stored = &data[..PK67_STORED_SIZE];
        let decoded = decode_stored(stored, Generation::Gen7).unwrap();
        assert_eq!(decoded.species, 807);
        assert_eq!(
            (decoded.level, decoded.current_hp, decoded.max_hp),
            (None, None, None)
        );
        assert_eq!(
            decode_stored(stored, Generation::Gen6),
            Err(DecodeError::BadSpecies(807))
        );
        assert!(matches!(
            decode_party(stored, Generation::Gen7),
            Err(DecodeError::BadLength { .. })
        ));
        data[PK67_STORED_SIZE - 1] ^= 0x80;
        assert!(matches!(
            decode_party(&data, Generation::Gen7),
            Err(DecodeError::BadChecksum { .. })
        ));
    }
}
