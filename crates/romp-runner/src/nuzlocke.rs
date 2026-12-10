use romp_proto::msg::{
    NuzlockeEncounter, NuzlockeLayout, NuzlockeLayouts, NuzlockeTeam, RunnerMsg,
};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use romp_runner::archive::LoadedRom;

const RAM_BASE: u32 = 0x0200_0000;
const RAM_SIZE: usize = 0x0040_0000;
const GEN4_RECORD_SIZE: usize = 236;
const ENCOUNTER_SAMPLE_FRAMES: u8 = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
struct EncounterKey {
    pid: u32,
    map: u16,
    parent_map: u16,
}

#[derive(Default)]
struct Encounters {
    frames: u8,
    candidate: Option<EncounterKey>,
    // Only the confirmed event is deduplicated by PID: the map can already
    // have changed (respawn after a KO) while the emulator still reports the
    // lingering battle, which must not count as a new encounter.
    active_pid: Option<u32>,
}

pub struct Watch {
    code: String,
    layout: NuzlockeLayout,
    next_read: Instant,
    previous: Vec<u8>,
    encounters: Encounters,
}

impl Watch {
    pub fn new(rom: &LoadedRom, mut layouts: NuzlockeLayouts) -> Option<Self> {
        let mut code = [0; 4];
        if let Some(bytes) = &rom.bytes {
            code.copy_from_slice(bytes.get(12..16)?);
        } else {
            let mut rom = File::open(&rom.effective_path).ok()?;
            rom.seek(SeekFrom::Start(12)).ok()?;
            rom.read_exact(&mut code).ok()?;
        }
        if !code
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            return None;
        }
        let code = String::from_utf8(code.to_vec()).ok()?;
        let layout = layouts
            .games
            .remove(&code)
            .or_else(|| layouts.families.remove(&code[..3]))?;
        Some(Self::with_layout(code, layout))
    }

    fn with_layout(code: String, layout: NuzlockeLayout) -> Self {
        Self {
            code,
            layout,
            next_read: Instant::now(),
            previous: Vec::new(),
            encounters: Encounters::default(),
        }
    }

    pub fn due(&mut self, now: Instant) -> bool {
        if now < self.next_read {
            return false;
        }
        self.next_read = now + Duration::from_secs(1);
        true
    }

    pub fn encounter_due(&mut self) -> bool {
        if self.layout.gen != 4 || self.layout.opponent_trainer.is_none() {
            return false;
        }
        // Count emulated frames so a short fight at x3 still gets sampled.
        self.encounters.frames = (self.encounters.frames + 1) % ENCOUNTER_SAMPLE_FRAMES;
        self.encounters.frames == 0
    }

    pub fn update(
        &mut self,
        ram: &[u8],
        team_due: bool,
        encounter_due: bool,
    ) -> [Option<RunnerMsg>; 2] {
        let party = read_party(ram, self.layout);
        let team = team_due
            .then(|| self.update_team(party.as_ref().map_or(&[], |p| p.bytes)))
            .flatten();
        let encounter = encounter_due
            .then(|| self.update_encounter(ram, party.and_then(|p| p.battle)))
            .flatten();
        [team, encounter]
    }

    fn update_team(&mut self, team: &[u8]) -> Option<RunnerMsg> {
        if team == self.previous {
            return None;
        }
        self.previous = team.to_vec();
        Some(RunnerMsg::NuzlockeTeam(
            (!team.is_empty()).then(|| self.team_packet(team)),
        ))
    }

    fn update_encounter(&mut self, ram: &[u8], battle: Option<Battle<'_>>) -> Option<RunnerMsg> {
        let wild = battle.and_then(|battle| {
            let key = battle.wild_key(ram.get(..RAM_SIZE)?, self.layout)?;
            Some((key, battle))
        });
        let key = wild.map(|(key, _)| key);
        let previous = std::mem::replace(&mut self.encounters.candidate, key);
        if key != previous || key.map(|key| key.pid) == self.encounters.active_pid {
            return None;
        }
        // Wait for two matching reads (PID and zone) to avoid recording the previous opponent at battle startup.
        self.encounters.active_pid = key.map(|key| key.pid);
        Some(RunnerMsg::NuzlockeEncounter(wild.map(|(key, battle)| {
            NuzlockeEncounter {
                team: self.team_packet(battle.team),
                opponent: battle.opponent.to_vec(),
                map: key.map,
                parent_map: key.parent_map,
            }
        })))
    }

    fn team_packet(&self, bytes: &[u8]) -> NuzlockeTeam {
        NuzlockeTeam {
            code: self.code.clone(),
            bytes: bytes.to_vec(),
        }
    }
}

