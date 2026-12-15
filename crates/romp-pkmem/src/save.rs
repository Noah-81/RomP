//! Lecture des équipes dans les fichiers de sauvegarde.

use thiserror::Error;

use crate::gen4_5::{u16_at, u32_at};
use crate::model::{Confidence, Generation, PokemonSnapshot, SourceKind, TeamSnapshot};
use crate::profile::GameProfile;
use crate::{gen1, gen2, gen3, gen4_5, gen6_7};

const MAX_PARTY: usize = 6;
const GB_SAVE_SIZE: usize = 0x8000;
const GBA_SAVE_SIZE: usize = 0x20000;
const GBA_SECTOR_SIZE: usize = 0x1000;
const GBA_SECTORS_PER_SLOT: usize = 14;
const DS_SAVE_SIZE: usize = 0x80000;
const DS_PARTITION_SIZE: usize = DS_SAVE_SIZE / 2;
const DESMUME_FOOTER_SIZE: usize = 0x7A;
const DESMUME_COOKIE: &[u8] = b"|-DESMUME SAVE-|";

#[derive(Debug, Error)]
pub enum SaveError {
    #[error("taille de sauvegarde invalide : {actual} octets (attendu {expected})")]
    BadLength { actual: usize, expected: usize },
    #[error("offset d'équipe absent du profil")]
    MissingPartyOffset,
    #[error("données d'équipe hors limites à l'offset {offset:#x} ({size} octets)")]
    OutOfBounds { offset: usize, size: usize },
    #[error("nombre de Pokémon dans l'équipe invalide : {0}")]
    InvalidPartyCount(usize),
    #[error("aucun bloc de sauvegarde valide pour {0:?}")]
    NoActiveBlock(Generation),
    #[error(transparent)]
    Gen1(#[from] gen1::Gen1Error),
    #[error(transparent)]
    Gen2(#[from] gen2::Gen2Error),
    #[error(transparent)]
    Gen3(#[from] gen3::Gen3Error),
    #[error(transparent)]
    Gen4To7(#[from] gen4_5::DecodeError),
}

/// Lit l'équipe sauvegardée dans l'ordre des emplacements.
///
/// Les offsets sont relatifs au fichier, à la section 1 en Gen 3, au bloc
/// général en Gen 4 et à la copie active en Gen 5. En Gen 1/2, le lecteur
/// utilise la liste internationale dont l'offset désigne le compteur.
/// À partir de la Gen 3, `save.party` désigne le premier Pokémon et
/// `save.party_count` le compteur. En Gen 6/7, `save.party` est obligatoire.
pub fn read_save_team(profile: &GameProfile, data: &[u8]) -> Result<TeamSnapshot, SaveError> {
    let generation = profile.game.generation;
    let party = profile
        .save
        .as_ref()
        .and_then(|save| save.party)
        .map(|p| p as usize);
    let count = profile
        .save
        .as_ref()
        .and_then(|save| save.party_count)
        .map(|p| p as usize);
    let (members, confidence) = match generation {
        Generation::Gen1 => {
            check_size(data, GB_SAVE_SIZE)?;
            let offset = count.or(party).unwrap_or(gen1::SAVE_PARTY);
            let members = gen1::decode_party_list(region(data, offset, gen1::PARTY_SIZE)?)?
                .into_iter()
                .map(|member| member.pokemon.to_snapshot(Some(member.nickname)))
                .collect();
            (members, Confidence::Inferred)
        }
        Generation::Gen2 => {
            check_size(data, GB_SAVE_SIZE)?;
            let code = profile.game.code.to_ascii_uppercase();
            let code = code.strip_prefix("CGB-").unwrap_or(&code);
            let default = if code == "CRYSTAL" || code.starts_with("BXT") || code.starts_with("BYT")
            {
                gen2::CRYSTAL_SAVE_PARTY
            } else {
                gen2::SAVE_PARTY
            };
            let offset = count.or(party).unwrap_or(default);
            let members = gen2::decode_party_list(region(data, offset, gen2::PARTY_SIZE)?)?
                .into_iter()
                .map(|member| member.pokemon.to_snapshot(Some(member.nickname)))
                .collect();
            (members, Confidence::Inferred)
        }
        Generation::Gen3 => {
            check_size(data, GBA_SAVE_SIZE)?;
            let block = active_gen3_section(data).ok_or(SaveError::NoActiveBlock(generation))?;
            let code = profile.game.code.to_ascii_uppercase();
            let code = code.strip_prefix("AGB-").unwrap_or(&code);
            let default = if code.starts_with("BPR") || code.starts_with("BPG") {
                0x38
            } else {
                0x238
            };
            let (party, count) = offsets_before_party(party, count, default)?;
            let members = decode_members(block, party, count, gen3::PK3_PARTY_SIZE, |record| {
                Ok(gen3::decode_party(record)?.to_snapshot())
            })?;
            (members, Confidence::Verified)
        }
        Generation::Gen4 => {
            let raw = ds_payload(data)?;
            let (block, default) =
                active_gen4_block(raw).ok_or(SaveError::NoActiveBlock(generation))?;
            let (party, count) = offsets_before_party(party, count, default)?;
            let members = decode_members(block, party, count, gen4_5::PK4_PARTY_SIZE, |record| {
                Ok(gen4_5::decode_party(record, generation)?)
            })?;
            (members, Confidence::Verified)
        }
        Generation::Gen5 => {
            let raw = ds_payload(data)?;
            let block = active_gen5_block(raw).ok_or(SaveError::NoActiveBlock(generation))?;
            let (party, count) = offsets_before_party(party, count, GEN5_PARTY_BLOCK + 8)?;
            let members = decode_members(block, party, count, gen4_5::PK5_PARTY_SIZE, |record| {
                Ok(gen4_5::decode_party(record, generation)?)
            })?;
            (members, Confidence::Verified)
        }
        Generation::Gen6 | Generation::Gen7 => {
            let party = party.ok_or(SaveError::MissingPartyOffset)?;
            let stride = gen6_7::PK67_PARTY_SIZE;
            let count = count
                .or_else(|| party.checked_add(MAX_PARTY * stride))
                .ok_or(SaveError::OutOfBounds {
                    offset: party,
                    size: MAX_PARTY * stride,
                })?;
            let members = decode_members(data, party, count, stride, |record| {
                Ok(gen6_7::decode_party(record, generation)?)
            })?;
            (members, Confidence::Inferred)
        }
    };
    Ok(TeamSnapshot {
        game: profile.game.clone(),
        source: SourceKind::SaveFile,
        confidence,
        members,
    })
}

fn check_size(data: &[u8], expected: usize) -> Result<(), SaveError> {
    if data.len() != expected {
        return Err(SaveError::BadLength {
            actual: data.len(),
            expected,
        });
    }
    Ok(())
}

fn region(data: &[u8], offset: usize, size: usize) -> Result<&[u8], SaveError> {
    data.get(offset..)
        .and_then(|tail| tail.get(..size))
        .ok_or(SaveError::OutOfBounds { offset, size })
}

fn offsets_before_party(
    party: Option<usize>,
    count: Option<usize>,
    default_party: usize,
) -> Result<(usize, usize), SaveError> {
    let party = party.unwrap_or(default_party);
    let count = count
        .or_else(|| party.checked_sub(4))
        .ok_or(SaveError::OutOfBounds {
            offset: party,
            size: 4,
        })?;
    Ok((party, count))
}

fn decode_members(
    data: &[u8],
    party: usize,
    count: usize,
    stride: usize,
    decode: impl FnMut(&[u8]) -> Result<PokemonSnapshot, SaveError>,
) -> Result<Vec<PokemonSnapshot>, SaveError> {
    let count = usize::from(region(data, count, 1)?[0]);
    if count > MAX_PARTY {
        return Err(SaveError::InvalidPartyCount(count));
    }
    region(data, party, count * stride)?
        .chunks_exact(stride)
        .map(decode)
        .collect()
}

fn ds_payload(data: &[u8]) -> Result<&[u8], SaveError> {
    if data.len() == DS_SAVE_SIZE + DESMUME_FOOTER_SIZE && data.ends_with(DESMUME_COOKIE) {
        return Ok(&data[..DS_SAVE_SIZE]);
    }
    check_size(data, DS_SAVE_SIZE)?;
    Ok(data)
}

/// Compare les compteurs, y compris au retour à zéro.
fn newer(candidate: u32, current: u32) -> bool {
    match (candidate, current) {
        (0, u32::MAX) => true,
        (u32::MAX, 0) => false,
        _ => candidate > current,
    }
}

fn active_gen3_section(data: &[u8]) -> Option<&[u8]> {
    let slot_size = GBA_SECTOR_SIZE * GBA_SECTORS_PER_SLOT;
    let mut active = None;
    for (index, party) in data[..2 * slot_size]
        .chunks_exact(slot_size)
        .filter_map(gen3_slot)
    {
        if active.is_none_or(|(current, _)| newer(index, current)) {
            active = Some((index, party));
        }
    }
    active.map(|(_, party)| party)
}

fn gen3_slot(slot: &[u8]) -> Option<(u32, &[u8])> {
    let mut sections = 0u16;
    let mut party = None;
    let index = u32_at(slot, 0xFFC);
    // Les 14 secteurs tournent à chaque sauvegarde. Un slot doit contenir
    // chacun des identifiants avec le même compteur.
    for sector in slot.as_chunks::<GBA_SECTOR_SIZE>().0 {
        let id = u16_at(sector, 0xFF4);
        if usize::from(id) >= GBA_SECTORS_PER_SLOT
            || sections & (1 << id) != 0
            || u32_at(sector, 0xFF8) != 0x0801_2025
            || u32_at(sector, 0xFFC) != index
        {
            return None;
        }
        let payload = &sector[..0xF80];
        let sum = payload.as_chunks::<4>().0.iter().fold(0u32, |sum, word| {
            sum.wrapping_add(u32::from_le_bytes(*word))
        });
        if ((sum >> 16) + (sum & 0xFFFF)) as u16 != u16_at(sector, 0xFF6) {
            return None;
        }
        sections |= 1 << id;
        if id == 1 {
            party = Some(payload);
        }
    }
    Some((index, party?))
}

fn active_gen4_block(data: &[u8]) -> Option<(&[u8], usize)> {
    // Diamant/Perle, Platine et HeartGold/SoulSilver ont des tailles de
    // bloc général distinctes. Le pied de HGSS ne contient qu'un compteur.
    for (size, footer_size, party) in [
        (0xC100, 0x14, 0x98),
        (0xCF2C, 0x14, 0xA0),
        (0xF628, 0x10, 0x98),
    ] {
        let mut active = None;
        for partition in data.as_chunks::<DS_PARTITION_SIZE>().0 {
            let block = &partition[..size];
            let footer = &block[size - 0x14..];
            if u32_at(footer, 8) as usize != size
                || !matches!(u32_at(footer, 12), 0x2006_0623 | 0x2007_0903)
                || footer[16] != 0
                || crc16(&block[..size - footer_size]) != u16_at(footer, 18)
            {
                continue;
            }
            let major = if footer_size == 0x14 {
                u32_at(footer, 0)
            } else {
                0
            };
            let minor = u32_at(footer, 4);
            if active.is_none_or(|(old_major, old_minor, _)| {
                newer(major, old_major) || (major == old_major && newer(minor, old_minor))
            }) {
                active = Some((major, minor, &block[..size - footer_size]));
            }
        }
        if let Some((_, _, block)) = active {
            return Some((block, party));
        }
    }
    None
}

const GEN5_PARTY_BLOCK: usize = 0x18E00;
const GEN5_PARTY_BLOCK_SIZE: usize = 0x534;
const GEN5_PARTY_CRC_ENTRY: usize = 0x34;
const GEN5_FOOTER_SIZE: usize = 0x10;
const GEN5_FOOTER_MAGIC: u32 = 0x3105_3527;

fn active_gen5_block(data: &[u8]) -> Option<&[u8]> {
    // La table de CRC et le pied se trouvent dans le dernier secteur de
    // chaque copie. Noir/Blanc et Noir 2/Blanc 2 ont des tables distinctes.
    for (copy_size, table_size) in [(0x24000, 0x8C), (0x26000, 0x94)] {
        let copies = [&data[..copy_size], &data[copy_size..2 * copy_size]];
        let table_offset = copy_size - 0x100;
        let mut candidates = copies.map(|copy| {
            let table = &copy[table_offset..table_offset + table_size];
            let footer = &copy[table_offset + table_size..][..GEN5_FOOTER_SIZE];
            let used_size = table_offset + table_size + GEN5_FOOTER_SIZE;
            (u32_at(footer, 4) as usize == used_size
                && u32_at(footer, 8) == GEN5_FOOTER_MAGIC
                && crc16(table) == u16_at(footer, 14))
            .then(|| (u32_at(footer, 0), u16_at(table, GEN5_PARTY_CRC_ENTRY)))
        });
        let mut party_copies = copies;
        if candidates[1]
            .is_some_and(|(second, _)| candidates[0].is_none_or(|(first, _)| newer(second, first)))
        {
            candidates.swap(0, 1);
            party_copies.swap(0, 1);
        }
        // Si un bloc manque dans la copie récente, le jeu peut prendre le
        // même bloc dans l'autre copie, selon le CRC de la table active.
        for (_, expected) in candidates.into_iter().flatten() {
            for copy in party_copies {
                let end = GEN5_PARTY_BLOCK + GEN5_PARTY_BLOCK_SIZE;
                if u16_at(copy, end + 2) == expected
                    && crc16(&copy[GEN5_PARTY_BLOCK..end]) == expected
                {
                    return Some(copy);
                }
            }
        }
    }
    None
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 == 0 { 0 } else { 0x1021 };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen4_5::tests::encrypt_fixture;
    use crate::model::{Console, GameId};
    use crate::profile::SaveOffsets;

    fn profile(generation: Generation, console: Console, code: &str) -> GameProfile {
        GameProfile {
            game: GameId {
                generation,
                console,
                code: code.into(),
                revision: None,
            },
            team: None,
            battle: None,
            save: Some(SaveOffsets {
                base: None,
                party_count: None,
                party: None,
                map: None,
                parent_map: None,
            }),
        }
    }

    fn put16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn reads_red_and_crystal_party_lists() {
        for (profile, offset, stride, list_species, record_species) in [
            (
                profile(Generation::Gen1, Console::Gb, "RED"),
                gen1::SAVE_PARTY,
                gen1::PARTY_MON_SIZE,
                0x54,
                0x54,
            ),
            (
                profile(Generation::Gen2, Console::Gbc, "CGB-BYTE"),
                gen2::CRYSTAL_SAVE_PARTY,
                gen2::PARTY_MON_SIZE,
                0xFD,
                25,
            ),
        ] {
            let mut save = vec![0; GB_SAVE_SIZE];
            save[offset..offset + 3].copy_from_slice(&[1, list_species, 0xFF]);
            save[offset + 8] = record_species;
            let level_offset = if profile.game.generation == Generation::Gen1 {
                0x21
            } else {
                0x1F
            };
            save[offset + 8 + level_offset] = 5;
            let nickname = offset + 8 + MAX_PARTY * stride + MAX_PARTY * 11;
            save[nickname..nickname + 5].copy_from_slice(&[0x8F, 0x88, 0x8A, 0x80, 0x50]);

            let team = read_save_team(&profile, &save).unwrap();
            assert_eq!(team.game, profile.game);
            assert_eq!(team.source, SourceKind::SaveFile);
            assert_eq!(team.members.len(), 1);
            assert_eq!(team.members[0].species, 25);
            assert_eq!(team.members[0].nickname.as_deref(), Some("PIKA"));
            if profile.game.generation == Generation::Gen2 {
                assert_eq!(team.members[0].is_egg, Some(true));
            }
        }
    }

    fn fill_gen3_slot(slot: &mut [u8], index: u32, rotation: usize, party: usize, species: u16) {
        for (physical, sector) in slot
            .as_chunks_mut::<GBA_SECTOR_SIZE>()
            .0
            .iter_mut()
            .enumerate()
        {
            let id = (physical + rotation) % GBA_SECTORS_PER_SLOT;
            put16(sector, 0xFF4, id as u16);
            put32(sector, 0xFF8, 0x0801_2025);
            put32(sector, 0xFFC, index);
            if id == 1 {
                sector[party - 4] = 1;
                let record = &mut sector[party..][..gen3::PK3_PARTY_SIZE];
                // PID et ID du dresseur nuls donnent une clé XOR nulle et l'ordre GAEM.
                put16(record, 28, species);
                put16(record, 32, species);
                put16(sector, 0xFF6, 1 + 2 * species);
            }
        }
    }

    #[test]
    fn reads_rotated_gen3_section_and_falls_back_after_a_partial_write() {
        let profile = profile(Generation::Gen3, Console::Gba, "AGB-BPRE");
        let slot_size = GBA_SECTORS_PER_SLOT * GBA_SECTOR_SIZE;
        let mut save = vec![0xFF; GBA_SAVE_SIZE];
        save[..2 * slot_size].fill(0);
        fill_gen3_slot(&mut save[..slot_size], u32::MAX, 1, 0x38, 25);
        fill_gen3_slot(&mut save[slot_size..2 * slot_size], 0, 5, 0x38, 4);
        assert_eq!(
            read_save_team(&profile, &save).unwrap().members[0].species,
            4
        );

        put32(&mut save[slot_size..], 0xFFC, u32::MAX - 1);
        assert_eq!(
            read_save_team(&profile, &save).unwrap().members[0].species,
            25
        );
    }

    fn nds_record(species: u16, stride: usize) -> Vec<u8> {
        let mut clear = vec![0; stride];
        put16(&mut clear, 8, species);
        clear[140] = 12;
        encrypt_fixture(&clear, 32, [0, 1, 2, 3], u32::from)
    }

    fn fill_platinum_block(block: &mut [u8], count: u32, species: u16) {
        let size = block.len();
        block[0x9C] = 1;
        block[0xA0..][..gen4_5::PK4_PARTY_SIZE]
            .copy_from_slice(&nds_record(species, gen4_5::PK4_PARTY_SIZE));
        put32(block, size - 0x14, 1);
        put32(block, size - 0x10, count);
        put32(block, size - 0xC, size as u32);
        put32(block, size - 8, 0x2006_0623);
        let crc = crc16(&block[..size - 0x14]);
        put16(block, size - 2, crc);
    }

    #[test]
    fn reads_newer_gen4_block_in_sav_and_dsv() {
        let profile = profile(Generation::Gen4, Console::Nds, "CPUE");
        let mut save = vec![0; DS_SAVE_SIZE];
        fill_platinum_block(&mut save[..0xCF2C], 5, 25);
        fill_platinum_block(&mut save[DS_PARTITION_SIZE..][..0xCF2C], 6, 387);
        assert_eq!(
            read_save_team(&profile, &save).unwrap().members[0].species,
            387
        );
        save.resize(DS_SAVE_SIZE + DESMUME_FOOTER_SIZE - DESMUME_COOKIE.len(), 0);
        save.extend_from_slice(DESMUME_COOKIE);
        assert_eq!(
            read_save_team(&profile, &save).unwrap().members[0].species,
            387
        );

        save[DS_PARTITION_SIZE + 0xCF2B] ^= 1;
        assert_eq!(
            read_save_team(&profile, &save).unwrap().members[0].species,
            25
        );
        *save.last_mut().unwrap() ^= 1;
        assert!(matches!(
            read_save_team(&profile, &save),
            Err(SaveError::BadLength { .. })
        ));
    }

    fn fill_gen5_copy(copy: &mut [u8], table_size: usize, count: u32, species: u16) {
        let party = &mut copy[GEN5_PARTY_BLOCK..][..GEN5_PARTY_BLOCK_SIZE + 4];
        party[4] = 1;
        party[8..][..gen4_5::PK5_PARTY_SIZE]
            .copy_from_slice(&nds_record(species, gen4_5::PK5_PARTY_SIZE));
        let party_crc = crc16(&party[..GEN5_PARTY_BLOCK_SIZE]);
        put16(party, GEN5_PARTY_BLOCK_SIZE + 2, party_crc);

        let table_offset = copy.len() - 0x100;
        let used_size = table_offset + table_size + GEN5_FOOTER_SIZE;
        let table = &mut copy[table_offset..used_size];
        put16(table, GEN5_PARTY_CRC_ENTRY, party_crc);
        put32(table, table_size, count);
        put32(table, table_size + 4, used_size as u32);
        put32(table, table_size + 8, GEN5_FOOTER_MAGIC);
        let crc = crc16(&table[..table_size]);
        put16(table, table_size + 14, crc);
    }

    #[test]
    fn reads_gen5_using_the_newest_valid_crc_table() {
        let profile = profile(Generation::Gen5, Console::Nds, "IRBO");
        for (copy_size, table_size) in [(0x24000, 0x8C), (0x26000, 0x94)] {
            let mut save = vec![0; DS_SAVE_SIZE];
            fill_gen5_copy(&mut save[..copy_size], table_size, 10, 25);
            fill_gen5_copy(&mut save[copy_size..2 * copy_size], table_size, 11, 495);
            assert_eq!(
                read_save_team(&profile, &save).unwrap().members[0].species,
                495
            );

            let start = GEN5_PARTY_BLOCK;
            let end = start + GEN5_PARTY_BLOCK_SIZE + 4;
            save.copy_within(copy_size + start..copy_size + end, start);
            save[copy_size + start + 8] ^= 1;
            assert_eq!(
                read_save_team(&profile, &save).unwrap().members[0].species,
                495
            );
            save[start + 8] ^= 1;
            assert!(matches!(
                read_save_team(&profile, &save),
                Err(SaveError::NoActiveBlock(Generation::Gen5))
            ));
        }
    }

    #[test]
    fn reads_main_party_from_profile_and_checks_bounds() {
        for (generation, species) in [(Generation::Gen6, 721), (Generation::Gen7, 807)] {
            let mut profile = profile(generation, Console::ThreeDs, "TEST");
            let party = 0x80;
            let stride = gen6_7::PK67_PARTY_SIZE;
            let count = party + MAX_PARTY * stride;
            let mut save = vec![0; count + 1];
            assert!(matches!(
                read_save_team(&profile, &save),
                Err(SaveError::MissingPartyOffset)
            ));
            profile.save.as_mut().unwrap().party = Some(party as u32);

            let mut clear = vec![0; stride];
            for (slot, species) in [species, 25].into_iter().enumerate() {
                put16(&mut clear, 8, species);
                clear[0xEC] = 17;
                let offset = party + slot * stride;
                save[offset..offset + stride].copy_from_slice(&encrypt_fixture(
                    &clear,
                    56,
                    [0, 1, 2, 3],
                    |_| 0,
                ));
            }
            save[count] = 2;
            let team = read_save_team(&profile, &save).unwrap();
            assert_eq!(team.members[0].species, species);
            assert_eq!(team.members[0].level, Some(17));
            assert_eq!(team.members[1].species, 25);
            assert!(matches!(
                read_save_team(&profile, &save[..count]),
                Err(SaveError::OutOfBounds { .. })
            ));
            save[count] = 7;
            assert!(matches!(
                read_save_team(&profile, &save),
                Err(SaveError::InvalidPartyCount(7))
            ));
        }
    }

    #[test]
    fn validates_crc_against_the_ccitt_false_check_value() {
        assert_eq!(crc16(b"123456789"), 0x29B1);
    }
}
