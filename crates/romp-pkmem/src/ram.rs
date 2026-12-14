//! Lecture des équipes et des rencontres en mémoire à partir d'un profil.

use thiserror::Error;

use crate::model::{
    Confidence, EncounterSnapshot, Generation, PokemonSnapshot, SourceKind, TeamSnapshot,
};
use crate::profile::{AddressExpr, GameProfile, TeamOffsets};
use crate::{gen1, gen2, gen3, gen4_5, gen6_7};

const MAX_PARTY: u8 = 6;

#[derive(Debug, Error)]
pub enum RamError {
    #[error("lecture mémoire impossible à l'adresse {address:#x} ({size} octets)")]
    Read { address: u64, size: usize },
    #[error("disposition d'équipe absente du profil")]
    MissingTeam,
    #[error("adresse du compteur d'équipe absente du profil")]
    MissingPartyCount,
    #[error("nombre de Pokémon dans l'équipe invalide : {0}")]
    InvalidPartyCount(u8),
    #[error("adresse hors limites : {address:#x} avec un décalage de {offset} octets")]
    AddressOutOfBounds { address: u32, offset: i64 },
    #[error(transparent)]
    Gen1(#[from] gen1::Gen1Error),
    #[error(transparent)]
    Gen2(#[from] gen2::Gen2Error),
    #[error(transparent)]
    Gen3(#[from] gen3::Gen3Error),
    #[error(transparent)]
    Gen4To7(#[from] gen4_5::DecodeError),
}

pub trait MemoryReader {
    /// Remplit entièrement `out` à partir d'une adresse invitée.
    fn read_bytes(&self, address: u64, out: &mut [u8]) -> Result<(), RamError>;
}

/// Lit le compteur sur un octet puis les emplacements occupés dans leur ordre.
///
/// En Gen 1 et 2, les surnoms résident hors des enregistrements individuels.
/// En Gen 2, le marqueur d'œuf réside également dans une liste distincte.
pub fn read_ram_team(
    profile: &GameProfile,
    reader: &dyn MemoryReader,
) -> Result<TeamSnapshot, RamError> {
    let team = profile.team.as_ref().ok_or(RamError::MissingTeam)?;
    let generation = profile.game.generation;
    let members = read_party_members(reader, generation, team)?;
    let confidence =
        if members.is_empty() || matches!(generation, Generation::Gen1 | Generation::Gen2) {
            Confidence::Inferred
        } else {
            Confidence::Verified
        };
    Ok(TeamSnapshot {
        game: profile.game.clone(),
        source: SourceKind::LiveMemory,
        confidence,
        members,
    })
}

/// Lit les adversaires présents en mémoire. Sans indicateur d'activité, un
/// compteur non nul peut signaler un combat. Les profils GB/GBC sans compteur
/// décrivent un seul combattant et nécessitent un indicateur d'activité.
pub fn read_ram_encounter(
    profile: &GameProfile,
    reader: &dyn MemoryReader,
) -> Result<Option<EncounterSnapshot>, RamError> {
    let Some(battle) = &profile.battle else {
        return Ok(None);
    };
    let Some(layout) = &battle.opponents else {
        return Ok(None);
    };
    let generation = profile.game.generation;
    let gba_battlers =
        generation == Generation::Gen3 && layout.stride.get() as usize == gen3::BATTLE_MON_SIZE;
    let gb_battler =
        layout.count.is_none() && matches!(generation, Generation::Gen1 | Generation::Gen2);
    if let Some(active) = battle.active {
        let address = resolve_address(reader, active)?;
        let mask = if gba_battlers { 0x02 } else { 0xFF };
        if read_byte(reader, address)? & mask == 0 {
            return Ok(None);
        }
    } else if gb_battler {
        return Ok(None);
    }

    let opponents = if gba_battlers {
        read_gba_opponents(reader, layout)?
    } else if gb_battler {
        read_gb_opponent(reader, generation, layout)?
            .into_iter()
            .collect()
    } else {
        read_party_members(reader, generation, layout)?
    };
    if opponents.is_empty() {
        return Ok(None);
    }

    let confidence = if gba_battlers
        || battle.active.is_none()
        || matches!(generation, Generation::Gen1 | Generation::Gen2)
    {
        Confidence::Inferred
    } else {
        Confidence::Verified
    };
    let read_map = |expr: Option<AddressExpr>| -> Result<Option<u16>, RamError> {
        let Some(expr) = expr else { return Ok(None) };
        let address = resolve_address(reader, expr)?;
        if gb_battler && generation == Generation::Gen1 {
            return Ok(Some(u16::from(read_byte(reader, address)?)));
        }
        let mut value = [0; 2];
        reader.read_bytes(u64::from(address), &mut value)?;
        // Dans les dispositions natives GBC et GBA, le groupe précède le numéro de carte.
        Ok(Some(if gba_battlers || gb_battler {
            u16::from_be_bytes(value)
        } else {
            u16::from_le_bytes(value)
        }))
    };
    Ok(Some(EncounterSnapshot {
        game: profile.game.clone(),
        source: SourceKind::LiveMemory,
        confidence,
        map: read_map(battle.map)?,
        parent_map: read_map(battle.parent_map)?,
        opponents,
    }))
}

fn read_gb_opponent(
    reader: &dyn MemoryReader,
    generation: Generation,
    layout: &TeamOffsets,
) -> Result<Option<PokemonSnapshot>, RamError> {
    let base = resolve_address(reader, layout.members)?;
    let address = member_address(reader, layout, base, 0)?;
    let mut record = [0; 32];
    let size = if generation == Generation::Gen1 {
        29
    } else {
        32
    };
    reader.read_bytes(u64::from(address), &mut record[..size])?;
    if record[0] == 0 {
        return Ok(None);
    }

    let word = |offset| u16::from_be_bytes([record[offset], record[offset + 1]]);
    let (species, level, current_hp, max_hp) = if generation == Generation::Gen1 {
        let species = gen1::internal_index_to_national(record[0])
            .ok_or(gen1::Gen1Error::UnknownSpecies(record[0]))?;
        let (level, current, max) = (record[14], word(1), word(15));
        if !(1..=100).contains(&level) {
            return Err(gen1::Gen1Error::InvalidLevel(level).into());
        }
        if current > max {
            return Err(gen1::Gen1Error::InvalidHp { current, max }.into());
        }
        (species, level, current, max)
    } else {
        let (species, level, current, max) = (record[0], record[13], word(16), word(18));
        if species > 251 {
            return Err(gen2::Gen2Error::UnknownSpecies(species).into());
        }
        if !(1..=100).contains(&level) {
            return Err(gen2::Gen2Error::InvalidLevel(level).into());
        }
        if current > max {
            return Err(gen2::Gen2Error::InvalidHp { current, max }.into());
        }
        (u16::from(species), level, current, max)
    };
    Ok(Some(PokemonSnapshot {
        species,
        form: None,
        level: Some(level),
        nickname: None,
        pid: None,
        ability: None,
        current_hp: Some(current_hp),
        max_hp: Some(max_hp),
        shiny: None,
        is_egg: Some(false),
    }))
}

fn read_party_members(
    reader: &dyn MemoryReader,
    generation: Generation,
    layout: &TeamOffsets,
) -> Result<Vec<PokemonSnapshot>, RamError> {
    let count_address = resolve_address(reader, layout.count.ok_or(RamError::MissingPartyCount)?)?;
    let count = read_byte(reader, count_address)?;
    if count > MAX_PARTY {
        return Err(RamError::InvalidPartyCount(count));
    }
    if count == 0 {
        return Ok(Vec::new());
    }

    let base = resolve_address(reader, layout.members)?;
    let size = match generation {
        Generation::Gen1 => gen1::PARTY_MON_SIZE,
        Generation::Gen2 => gen2::PARTY_MON_SIZE,
        Generation::Gen3 => gen3::PK3_PARTY_SIZE,
        Generation::Gen4 => gen4_5::PK4_PARTY_SIZE,
        Generation::Gen5 => gen4_5::PK5_PARTY_SIZE,
        Generation::Gen6 | Generation::Gen7 => gen6_7::PK67_PARTY_SIZE,
    };
    let mut record = vec![0; size];
    let mut members = Vec::with_capacity(usize::from(count));
    for slot in 0..count {
        let address = member_address(reader, layout, base, slot)?;
        reader.read_bytes(u64::from(address), &mut record)?;
        members.push(decode_member(generation, &record)?);
    }
    Ok(members)
}

fn read_gba_opponents(
    reader: &dyn MemoryReader,
    layout: &TeamOffsets,
) -> Result<Vec<PokemonSnapshot>, RamError> {
    let count_address = resolve_address(reader, layout.count.ok_or(RamError::MissingPartyCount)?)?;
    let count = read_byte(reader, count_address)?;
    if !matches!(count, 2 | 4) {
        return Ok(Vec::new());
    }

    // Dans les dispositions GBA du catalogue, gBattlerPositions suit le compteur de 0xA octets.
    let positions_address = add_offset(count_address, 0xA)?;
    let mut positions = [0; 4];
    reader.read_bytes(
        u64::from(positions_address),
        &mut positions[..usize::from(count)],
    )?;
    let base = resolve_address(reader, layout.members)?;
    let mut record = [0; gen3::BATTLE_MON_SIZE];
    let mut opponents = Vec::with_capacity(usize::from(count / 2));
    for slot in 0..count {
        if positions[usize::from(slot)] & 1 != 0 {
            let address = member_address(reader, layout, base, slot)?;
            reader.read_bytes(u64::from(address), &mut record)?;
            opponents.push(gen3::decode_battle(&record)?);
        }
    }
    Ok(opponents)
}

fn read_byte(reader: &dyn MemoryReader, address: u32) -> Result<u8, RamError> {
    let mut byte = [0];
    reader.read_bytes(u64::from(address), &mut byte)?;
    Ok(byte[0])
}

fn member_address(
    reader: &dyn MemoryReader,
    layout: &TeamOffsets,
    base: u32,
    slot: u8,
) -> Result<u32, RamError> {
    let offset = i64::from(slot) * i64::from(layout.stride.get());
    let entry = add_offset(base, offset)?;
    match layout.member_pointer_offset {
        Some(offset) => read_pointer(reader, entry, offset),
        None => Ok(entry),
    }
}

fn resolve_address(reader: &dyn MemoryReader, expr: AddressExpr) -> Result<u32, RamError> {
    match expr {
        AddressExpr::Fixed { address } => Ok(address),
        AddressExpr::Pointer { address, offset } => read_pointer(reader, address, offset),
    }
}

fn read_pointer(reader: &dyn MemoryReader, address: u32, offset: i32) -> Result<u32, RamError> {
    let mut pointer = [0; 4];
    reader.read_bytes(u64::from(address), &mut pointer)?;
    add_offset(u32::from_le_bytes(pointer), i64::from(offset))
}

fn add_offset(address: u32, offset: i64) -> Result<u32, RamError> {
    u32::try_from(i64::from(address) + offset)
        .map_err(|_| RamError::AddressOutOfBounds { address, offset })
}

fn decode_member(generation: Generation, bytes: &[u8]) -> Result<PokemonSnapshot, RamError> {
    Ok(match generation {
        Generation::Gen1 => gen1::Gen1Pokemon::decode_party(bytes)?.to_snapshot(None),
        Generation::Gen2 => {
            let mut snapshot = gen2::Gen2Pokemon::decode_party(bytes)?.to_snapshot(None);
            snapshot.is_egg = None;
            snapshot
        }
        Generation::Gen3 => gen3::decode_party(bytes)?.to_snapshot(),
        Generation::Gen4 | Generation::Gen5 => gen4_5::decode_party(bytes, generation)?,
        Generation::Gen6 | Generation::Gen7 => gen6_7::decode_party(bytes, generation)?,
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, num::NonZeroU32};

    use super::*;
    use crate::catalog::ProfileCatalog;
    use crate::gen4_5::tests::encrypt_fixture;
    use crate::model::{Console, GameId};
    use crate::profile::BattleOffsets;

    #[derive(Default)]
    struct FakeMemory(HashMap<u64, u8>);

    impl FakeMemory {
        fn write(&mut self, address: u64, bytes: &[u8]) {
            for (offset, &byte) in bytes.iter().enumerate() {
                self.0.insert(address + offset as u64, byte);
            }
        }
    }

    impl MemoryReader for FakeMemory {
        fn read_bytes(&self, address: u64, out: &mut [u8]) -> Result<(), RamError> {
            let size = out.len();
            for (offset, byte) in out.iter_mut().enumerate() {
                *byte = *self
                    .0
                    .get(&(address + offset as u64))
                    .ok_or(RamError::Read { address, size })?;
            }
            Ok(())
        }
    }

    fn profile(generation: Generation, console: Console, team: TeamOffsets) -> GameProfile {
        GameProfile {
            game: GameId {
                generation,
                console,
                code: "TEST".into(),
                revision: None,
            },
            team: Some(team),
            battle: None,
            save: None,
        }
    }

    #[test]
    fn reads_fixed_slots_in_order_with_stride() {
        let offsets = TeamOffsets {
            count: Some(AddressExpr::Fixed { address: 0xD163 }),
            members: AddressExpr::Fixed { address: 0xD16B },
            stride: NonZeroU32::new(0x30).unwrap(),
            member_pointer_offset: None,
        };
        let profile = profile(Generation::Gen1, Console::Gb, offsets);
        let mut memory = FakeMemory::default();
        memory.write(0xD163, &[2]);
        let mut record = [0; gen1::PARTY_MON_SIZE];
        record[0] = 0x54;
        record[0x21] = 12;
        memory.write(0xD16B, &record);
        record[0] = 0x99;
        record[0x21] = 5;
        memory.write(0xD19B, &record);

        let team = read_ram_team(&profile, &memory).unwrap();
        assert_eq!(team.game, profile.game);
        assert_eq!(team.source, SourceKind::LiveMemory);
        assert_eq!(team.members.len(), 2);
        assert_eq!(team.members[0].species, 25);
        assert_eq!(team.members[0].level, Some(12));
        assert_eq!(team.members[1].species, 1);
        assert_eq!(team.members[1].level, Some(5));
    }

    #[test]
    fn reads_pointer_count_and_indirect_slots_with_signed_offsets() {
        let offsets = TeamOffsets {
            count: Some(AddressExpr::Pointer {
                address: 0x200,
                offset: -3,
            }),
            members: AddressExpr::Pointer {
                address: 0x204,
                offset: 4,
            },
            stride: NonZeroU32::new(8).unwrap(),
            member_pointer_offset: Some(-16),
        };
        let profile = profile(Generation::Gen2, Console::Gbc, offsets);
        let mut memory = FakeMemory::default();
        memory.write(0x200, &0x0200_1023u32.to_le_bytes());
        memory.write(0x204, &0x0200_2000u32.to_le_bytes());
        memory.write(0x0200_1020, &[2]);
        memory.write(0x0200_2004, &0x0200_4010u32.to_le_bytes());
        memory.write(0x0200_200C, &0x0200_3010u32.to_le_bytes());
        let mut record = [0; gen2::PARTY_MON_SIZE];
        record[0] = 196;
        record[0x1F] = 25;
        memory.write(0x0200_4000, &record);
        record[0] = 197;
        memory.write(0x0200_3000, &record);

        let team = read_ram_team(&profile, &memory).unwrap();
        assert_eq!(team.members.len(), 2);
        assert_eq!(team.members[0].species, 196);
        assert_eq!(team.members[1].species, 197);
        assert_eq!(team.members[0].is_egg, None);
    }

    #[test]
    fn decodes_party_records_from_gen3_to_gen7() {
        let mut pk3 = vec![0; gen3::PK3_PARTY_SIZE];
        pk3[28] = 25; // Checksum et espèce, avec PID et ID du dresseur à zéro.
        pk3[32] = 25;

        for (generation, console, size, species) in [
            (Generation::Gen3, Console::Gba, gen3::PK3_PARTY_SIZE, 25u16),
            (Generation::Gen4, Console::Nds, gen4_5::PK4_PARTY_SIZE, 493),
            (Generation::Gen5, Console::Nds, gen4_5::PK5_PARTY_SIZE, 649),
            (
                Generation::Gen6,
                Console::ThreeDs,
                gen6_7::PK67_PARTY_SIZE,
                721,
            ),
            (
                Generation::Gen7,
                Console::ThreeDs,
                gen6_7::PK67_PARTY_SIZE,
                807,
            ),
        ] {
            let record = if generation == Generation::Gen3 {
                pk3.clone()
            } else {
                let mut clear = vec![0; size];
                clear[8..10].copy_from_slice(&species.to_le_bytes());
                let order = [0, 1, 2, 3];
                match generation {
                    Generation::Gen4 | Generation::Gen5 => {
                        encrypt_fixture(&clear, 32, order, u32::from)
                    }
                    _ => encrypt_fixture(&clear, 56, order, |_| 0),
                }
            };
            let offsets = TeamOffsets {
                count: Some(AddressExpr::Fixed { address: 0x100 }),
                members: AddressExpr::Fixed { address: 0x200 },
                stride: NonZeroU32::new(size as u32).unwrap(),
                member_pointer_offset: None,
            };
            let profile = profile(generation, console, offsets);
            let mut memory = FakeMemory::default();
            memory.write(0x100, &[1]);
            memory.write(0x200, &record);
            let team = read_ram_team(&profile, &memory).unwrap();
            assert_eq!(team.members[0].species, species, "{generation:?}");
            assert_eq!(team.confidence, Confidence::Verified);
        }
    }

    #[test]
    fn handles_empty_and_invalid_counts_before_reading_members() {
        let offsets = TeamOffsets {
            count: Some(AddressExpr::Fixed { address: 0x100 }),
            members: AddressExpr::Pointer {
                address: 0x200,
                offset: 0,
            },
            stride: NonZeroU32::new(100).unwrap(),
            member_pointer_offset: None,
        };
        let profile = profile(Generation::Gen3, Console::Gba, offsets);
        let mut memory = FakeMemory::default();
        memory.write(0x100, &[0]);
        assert!(read_ram_team(&profile, &memory).unwrap().members.is_empty());

        memory.write(0x100, &[7]);
        assert!(matches!(
            read_ram_team(&profile, &memory),
            Err(RamError::InvalidPartyCount(7))
        ));

        memory.write(0x100, &[1]);
        assert!(matches!(
            read_ram_team(&profile, &memory),
            Err(RamError::Read {
                address: 0x200,
                size: 4
            })
        ));

        memory.write(0x200, &u32::MAX.to_le_bytes());
        assert!(matches!(
            read_pointer(&memory, 0x200, 1),
            Err(RamError::AddressOutOfBounds { .. })
        ));
    }

    #[test]
    fn reads_encounter_from_indirect_party_records_and_map_addresses() {
        let layout = TeamOffsets {
            count: Some(AddressExpr::Fixed { address: 0x100 }),
            members: AddressExpr::Pointer {
                address: 0x104,
                offset: 4,
            },
            stride: NonZeroU32::new(8).unwrap(),
            member_pointer_offset: Some(-16),
        };
        let mut profile = profile(Generation::Gen5, Console::Nds, layout.clone());
        profile.team = None;
        profile.battle = Some(BattleOffsets {
            active: Some(AddressExpr::Fixed { address: 0x110 }),
            trainer: None,
            player: None,
            opponents: Some(layout),
            map: Some(AddressExpr::Pointer {
                address: 0x114,
                offset: -2,
            }),
            parent_map: Some(AddressExpr::Fixed { address: 0x118 }),
        });
        let mut memory = FakeMemory::default();
        memory.write(0x110, &[1]);
        memory.write(0x100, &[2]);
        memory.write(0x104, &0x200u32.to_le_bytes());
        memory.write(0x204, &0x310u32.to_le_bytes());
        memory.write(0x20C, &0x410u32.to_le_bytes());
        memory.write(0x114, &0x502u32.to_le_bytes());
        memory.write(0x500, &0x1234u16.to_le_bytes());
        memory.write(0x118, &0x5678u16.to_le_bytes());
        for (address, species) in [(0x300, 649u16), (0x400, 495)] {
            let mut clear = [0; gen4_5::PK5_PARTY_SIZE];
            clear[8..10].copy_from_slice(&species.to_le_bytes());
            let record = encrypt_fixture(&clear, 32, [0, 1, 2, 3], u32::from);
            memory.write(address, &record);
        }

        let encounter = read_ram_encounter(&profile, &memory).unwrap().unwrap();
        assert_eq!(encounter.game, profile.game);
        assert_eq!(encounter.source, SourceKind::LiveMemory);
        assert_eq!(encounter.confidence, Confidence::Verified);
        assert_eq!(encounter.map, Some(0x1234));
        assert_eq!(encounter.parent_map, Some(0x5678));
        assert_eq!(encounter.opponents.len(), 2);
        assert_eq!(encounter.opponents[0].species, 649);
        assert_eq!(encounter.opponents[1].species, 495);

        memory.write(0x300 + 6, &[0, 0]);
        assert!(matches!(
            read_ram_encounter(&profile, &memory),
            Err(RamError::Gen4To7(_))
        ));
    }

    #[test]
    fn reads_only_gba_opponents_using_battler_positions() {
        let catalog = ProfileCatalog::builtin();
        let profile = catalog.find_by_code("BPEE").unwrap();
        let mut memory = FakeMemory::default();
        // Le bit 0 seul ne signale pas un combat GBA.
        memory.write(0x0300_26F9, &[1]);
        assert_eq!(read_ram_encounter(profile, &memory).unwrap(), None);

        memory.write(0x0300_26F9, &[3]);
        memory.write(0x0202_406C, &[4]);
        memory.write(0x0202_4076, &[1, 0, 3, 2]);
        memory.write(0x0300_5D8C, &0x0203_0000u32.to_le_bytes());
        memory.write(0x0203_0004, &[3, 1]);
        let mut record = [0; gen3::BATTLE_MON_SIZE];
        record[0..2].copy_from_slice(&277u16.to_le_bytes());
        record[0x28..0x2A].copy_from_slice(&19u16.to_le_bytes());
        record[0x2A] = 12;
        record[0x2C..0x2E].copy_from_slice(&35u16.to_le_bytes());
        record[0x48..0x4C].copy_from_slice(&42u32.to_le_bytes());
        memory.write(0x0202_4084, &record);
        record[0..2].copy_from_slice(&25u16.to_le_bytes());
        memory.write(0x0202_4084 + 2 * gen3::BATTLE_MON_SIZE as u64, &record);

        let encounter = read_ram_encounter(profile, &memory).unwrap().unwrap();
        assert_eq!(encounter.confidence, Confidence::Inferred);
        assert_eq!(encounter.map, Some(0x0301));
        assert_eq!(encounter.parent_map, None);
        assert_eq!(encounter.opponents.len(), 2);
        let first = &encounter.opponents[0];
        assert_eq!(first.species, 252);
        assert_eq!(first.pid, Some(42));
        assert_eq!(first.level, Some(12));
        assert_eq!(first.current_hp, Some(19));
        assert_eq!(first.max_hp, Some(35));
        assert_eq!(encounter.opponents[1].species, 25);
    }

    #[test]
    fn reads_single_gb_and_gbc_battlers_only_when_active() {
        for (generation, console, raw_species, size, level, hp, max_hp, map) in [
            (Generation::Gen1, Console::Gb, 0x54, 29, 14, 1, 15, &[3][..]),
            (
                Generation::Gen2,
                Console::Gbc,
                25,
                32,
                13,
                16,
                18,
                &[3, 1][..],
            ),
        ] {
            let layout = TeamOffsets {
                count: None,
                members: AddressExpr::Fixed { address: 0x200 },
                stride: NonZeroU32::new(size as u32).unwrap(),
                member_pointer_offset: None,
            };
            let mut profile = profile(generation, console, layout.clone());
            profile.battle = Some(BattleOffsets {
                active: None,
                trainer: None,
                player: None,
                opponents: Some(layout),
                map: Some(AddressExpr::Fixed { address: 0x300 }),
                parent_map: None,
            });
            let mut memory = FakeMemory::default();
            let mut record = [0; 32];
            record[0] = raw_species;
            record[level] = 17;
            record[hp..hp + 2].copy_from_slice(&0u16.to_be_bytes());
            record[max_hp..max_hp + 2].copy_from_slice(&45u16.to_be_bytes());
            memory.write(0x200, &record[..size]);
            memory.write(0x300, map);
            assert_eq!(read_ram_encounter(&profile, &memory).unwrap(), None);

            profile.battle.as_mut().unwrap().active = Some(AddressExpr::Fixed { address: 0x100 });
            memory.write(0x100, &[1]);
            let encounter = read_ram_encounter(&profile, &memory).unwrap().unwrap();
            assert_eq!(encounter.confidence, Confidence::Inferred);
            assert_eq!(
                encounter.map,
                Some(if generation == Generation::Gen1 {
                    3
                } else {
                    0x0301
                })
            );
            assert_eq!(encounter.opponents.len(), 1);
            let opponent = &encounter.opponents[0];
            assert_eq!(opponent.species, 25);
            assert_eq!(opponent.level, Some(17));
            assert_eq!(opponent.current_hp, Some(0));
            assert_eq!(opponent.max_hp, Some(45));
        }
    }

    #[test]
    fn skips_absent_inactive_and_empty_encounters() {
        let layout = TeamOffsets {
            count: Some(AddressExpr::Fixed { address: 0x100 }),
            members: AddressExpr::Fixed { address: 0x200 },
            stride: NonZeroU32::new(100).unwrap(),
            member_pointer_offset: None,
        };
        let mut profile = profile(Generation::Gen3, Console::Gba, layout.clone());
        let mut memory = FakeMemory::default();
        assert_eq!(read_ram_encounter(&profile, &memory).unwrap(), None);

        profile.battle = Some(BattleOffsets {
            active: Some(AddressExpr::Fixed { address: 0x110 }),
            trainer: None,
            player: None,
            opponents: Some(layout),
            map: Some(AddressExpr::Fixed { address: 0x300 }),
            parent_map: None,
        });
        memory.write(0x110, &[0]);
        assert_eq!(read_ram_encounter(&profile, &memory).unwrap(), None);

        memory.write(0x110, &[1]);
        memory.write(0x100, &[0]);
        assert_eq!(read_ram_encounter(&profile, &memory).unwrap(), None);

        memory.write(0x100, &[1]);
        assert!(matches!(
            read_ram_encounter(&profile, &memory),
            Err(RamError::Read {
                address: 0x200,
                size: gen3::PK3_PARTY_SIZE
            })
        ));
    }
}
