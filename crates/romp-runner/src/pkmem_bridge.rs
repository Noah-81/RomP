//! Pont entre les profils de `romp-pkmem` et les mémoires du runner : une vue
//! plate pour les consoles à mémoire linéaire (GB/GBC/GBA/NDS) et la mémoire
//! virtuelle de la 3DS lue via l'extension Rompagnons du core. Le trait
//! `nuzlocke::WatchMemory` et son comportement existant ne sont pas modifiés.

use std::cell::RefCell;

use romp_pkmem::model::{EncounterSnapshot, TeamSnapshot};
use romp_pkmem::profile::GameProfile;
use romp_pkmem::ram::{self, MemoryReader, RamError};

use crate::nuzlocke::WatchMemory;

/// Une mémoire plate (GB/GBC/GBA/NDS) : l'adresse demandée est un offset dans
/// le slice, comme pour la RAM principale d'un core mGBA ou melonDS.
pub struct FlatMemory<'a> {
    ram: &'a [u8],
}

impl<'a> FlatMemory<'a> {
    pub fn new(ram: &'a [u8]) -> Self {
        Self { ram }
    }
}

impl MemoryReader for FlatMemory<'_> {
    fn read_bytes(&self, address: u64, out: &mut [u8]) -> Result<(), RamError> {
        let fail = || RamError::Read {
            address,
            size: out.len(),
        };
        let start = usize::try_from(address).map_err(|_| fail())?;
        let end = start.checked_add(out.len()).ok_or_else(fail)?;
        let bytes = self.ram.get(start..end).ok_or_else(fail)?;
        out.copy_from_slice(bytes);
        Ok(())
    }
}

/// La mémoire virtuelle 3DS, lue via `WatchMemory::read_virtual` (l'extension
/// Rompagnons du core Azahar). `MemoryReader::read_bytes` travaille sur `&self`
/// mais `read_virtual` a besoin de `&mut self` : le `RefCell` suffit sur le
/// fil d'émulation unique, entre deux appels dans le core.
pub struct WatchReader<'a> {
    mem: RefCell<&'a mut dyn WatchMemory>,
}

impl<'a> WatchReader<'a> {
    pub fn new(mem: &'a mut dyn WatchMemory) -> Self {
        Self {
            mem: RefCell::new(mem),
        }
    }
}

impl MemoryReader for WatchReader<'_> {
    fn read_bytes(&self, address: u64, out: &mut [u8]) -> Result<(), RamError> {
        let address = u32::try_from(address).map_err(|_| RamError::Read {
            address,
            size: out.len(),
        })?;
        if self.mem.borrow_mut().read_virtual(address, out) {
            Ok(())
        } else {
            Err(RamError::Read {
                address: u64::from(address),
                size: out.len(),
            })
        }
    }
}

