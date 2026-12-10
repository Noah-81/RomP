use romp_proto::msg::{
    NuzlockeEncounter, NuzlockeLayout, NuzlockeLayouts, NuzlockeTeam, RunnerMsg,
};
use std::fs::File;
use std::io::Read;
use std::time::{Duration, Instant};

use romp_runner::archive::LoadedRom;

const RAM_BASE: u32 = 0x0200_0000;
const RAM_SIZE: usize = 0x0040_0000;
const GEN4_RECORD_SIZE: usize = 236;
const GEN5_RECORD_SIZE: usize = 220;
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
    source: Source,
    next_read: Instant,
    previous: Vec<u8>,
    encounters: Encounters,
}

/// Where the team comes from: a known layout, or a team searched in main RAM.
enum Source {
    Known(NuzlockeLayout),
    Detect(Detect),
}

struct Detect {
    /// The language family's layout, tried before searching.
    family: Option<NuzlockeLayout>,
    gen: u8,
    /// The team's first record once found; kept until it turns invalid.
    found: Option<u32>,
}

impl Watch {
    pub fn new(rom: &LoadedRom, mut layouts: NuzlockeLayouts) -> Option<Self> {
        let mut header = [0; 0x20];
        if let Some(bytes) = &rom.bytes {
            header.copy_from_slice(bytes.get(..0x20)?);
        } else {
            let mut rom = File::open(&rom.effective_path).ok()?;
            rom.read_exact(&mut header).ok()?;
        }
        let code = &header[12..16];
        if !code
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            return None;
        }
        let code = String::from_utf8(code.to_vec()).ok()?;
        if let Some(layout) = layouts.games.remove(&code) {
            return Some(Self::with_source(code, Source::Known(layout)));
        }
        // Without an exact entry, only a language family or a POKEMON header title
        // makes the game worth searching.
        let family = layouts.families.remove(&code[..3]);
        if family.is_none() && !header[..12].starts_with(b"POKEMON") {
            return None;
        }
        // The checksum alone cannot tell 236 from 220 bytes apart when n = 1, so the
        // generation comes from the known code, else from the header's unit code.
        let gen = family.map_or(if header[0x12] == 2 { 5 } else { 4 }, |l| l.gen);
        Some(Self::with_source(
            code,
            Source::Detect(Detect {
                family,
                gen,
                found: None,
            }),
        ))
    }

    #[cfg(test)]
    fn with_layout(code: String, layout: NuzlockeLayout) -> Self {
        Self::with_source(code, Source::Known(layout))
    }

    fn with_source(code: String, source: Source) -> Self {
        Self {
            code,
            source,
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
        let Source::Known(layout) = &self.source else {
            return false;
        };
        if layout.gen != 4 || layout.opponent_trainer.is_none() {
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
        let mut overlay = None;
        let (mut team_bytes, battle, known) = match &mut self.source {
            Source::Known(layout) => {
                let layout = *layout;
                match read_party(ram, layout) {
                    Some(party) => {
                        overlay = gen5_battle_hp(ram, layout, party.bytes);
                        (party.bytes, party.battle, true)
                    }
                    None => (&[][..], None, true),
                }
            }
            // A detected team gets no battle or encounter tracking.
            Source::Detect(detect) => (detect.update(ram, team_due).unwrap_or(&[]), None, false),
        };
        if let Some(bytes) = overlay.as_deref() {
            team_bytes = bytes;
        }
        let team = team_due.then(|| self.update_team(team_bytes)).flatten();
        let encounter = (encounter_due && known)
            .then(|| self.update_encounter(ram, battle))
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
        let Source::Known(layout) = &self.source else {
            return None;
        };
        let layout = *layout;
        let wild = battle.and_then(|battle| {
            let key = battle.wild_key(ram.get(..RAM_SIZE)?, layout)?;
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

impl Detect {
    /// The team bytes on a due read. Searches run at most once per call, so at most
    /// once per second through `Watch::due`.
    fn update<'a>(&mut self, ram: &'a [u8], team_due: bool) -> Option<&'a [u8]> {
        if !team_due {
            return None;
        }
        if let Some(family) = self.family {
            if let Some(party) = read_party(ram, family) {
                return Some(party.bytes);
            }
        }
        // The live party sits below every copy the game keeps, so a lower block always
        // wins, even over a copy picked before the first Pokémon was received.
        let kept = self
            .found
            .filter(|&start| still_valid(ram, self.gen, start));
        self.found = search_team(ram, self.gen, kept.unwrap_or(RAM_SIZE as u32)).or(kept);
        self.found
            .and_then(|start| detected_team(ram, self.gen, start))
    }
}

fn record_size(gen: u8) -> usize {
    if gen == 5 {
        GEN5_RECORD_SIZE
    } else {
        GEN4_RECORD_SIZE
    }
}

/// The team's records at `start` (count at `start - 4`), when the count still fits.
fn detected_team<'a>(ram: &'a [u8], gen: u8, start: u32) -> Option<&'a [u8]> {
    let ram = ram.get(..RAM_SIZE)?;
    let count = usize::from(*ram.get(start.checked_sub(4)? as usize)?);
    if !(1..=6).contains(&count) {
        return None;
    }
    ram.get(start as usize..)?.get(..count * record_size(gen))
}

/// A found position stays valid while the team block is still there. The game sometimes
/// decrypts records in place (bytes 4..6 no longer zero): that is still the same team, not
/// a reason to search elsewhere. Anything else must pass its checksum, or stale memory left
/// after a reset or a state load would be kept forever.
fn still_valid(ram: &[u8], gen: u8, start: u32) -> bool {
    let capacity = start.checked_sub(8).and_then(|addr| word(ram, addr));
    capacity == Some(6)
        && detected_team(ram, gen, start).is_some_and(|team| {
            team.chunks_exact(record_size(gen)).all(|record| {
                record[..4] != [0; 4] && (record[4..6] != [0, 0] || valid_record(record))
            })
        })
}

/// A record is encrypted with its own checksum as the XOR seed: the u16 at byte 6
/// must equal the sum of the decrypted u16 words of bytes 8..136.
fn valid_record(record: &[u8]) -> bool {
    if record.len() < 136 || record[..4].iter().all(|&b| b == 0) || record[4..6] != [0, 0] {
        return false;
    }
    let checksum = u16::from_le_bytes([record[6], record[7]]);
    let mut seed = u32::from(checksum);
    let mut sum = 0u16;
    for chunk in record[8..136].chunks_exact(2) {
        seed = seed.wrapping_mul(0x41C64E6D).wrapping_add(0x6073);
        let word = u16::from_le_bytes([chunk[0], chunk[1]]) ^ (seed >> 16) as u16;
        sum = sum.wrapping_add(word);
    }
    sum == checksum
}

/// A team block at `addr`: u32 capacity 6, u32 count 1..=6, then that many valid records.
fn team_at(ram: &[u8], addr: u32, size: usize) -> bool {
    if word(ram, addr) != Some(6) {
        return false;
    }
    let Some(count @ 1..=6) = word(ram, addr + 4) else {
        return false;
    };
    ram.get(addr as usize + 8..)
        .and_then(|rest| rest.get(..count as usize * size))
        .is_some_and(|team| team.chunks_exact(size).all(valid_record))
}

/// The first record of the lowest team block starting below `end`. Save RAM is no help to
/// choose: after starting over, it still names the team of the previous game.
fn search_team(ram: &[u8], gen: u8, end: u32) -> Option<u32> {
    let ram = ram.get(..RAM_SIZE)?;
    (0..end.saturating_sub(8))
        .step_by(4)
        .find(|&addr| team_at(ram, addr, record_size(gen)))
        .map(|addr| addr + 8)
}

fn read_party(ram: &[u8], layout: NuzlockeLayout) -> Option<Party<'_>> {
    let ram = ram.get(..RAM_SIZE)?;
    let (base, size) = match (layout.gen, layout.pointer, layout.offset) {
        (4, Some(pointer), Some(offset)) => {
            let first = word(ram, pointer)?.checked_sub(RAM_BASE)?;
            let second = word(ram, first.checked_add(offset)?)?.checked_sub(RAM_BASE)?;
            (Some(second), GEN4_RECORD_SIZE)
        }
        (5, None, _) => (None, GEN5_RECORD_SIZE),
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

/// Gen 5 only, while a battle signature is present: the main battle data table holds up to
/// six pointers to the player's BattleMon structures. Each one points at its PK5 record and
/// carries the live HP, so those HP are copied into the team records' encrypted tail (PID and
/// checksum stay valid) and the Atelier shows live HP and KOs. Any doubt (pointer out of RAM,
/// PK5 not in the team, HP above max) falls back to the overworld team.
fn gen5_battle_hp(ram: &[u8], layout: NuzlockeLayout, team: &[u8]) -> Option<Vec<u8>> {
    if layout.gen != 5 {
        return None;
    }
    let ram = ram.get(..RAM_SIZE)?;
    let status = half_word(ram, layout.battle_status?)?;
    if !matches!(status, 0x2100 | 0x2101 | 0xF7F3) {
        return None;
    }
    let table = layout.battle_table?;
    let mut patched = team.to_vec();
    let mut seen = 0usize;
    for slot in 0..6u32 {
        let ptr = word(ram, table.checked_add(slot * 4)?)?;
        if ptr == 0 {
            continue;
        }
        let bmon = usize::try_from(ptr.checked_sub(RAM_BASE)?).ok()?;
        if bmon + 0x12 > RAM_SIZE {
            return None;
        }
        let src = word(ram, bmon as u32)?.checked_sub(RAM_BASE)? as usize;
        if src + GEN5_RECORD_SIZE > RAM_SIZE {
            return None;
        }
        let hp_max = half_word(ram, bmon as u32 + 0x0E)?;
        let hp = half_word(ram, bmon as u32 + 0x10)?;
        if hp > hp_max {
            return None;
        }
        let pid = word(ram, src as u32)?;
        let Some(index) = team
            .chunks_exact(GEN5_RECORD_SIZE)
            .position(|record| record[..4] == pid.to_le_bytes())
        else {
            return None;
        };
        let record = &mut patched[index * GEN5_RECORD_SIZE..(index + 1) * GEN5_RECORD_SIZE];
        xor_tail(record, pid);
        record[0x8E..0x90].copy_from_slice(&hp.to_le_bytes());
        record[0x90..0x92].copy_from_slice(&hp_max.to_le_bytes());
        xor_tail(record, pid);
        seen += 1;
    }
    (seen > 0).then_some(patched)
}

/// The team tail (from 0x88) is XOR-encrypted with a keystream seeded by the PID; the
/// operation is symmetric, so the same call decrypts and re-encrypts.
fn xor_tail(record: &mut [u8], pid: u32) {
    let mut seed = pid;
    for chunk in record[0x88..].chunks_exact_mut(2) {
        seed = seed.wrapping_mul(0x41C64E6D).wrapping_add(0x6073);
        let plain = u16::from_le_bytes([chunk[0], chunk[1]]) ^ (seed >> 16) as u16;
        chunk.copy_from_slice(&plain.to_le_bytes());
    }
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
            battle_table: None,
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
            battle_table: None,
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
            battle_table: None,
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

    /// A record whose checksum at byte 6 is the seed of its own XOR encryption.
    fn make_record(pid: u32, size: usize) -> Vec<u8> {
        let mut record = vec![0u8; size];
        record[..4].copy_from_slice(&pid.to_le_bytes());
        for (i, byte) in record[8..136].iter_mut().enumerate() {
            *byte = (i as u8).wrapping_mul(31).wrapping_add(5);
        }
        let sum = record[8..136]
            .chunks_exact(2)
            .map(|w| u16::from_le_bytes([w[0], w[1]]))
            .fold(0u16, u16::wrapping_add);
        record[6..8].copy_from_slice(&sum.to_le_bytes());
        let mut seed = u32::from(sum);
        for chunk in record[8..136].chunks_exact_mut(2) {
            seed = seed.wrapping_mul(0x41C64E6D).wrapping_add(0x6073);
            let plain = u16::from_le_bytes([chunk[0], chunk[1]]);
            chunk.copy_from_slice(&(plain ^ (seed >> 16) as u16).to_le_bytes());
        }
        record
    }

    fn plant_team(ram: &mut [u8], addr: usize, pids: &[u32], size: usize) {
        ram[addr..addr + 4].copy_from_slice(&6u32.to_le_bytes());
        ram[addr + 4..addr + 8].copy_from_slice(&(pids.len() as u32).to_le_bytes());
        for (i, pid) in pids.iter().enumerate() {
            let start = addr + 8 + i * size;
            ram[start..start + size].copy_from_slice(&make_record(*pid, size));
        }
    }

    fn detected_watch(gen: u8) -> Watch {
        Watch::with_source(
            "XXXX".into(),
            Source::Detect(Detect {
                family: None,
                gen,
                found: None,
            }),
        )
    }

    #[test]
    fn finds_a_team_in_ram_and_keeps_its_position() {
        let mut ram = vec![0; RAM_SIZE];
        plant_team(&mut ram, 0x1000, &[0x1111_2222], GEN4_RECORD_SIZE);
        let mut watch = detected_watch(4);
        assert!(matches!(
            watch.update(&ram, true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                if team.bytes.len() == 236 && team.bytes[..4] == 0x1111_2222u32.to_le_bytes()
        ));
        assert_eq!(watch.update(&ram, true, false), [None, None]);
        // In-place decryption (bytes 4..6 set) keeps the found position.
        ram[0x1008 + 4] = 9;
        assert!(matches!(
            watch.update(&ram, true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None] if team.bytes[4] == 9
        ));
        // A detected team never reports an encounter.
        assert_eq!(watch.update(&ram, false, true), [None, None]);
        // Once the position turns invalid, the search runs again.
        ram[0x1008..0x100c].fill(0);
        plant_team(&mut ram, 0x8000, &[0x3333_4444], GEN4_RECORD_SIZE);
        assert!(matches!(
            watch.update(&ram, true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                if team.bytes[..4] == 0x3333_4444u32.to_le_bytes()
        ));
    }

    #[test]
    fn a_lower_block_replaces_a_copy_found_first() {
        let mut ram = vec![0; RAM_SIZE];
        plant_team(&mut ram, 0x2000, &[0xBBBB_0002], GEN4_RECORD_SIZE);
        let mut watch = detected_watch(4);
        assert!(matches!(
            watch.update(&ram, true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                if team.bytes[..4] == 0xBBBB_0002u32.to_le_bytes()
        ));
        // The first Pokémon arrives in the live party, lower than the copy.
        plant_team(&mut ram, 0x1000, &[0xAAAA_0001], GEN4_RECORD_SIZE);
        assert!(matches!(
            watch.update(&ram, true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                if team.bytes[..4] == 0xAAAA_0001u32.to_le_bytes()
        ));
    }

    #[test]
    fn reads_the_generation_from_the_header_when_the_code_is_unknown() {
        let rom = |title: &[u8], unit: u8| {
            let mut header = vec![0u8; 0x40];
            header[..title.len()].copy_from_slice(title);
            header[12..16].copy_from_slice(b"ABCD");
            header[0x12] = unit;
            LoadedRom {
                effective_path: "rom.nds".into(),
                bytes: Some(header),
            }
        };
        let empty = NuzlockeLayouts {
            games: Default::default(),
            families: Default::default(),
        };
        let watch = Watch::new(&rom(b"POKEMON BLD", 2), empty.clone()).unwrap();
        let Source::Detect(detect) = &watch.source else {
            panic!("expected a detected team source")
        };
        assert_eq!(detect.gen, 5);
        let watch = Watch::new(&rom(b"POKEMON BLD", 0), empty.clone()).unwrap();
        let Source::Detect(detect) = &watch.source else {
            panic!("expected a detected team source")
        };
        assert_eq!(detect.gen, 4);
        // An unknown code without a POKEMON title is not searched.
        assert!(Watch::new(&rom(b"SUPER MARIO", 0), empty.clone()).is_none());
        // An exact entry keeps the known layout, whatever the title.
        let mut games = NuzlockeLayouts {
            games: Default::default(),
            families: Default::default(),
        };
        games.games.insert(
            "ABCD".into(),
            NuzlockeLayout {
                gen: 4,
                pointer: Some(1),
                offset: Some(2),
                team: 3,
                battle_status: None,
                battle_team: None,
                opponent: None,
                opponent_trainer: None,
                map: None,
                parent_map: None,
                battle_table: None,
            },
        );
        let watch = Watch::new(&rom(b"SUPER MARIO", 0), games).unwrap();
        assert!(matches!(watch.source, Source::Known(_)));
        // A language family is tried even without a POKEMON title, and gives the generation.
        let mut families = NuzlockeLayouts {
            games: Default::default(),
            families: Default::default(),
        };
        families.families.insert(
            "ABC".into(),
            NuzlockeLayout {
                gen: 5,
                pointer: None,
                offset: None,
                team: 0x100,
                battle_status: None,
                battle_team: None,
                opponent: None,
                opponent_trainer: None,
                map: None,
                parent_map: None,
                battle_table: None,
            },
        );
        let watch = Watch::new(&rom(b"SUPER MARIO", 0), families).unwrap();
        let Source::Detect(detect) = &watch.source else {
            panic!("expected a detected team source")
        };
        assert_eq!(detect.gen, 5);
        assert!(detect.family.is_some());
    }

    #[test]
    fn detects_gen5_teams_with_220_byte_records() {
        let mut ram = vec![0; RAM_SIZE];
        plant_team(
            &mut ram,
            0x4000,
            &[0x1234_5678, 0x9abc_def0],
            GEN5_RECORD_SIZE,
        );
        let mut watch = detected_watch(5);
        assert!(matches!(
            watch.update(&ram, true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                if team.bytes.len() == 2 * 220 && team.bytes[..4] == 0x1234_5678u32.to_le_bytes()
        ));
    }

    fn gen5_layout() -> NuzlockeLayout {
        NuzlockeLayout {
            gen: 5,
            pointer: None,
            offset: None,
            team: 0x1000,
            battle_status: Some(0x30),
            battle_team: None,
            opponent: None,
            opponent_trainer: None,
            map: None,
            parent_map: None,
            battle_table: Some(0x40),
        }
    }

    /// An equipe whose first record starts at `start` (count at `start - 4`), per the layout.
    fn plant_layout_team(ram: &mut [u8], start: usize, pids: &[u32], size: usize) {
        ram[start - 4] = pids.len() as u8;
        for (i, pid) in pids.iter().enumerate() {
            let at = start + i * size;
            ram[at..at + size].copy_from_slice(&make_record(*pid, size));
        }
    }

    /// A Gen 5 battle scene: signature, pointer table, a BattleMon at 0x2000 pointing to
    /// the PK5 at `src`, with the given live HP.
    fn plant_gen5_battle(
        ram: &mut [u8],
        status: u16,
        table: &[u32],
        src: u32,
        pid: u32,
        hp: u16,
        hp_max: u16,
    ) {
        ram[0x30..0x32].copy_from_slice(&status.to_le_bytes());
        for (i, ptr) in table.iter().enumerate() {
            ram[0x40 + i * 4..0x44 + i * 4].copy_from_slice(&ptr.to_le_bytes());
        }
        ram[0x2000..0x2004].copy_from_slice(&(RAM_BASE + src).to_le_bytes());
        ram[0x200E..0x2010].copy_from_slice(&hp_max.to_le_bytes());
        ram[0x2010..0x2012].copy_from_slice(&hp.to_le_bytes());
        ram[src as usize..src as usize + 4].copy_from_slice(&pid.to_le_bytes());
    }

    /// The live HP of a record, once its tail is decrypted with its own PID.
    fn record_hp(record: &[u8]) -> (u16, u16) {
        let mut copy = record.to_vec();
        xor_tail(
            &mut copy,
            u32::from_le_bytes(record[..4].try_into().unwrap()),
        );
        (
            u16::from_le_bytes(copy[0x8E..0x90].try_into().unwrap()),
            u16::from_le_bytes(copy[0x90..0x92].try_into().unwrap()),
        )
    }

    #[test]
    fn gen5_battle_copies_live_hp_and_kos_into_the_team_packet() {
        let mut ram = vec![0; RAM_SIZE];
        let pid = 0x1234_5678;
        plant_layout_team(&mut ram, 0x1000, &[pid], GEN5_RECORD_SIZE);
        let table = [RAM_BASE + 0x2000, 0, 0, 0, 0, 0];
        plant_gen5_battle(&mut ram, 0x2100, &table, 0x3000, pid, 17, 19);
        let mut watch = Watch::with_layout("IRBF".into(), gen5_layout());
        let [team, encounter] = watch.update(&ram, true, false);
        assert_eq!(encounter, None);
        let Some(RunnerMsg::NuzlockeTeam(Some(team))) = team else {
            panic!("expected a team packet")
        };
        assert_eq!(team.bytes.len(), GEN5_RECORD_SIZE);
        assert_eq!(team.bytes[..4], pid.to_le_bytes());
        assert!(valid_record(&team.bytes));
        assert_eq!(record_hp(&team.bytes), (17, 19));
        // A KO reads as 0 HP.
        plant_gen5_battle(&mut ram, 0x2100, &table, 0x3000, pid, 0, 19);
        let [team, _] = watch.update(&ram, true, false);
        let Some(RunnerMsg::NuzlockeTeam(Some(team))) = team else {
            panic!("expected a team packet")
        };
        assert_eq!(record_hp(&team.bytes), (0, 19));
        // Out of battle, the overworld team is sent unchanged.
        plant_gen5_battle(&mut ram, 0xF841, &table, 0x3000, pid, 0, 19);
        let [team, _] = watch.update(&ram, true, false);
        let Some(RunnerMsg::NuzlockeTeam(Some(team))) = team else {
            panic!("expected a team packet")
        };
        assert_eq!(team.bytes, ram[0x1000..0x1000 + GEN5_RECORD_SIZE]);
    }

    #[test]
    fn gen5_doubtful_battle_data_falls_back_to_the_overworld_team() {
        let mut ram = vec![0; RAM_SIZE];
        let pid = 0xAABB_CCDD;
        plant_layout_team(&mut ram, 0x1000, &[pid], GEN5_RECORD_SIZE);
        fn team(ram: &[u8]) -> &[u8] {
            &ram[0x1000..0x1000 + GEN5_RECORD_SIZE]
        }
        let layout = gen5_layout();
        // Pointer outside DS RAM.
        plant_gen5_battle(
            &mut ram,
            0x2100,
            &[0x1000, 0, 0, 0, 0, 0],
            0x3000,
            pid,
            3,
            19,
        );
        assert!(gen5_battle_hp(&ram, layout, team(&ram)).is_none());
        // BattleMon PK5 not in the team (capture demo): no HP overlay.
        plant_gen5_battle(
            &mut ram,
            0x2100,
            &[RAM_BASE + 0x2000, 0, 0, 0, 0, 0],
            0x3000,
            0x9999_9999,
            3,
            19,
        );
        assert!(gen5_battle_hp(&ram, layout, team(&ram)).is_none());
        // Incoherent HP (above max).
        plant_gen5_battle(
            &mut ram,
            0x2100,
            &[RAM_BASE + 0x2000, 0, 0, 0, 0, 0],
            0x3000,
            pid,
            25,
            19,
        );
        assert!(gen5_battle_hp(&ram, layout, team(&ram)).is_none());
        // Valid data again: the overlay applies.
        plant_gen5_battle(
            &mut ram,
            0x2100,
            &[RAM_BASE + 0x2000, 0, 0, 0, 0, 0],
            0x3000,
            pid,
            15,
            19,
        );
        let patched = gen5_battle_hp(&ram, layout, team(&ram)).unwrap();
        assert_eq!(record_hp(&patched), (15, 19));
    }

    #[test]
    fn gen4_never_uses_the_battle_table() {
        let mut ram = vec![0; RAM_SIZE];
        let mut layout = gen5_layout();
        layout.gen = 4;
        layout.pointer = Some(0x20);
        layout.offset = Some(32);
        layout.team = 0x100;
        plant_layout_team(&mut ram, 0x2100, &[0x1111_2222], GEN4_RECORD_SIZE);
        ram[0x30..0x32].copy_from_slice(&0x2100u16.to_le_bytes());
        ram[0x40..0x44].copy_from_slice(&(RAM_BASE + 0x2000).to_le_bytes());
        let team = &ram[0x2100..0x2100 + GEN4_RECORD_SIZE];
        assert!(gen5_battle_hp(&ram, layout, team).is_none());
    }
}
