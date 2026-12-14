//! Lecture des équipes en mémoire à partir des adresses d'un profil.

use thiserror::Error;

use crate::model::{Confidence, Generation, PokemonSnapshot, SourceKind, TeamSnapshot};
use crate::profile::{AddressExpr, GameProfile};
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
    let count_address = resolve_address(reader, team.count.ok_or(RamError::MissingPartyCount)?)?;
    let mut count = [0];
    reader.read_bytes(u64::from(count_address), &mut count)?;
    let [count] = count;
    if count > MAX_PARTY {
        return Err(RamError::InvalidPartyCount(count));
    }

    let generation = profile.game.generation;
    let mut members = Vec::with_capacity(usize::from(count));
    if count > 0 {
        let base = resolve_address(reader, team.members)?;
        let size = match generation {
            Generation::Gen1 => gen1::PARTY_MON_SIZE,
            Generation::Gen2 => gen2::PARTY_MON_SIZE,
            Generation::Gen3 => gen3::PK3_PARTY_SIZE,
            Generation::Gen4 => gen4_5::PK4_PARTY_SIZE,
            Generation::Gen5 => gen4_5::PK5_PARTY_SIZE,
            Generation::Gen6 | Generation::Gen7 => gen6_7::PK67_PARTY_SIZE,
        };
        let mut record = vec![0; size];
        for slot in 0..count {
            let offset = i64::from(slot) * i64::from(team.stride.get());
            let entry = add_offset(base, offset)?;
            let address = match team.member_pointer_offset {
                Some(offset) => read_pointer(reader, entry, offset)?,
                None => entry,
            };
            reader.read_bytes(u64::from(address), &mut record)?;
            members.push(decode_member(generation, &record)?);
        }
    }
    let confidence = if count == 0 || matches!(generation, Generation::Gen1 | Generation::Gen2) {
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
    use crate::gen4_5::tests::encrypt_fixture;
    use crate::model::{Console, GameId};
    use crate::profile::TeamOffsets;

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
}