struct Party<'a> {
    bytes: &'a [u8],
    battle: Option<Battle<'a>>,
}

#[derive(Clone, Copy)]
struct Battle<'a> {
    base: u32,
    team: &'a [u8],
    opponent: &'a [u8],
}

impl Battle<'_> {
    fn wild_key(self, ram: &[u8], layout: NuzlockeLayout) -> Option<EncounterKey> {
        let read = |offset: Option<u32>| half_word(ram, self.base.checked_add(offset?)?);
        if read(layout.opponent_trainer)? != 0 {
            return None;
        }
        // The game can temporarily decrypt these records in place between emulated frames.
        if self.opponent[4..6] != [0, 0]
            || self
                .team
                .chunks_exact(GEN4_RECORD_SIZE)
                .any(|p| p[4..6] != [0, 0])
        {
            return None;
        }
        Some(EncounterKey {
            pid: word(self.opponent, 0)?,
            map: read(layout.map)?,
            parent_map: read(layout.parent_map)?,
        })
    }
}

fn read_party(ram: &[u8], layout: NuzlockeLayout) -> Option<Party<'_>> {
    let ram = ram.get(..RAM_SIZE)?;
    let (base, size) = match (layout.gen, layout.pointer, layout.offset) {
        (4, Some(pointer), Some(offset)) => {
            let first = word(ram, pointer)?.checked_sub(RAM_BASE)?;
            let second = word(ram, first.checked_add(offset)?)?.checked_sub(RAM_BASE)?;
            (Some(second), GEN4_RECORD_SIZE)
        }
        (5, None, _) => (None, 220),
        _ => return None,
    };
    let start = base.unwrap_or(0).checked_add(layout.team)? as usize;
    let count = usize::from(*ram.get(start.checked_sub(4)?)?);
    if !(1..=6).contains(&count) {
        return None;
    }
    let team = ram.get(start..)?.get(..count * size)?;
    let battle = base.and_then(|base| battle_team(ram, layout, base, team));
    Some(Party {
        bytes: battle.map_or(team, |battle| battle.team),
        battle,
    })
}

fn word(ram: &[u8], offset: u32) -> Option<u32> {
    Some(u32::from_le_bytes(
        ram.get(offset as usize..)?.get(..4)?.try_into().ok()?,
    ))
}

fn half_word(ram: &[u8], offset: u32) -> Option<u16> {
    Some(u16::from_le_bytes(
        ram.get(offset as usize..)?.get(..2)?.try_into().ok()?,
    ))
}