/// Lit l'équipe et la rencontre courantes d'un profil à travers n'importe quel
/// lecteur mémoire. Une lecture refusée devient `None`, pas une erreur.
pub fn read_snapshot(
    profile: &GameProfile,
    reader: &dyn MemoryReader,
) -> (Option<TeamSnapshot>, Option<EncounterSnapshot>) {
    let team = ram::read_ram_team(profile, reader).ok();
    let encounter = ram::read_ram_encounter(profile, reader).ok().flatten();
    (team, encounter)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use romp_pkmem::model::{Confidence, Console, GameId, Generation, SourceKind};
    use romp_pkmem::profile::{AddressExpr, TeamOffsets};

    use super::*;

    /// Profil Gen 1 minimal : compteur à 0x100, membres à 0x200.
    fn gen1_profile() -> GameProfile {
        GameProfile {
            game: GameId {
                generation: Generation::Gen1,
                console: Console::Gb,
                code: "TEST".into(),
                revision: None,
            },
            team: Some(TeamOffsets {
                count: Some(AddressExpr::Fixed { address: 0x100 }),
                members: AddressExpr::Fixed { address: 0x200 },
                stride: NonZeroU32::new(44).unwrap(),
                member_pointer_offset: None,
            }),
            battle: None,
            save: None,
        }
    }

    #[test]
    fn flat_memory_reads_inside_the_slice_and_refuses_outside() {
        let ram = [0xAA, 0xBB, 0xCC, 0xDD];
        let mem = FlatMemory::new(&ram);
        let mut out = [0u8; 3];
        mem.read_bytes(1, &mut out).unwrap();
        assert_eq!(out, [0xBB, 0xCC, 0xDD]);
        // Hors limites, en entier comme en partie.
        assert!(matches!(
            mem.read_bytes(2, &mut out),
            Err(RamError::Read {
                address: 2,
                size: 3
            })
        ));
        assert!(matches!(
            mem.read_bytes(4, &mut [0u8; 1]),
            Err(RamError::Read {
                address: 4,
                size: 1
            })
        ));
        assert!(matches!(
            mem.read_bytes(u64::from(u32::MAX) + 1, &mut [0u8; 1]),
            Err(RamError::Read { size: 1, .. })
        ));
    }

    struct FakeWatch {
        ram: Vec<u8>,
        refused: u32,
    }

    impl WatchMemory for FakeWatch {
        fn ram(&mut self) -> Option<&[u8]> {
            Some(&self.ram)
        }
        fn read_virtual(&mut self, address: u32, out: &mut [u8]) -> bool {
            if address == self.refused {
                return false;
            }
            let start = address as usize;
            let Some(end) = start.checked_add(out.len()) else {
                return false;
            };
            let Some(bytes) = self.ram.get(start..end) else {
                return false;
            };
            out.copy_from_slice(bytes);
            true
        }
        fn title_id(&mut self) -> u64 {
            0
        }
    }

    #[test]
    fn watch_reader_delegates_to_read_virtual_and_reports_refusals() {
        let mut ram = vec![0u8; 0x400];
        ram[0x10..0x14].copy_from_slice(&[1, 2, 3, 4]);
        let mut watch = FakeWatch {
            ram,
            refused: 0x300,
        };
        let reader = WatchReader::new(&mut watch);
        let mut out = [0u8; 4];
        reader.read_bytes(0x10, &mut out).unwrap();
        assert_eq!(out, [1, 2, 3, 4]);
        assert!(matches!(
            reader.read_bytes(0x300, &mut out),
            Err(RamError::Read {
                address: 0x300,
                size: 4
            })
        ));
        assert!(matches!(
            reader.read_bytes(0x1_0000_0000, &mut out),
            Err(RamError::Read { size: 4, .. })
        ));
    }

    #[test]
    fn read_snapshot_reads_the_team_and_encounter_through_the_bridge() {
        // Équipe vide (compteur à 0) : pas de rencontre sans profil de combat.
        let mut ram = vec![0u8; 0x400];
        ram[0x100] = 0;
        let profile = gen1_profile();
        let mem = FlatMemory::new(&ram);
        let (team, encounter) = read_snapshot(&profile, &mem);
        let team = team.unwrap();
        assert_eq!(team.source, SourceKind::LiveMemory);
        assert_eq!(team.confidence, Confidence::Inferred);
        assert!(team.members.is_empty());
        assert_eq!(encounter, None);

        // Compteur hors limites de la vue plate : la lecture devient None.
        let empty = FlatMemory::new(&[]);
        let (team, encounter) = read_snapshot(&profile, &empty);
        assert_eq!(team, None);
        assert_eq!(encounter, None);

        // Le lecteur 3DS fonctionne aussi avec un profil identique.
        let mut watch = FakeWatch {
            ram,
            refused: u32::MAX,
        };
        let reader = WatchReader::new(&mut watch);
        let (team, encounter) = read_snapshot(&profile, &reader);
        assert!(team.is_some_and(|team| team.members.is_empty()));
        assert_eq!(encounter, None);
    }
}
