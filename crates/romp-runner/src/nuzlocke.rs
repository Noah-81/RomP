use romp_proto::msg::{NuzlockeLayout, NuzlockeLayouts, NuzlockeTeam, RunnerMsg};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use romp_runner::archive::LoadedRom;

const RAM_BASE: u32 = 0x0200_0000;
const RAM_SIZE: usize = 0x0040_0000;
const GEN4_RECORD_SIZE: usize = 236;

pub struct Watch {
    code: String,
    layout: NuzlockeLayout,
    next_read: Instant,
    previous: Vec<u8>,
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
        Some(Self {
            code,
            layout,
            next_read: Instant::now(),
            previous: Vec::new(),
        })
    }

    pub fn due(&mut self, now: Instant) -> bool {
        if now < self.next_read {
            return false;
        }
        self.next_read = now + Duration::from_secs(1);
        true
    }

    pub fn update(&mut self, ram: &[u8]) -> Option<RunnerMsg> {
        let team = read_team(ram, self.layout).unwrap_or_default();
        if team == self.previous {
            return None;
        }
        self.previous = team.to_vec();
        Some(RunnerMsg::NuzlockeTeam((!team.is_empty()).then(|| {
            NuzlockeTeam {
                code: self.code.clone(),
                bytes: team.to_vec(),
            }
        })))
    }
}

fn read_team(ram: &[u8], layout: NuzlockeLayout) -> Option<&[u8]> {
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
    Some(
        base.and_then(|base| battle_team(ram, layout, base, team))
            .unwrap_or(team),
    )
}

fn word(ram: &[u8], offset: u32) -> Option<u32> {
    Some(u32::from_le_bytes(
        ram.get(offset as usize..)?.get(..4)?.try_into().ok()?,
    ))
}

fn battle_team<'a>(
    ram: &'a [u8],
    layout: NuzlockeLayout,
    base: u32,
    team: &[u8],
) -> Option<&'a [u8]> {
    let status = ram.get(layout.battle_status? as usize..)?.get(..2)?;
    let status = u16::from_le_bytes(status.try_into().ok()?);
    if !matches!(status, 0x2100 | 0x2101 | 0xf7f3) {
        return None;
    }

    let opponent = base.checked_add(layout.opponent?)?;
    let start = base.checked_add(layout.battle_team?)? as usize;
    let battle = ram.get(start..)?.get(..team.len())?;
    // Same readiness check as the Atelier player. The lead can move to another slot in battle.
    let lead_present = battle
        .chunks_exact(GEN4_RECORD_SIZE)
        .any(|record| record[..4] == team[..4]);
    (lead_present && word(ram, opponent)? != 0).then_some(battle)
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
        };
        let mut ram = vec![0; RAM_SIZE];
        ram[2984..2988].copy_from_slice(&(RAM_BASE + 0x1000).to_le_bytes());
        ram[0x1020..0x1024].copy_from_slice(&(RAM_BASE + 0x2000).to_le_bytes());
        let start = 0x2000 + 180;
        ram[start - 4] = 1;
        ram[start] = 42;
        let mut watch = Watch {
            code: "CPUF".into(),
            layout,
            next_read: Instant::now(),
            previous: Vec::new(),
        };
        assert!(
            matches!(watch.update(&ram), Some(RunnerMsg::NuzlockeTeam(Some(team)))
                         if team.bytes.len() == 236 && team.bytes[0] == 42)
        );
        assert!(watch.update(&ram).is_none());
        ram[start] = 43;
        assert!(
            matches!(watch.update(&ram), Some(RunnerMsg::NuzlockeTeam(Some(team)))
                         if team.bytes[0] == 43)
        );
        ram[2984..2988].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(watch.update(&ram), Some(RunnerMsg::NuzlockeTeam(None)));
        assert!(watch.update(&ram).is_none());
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
        };
        ram[start - 4] = 1;
        assert_eq!(read_team(&ram, layout).unwrap().len(), 220);
        ram[start - 4] = 2;
        assert!(read_team(&ram, layout).is_none());
        ram[start - 4] = 7;
        assert!(read_team(&ram, layout).is_none());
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
        };
        let mut ram = vec![0; RAM_SIZE];
        ram[0x20..0x24].copy_from_slice(&(RAM_BASE + 0x1000).to_le_bytes());
        ram[0x1020..0x1024].copy_from_slice(&(RAM_BASE + 0x2000).to_le_bytes());
        ram[0x20fc] = 2;
        ram[0x2100] = 42;
        ram[0x2100 + GEN4_RECORD_SIZE] = 43;
        ram[0x2400] = 43;
        assert_eq!(read_team(&ram, layout).unwrap()[0], 42);
        ram[0x30..0x32].copy_from_slice(&0x2100u16.to_le_bytes());
        ram[0x2800] = 1;
        assert_eq!(read_team(&ram, layout).unwrap()[0], 42);
        ram[0x2400 + GEN4_RECORD_SIZE] = 42;
        assert_eq!(read_team(&ram, layout).unwrap()[0], 43);
        ram[0x30..0x32].fill(0);
        assert_eq!(read_team(&ram, layout).unwrap()[0], 42);
    }
}