fn battle_team<'a>(
    ram: &'a [u8],
    layout: NuzlockeLayout,
    base: u32,
    team: &[u8],
) -> Option<Battle<'a>> {
    let status = half_word(ram, layout.battle_status?)?;
    if !matches!(status, 0x2100 | 0x2101 | 0xf7f3) {
        return None;
    }

    let opponent = base.checked_add(layout.opponent?)? as usize;
    let opponent = ram.get(opponent..)?.get(..GEN4_RECORD_SIZE)?;
    let start = base.checked_add(layout.battle_team?)? as usize;
    let battle = ram.get(start..)?.get(..team.len())?;
    // Same readiness check as the Atelier player. The lead can move to another slot in battle.
    let lead_present = battle
        .chunks_exact(GEN4_RECORD_SIZE)
        .any(|record| record[..4] == team[..4]);
    (lead_present && word(opponent, 0)? != 0).then_some(Battle {
        base,
        team: battle,
        opponent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_platinum_team_and_posts_only_changes() {
        let layout = NuzlockeLayout {
            gen: 4,
            pointer: Some(2984),
            offset: Some(32),
            team: 180,
            battle_status: None,
            battle_team: None,
            opponent: None,
            opponent_trainer: None,
            map: None,
            parent_map: None,
        };
        let mut ram = vec![0; RAM_SIZE];
        ram[2984..2988].copy_from_slice(&(RAM_BASE + 0x1000).to_le_bytes());
        ram[0x1020..0x1024].copy_from_slice(&(RAM_BASE + 0x2000).to_le_bytes());
        let start = 0x2000 + 180;
        ram[start - 4] = 1;
        ram[start] = 42;
        let mut watch = Watch::with_layout("CPUF".into(), layout);
        assert!(
            matches!(watch.update(&ram, true, false), [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                         if team.bytes.len() == 236 && team.bytes[0] == 42)
        );
        assert_eq!(watch.update(&ram, true, false), [None, None]);
        ram[start] = 43;
        assert!(
            matches!(watch.update(&ram, true, false), [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                         if team.bytes[0] == 43)
        );
        ram[2984..2988].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            watch.update(&ram, true, false),
            [Some(RunnerMsg::NuzlockeTeam(None)), None]
        );
        assert_eq!(watch.update(&ram, true, false), [None, None]);
    }

    #[test]
    fn bounds_fixed_layouts_to_six_records_in_ds_ram() {
        let mut ram = vec![0; RAM_SIZE];
        let start = RAM_SIZE - 220;
        let layout = NuzlockeLayout {
            gen: 5,
            pointer: None,
            offset: None,
            team: start as u32,
            battle_status: None,
            battle_team: None,
            opponent: None,
            opponent_trainer: None,
            map: None,
            parent_map: None,
        };
        ram[start - 4] = 1;
        assert_eq!(read_party(&ram, layout).unwrap().bytes.len(), 220);
        ram[start - 4] = 2;
        assert!(read_party(&ram, layout).is_none());
        ram[start - 4] = 7;
        assert!(read_party(&ram, layout).is_none());
    }

    #[test]
    fn uses_combat_copy_once_the_switched_team_is_ready() {
        let layout = NuzlockeLayout {
            gen: 4,
            pointer: Some(0x20),
            offset: Some(32),
            team: 0x100,
            battle_status: Some(0x30),
            battle_team: Some(0x400),
            opponent: Some(0x800),
            opponent_trainer: Some(0x40),
            map: Some(0x42),
            parent_map: Some(0x44),
        };
        let mut ram = vec![0; RAM_SIZE];
        ram[0x20..0x24].copy_from_slice(&(RAM_BASE + 0x1000).to_le_bytes());
        ram[0x1020..0x1024].copy_from_slice(&(RAM_BASE + 0x2000).to_le_bytes());
        ram[0x20fc] = 2;
        ram[0x2100] = 42;
        ram[0x2100 + GEN4_RECORD_SIZE] = 43;
        ram[0x2400] = 43;
        assert_eq!(read_party(&ram, layout).unwrap().bytes[0], 42);
        ram[0x30..0x32].copy_from_slice(&0x2100u16.to_le_bytes());
        ram[0x2800] = 1;
        assert_eq!(read_party(&ram, layout).unwrap().bytes[0], 42);
        ram[0x2400 + GEN4_RECORD_SIZE] = 42;
        assert_eq!(read_party(&ram, layout).unwrap().bytes[0], 43);

        let mut watch = Watch::with_layout("CPUF".into(), layout);
        ram[0x2040] = 1;
        ram[0x2042..0x2044].copy_from_slice(&33u16.to_le_bytes());
        for _ in 0..2 {
            assert_eq!(watch.update(&ram, false, true), [None, None]);
        }
        ram[0x2040] = 0;
        // At startup, two samples with the same PID but different maps are not enough.
        assert_eq!(watch.update(&ram, false, true), [None, None]);
        ram[0x2042..0x2044].copy_from_slice(&63u16.to_le_bytes());
        assert_eq!(watch.update(&ram, false, true), [None, None]);
        ram[0x2042..0x2044].copy_from_slice(&33u16.to_le_bytes());
        assert_eq!(watch.update(&ram, false, true), [None, None]);
        assert!(matches!(
            watch.update(&ram, false, true),
            [None, Some(RunnerMsg::NuzlockeEncounter(Some(encounter)))]
                if encounter.map == 33 && encounter.opponent[0] == 1
        ));
        // After a KO the map already shows the respawn town while the same
        // battle lingers: same PID must not record a ghost encounter.
        ram[0x2042..0x2044].copy_from_slice(&63u16.to_le_bytes());
        for _ in 0..2 {
            assert_eq!(watch.update(&ram, false, true), [None, None]);
        }
        ram[0x2804] = 3;
        assert_eq!(watch.update(&ram, false, true), [None, None]);
        ram[0x2804] = 0;
        assert_eq!(watch.update(&ram, false, true), [None, None]);
        ram[0x30..0x32].fill(0);
        assert_eq!(read_party(&ram, layout).unwrap().bytes[0], 42);
        assert_eq!(watch.update(&ram, false, true), [None, None]);
        assert_eq!(
            watch.update(&ram, false, true),
            [None, Some(RunnerMsg::NuzlockeEncounter(None))]
        );
        // A real battle end is still followed by a new encounter on a new PID.
        ram[0x30..0x32].copy_from_slice(&0x2100u16.to_le_bytes());
        ram[0x2800] = 2;
        assert_eq!(watch.update(&ram, false, true), [None, None]);
        assert!(matches!(
            watch.update(&ram, false, true),
            [None, Some(RunnerMsg::NuzlockeEncounter(Some(encounter)))]
                if encounter.map == 63 && encounter.opponent[0] == 2
        ));
    }
}
