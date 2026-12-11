use romp_proto::msg::{
    NuzlockeEncounter, NuzlockeLayout, NuzlockeLayout3ds, NuzlockeLayouts, NuzlockeTeam, RunnerMsg,
};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::time::{Duration, Instant};

use romp_runner::archive::LoadedRom;

const RAM_BASE: u32 = 0x0200_0000;
const RAM_SIZE: usize = 0x0040_0000;
const GEN4_RECORD_SIZE: usize = 236;
const GEN5_RECORD_SIZE: usize = 220;
const ENCOUNTER_SAMPLE_FRAMES: u8 = 12;
/// A Gen 6/7 team record: 232 encrypted box bytes plus 28 encrypted stat bytes.
const PK67_SIZE: usize = 260;
const PK67_BLOCK: usize = 232;
/// The party header sits at the first object's address minus this: six pointers to the
/// party objects, then the member count at +0x18.
const PARTY_HEADER_SIZE: u32 = 0x8C;
/// Each party object points to its own data at +0 and its stats at +0x158.
const PARTY_STATS_OFFSET: u32 = 0x158;

/// Block position table of the Gen 3-7 record shuffle (PKHeX BlockPosition, via the
/// Atelier's gen4.pokemon.POSITIONS).
const POSITIONS: [u8; 96] = [
    0, 1, 2, 3, 0, 1, 3, 2, 0, 2, 1, 3, 0, 3, 1, 2, 0, 2, 3, 1, 0, 3, 2, 1, //
    1, 0, 2, 3, 1, 0, 3, 2, 2, 0, 1, 3, 3, 0, 1, 2, 2, 0, 3, 1, 3, 0, 2, 1, //
    1, 2, 0, 3, 1, 3, 0, 2, 2, 1, 0, 3, 3, 1, 0, 2, 2, 3, 0, 1, 3, 2, 0, 1, //
    1, 2, 3, 0, 1, 3, 2, 0, 2, 1, 3, 0, 3, 1, 2, 0, 2, 3, 1, 0, 3, 2, 1, 0,
];

/// Where a watch reads the game's memory: a flat main-RAM view for the DS, or the 3DS
/// core's virtual-memory extension.
pub trait WatchMemory {
    /// The whole main RAM, for the DS sources; None for a 3DS core.
    fn ram(&mut self) -> Option<&[u8]>;
    /// Reads `out.len()` bytes at a virtual address; false when refused.
    fn read_virtual(&mut self, address: u32, out: &mut [u8]) -> bool;
    /// The loaded title's id (3DS core extension); 0 when there is none.
    fn title_id(&mut self) -> u64;
}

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

/// Where the team comes from: a known layout, a team searched in main RAM, or the 3DS
/// core's memory read through its RomP extension.
enum Source {
    Known(NuzlockeLayout),
    Detect(Detect),
    ThreeDs(ThreeDs),
}

struct Detect {
    /// The language family's layout, tried before searching.
    family: Option<NuzlockeLayout>,
    gen: u8,
    /// The team's first record once found; kept until it turns invalid.
    found: Option<u32>,
}

/// The 3DS live team: candidate party addresses per title id, tried through the core's
/// read-only memory extension.
struct ThreeDs {
    games: BTreeMap<String, NuzlockeLayout3ds>,
    /// The candidate address that validated for the current title, kept until it stops.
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

    /// A 3DS watch: the title id comes from the core at run time, not from a ROM header,
    /// so the layouts' jeux_3ds table is kept whole and matched per read.
    pub fn new_3ds(layouts: NuzlockeLayouts) -> Option<Self> {
        if layouts.games_3ds.is_empty() {
            return None;
        }
        Some(Self::with_source(
            String::new(),
            Source::ThreeDs(ThreeDs {
                games: layouts.games_3ds,
                found: None,
            }),
        ))
    }

    /// Whether this watch reads a 3DS core's memory through its extension.
    pub fn is_3ds(&self) -> bool {
        matches!(self.source, Source::ThreeDs(_))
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
        mem: &mut dyn WatchMemory,
        team_due: bool,
        encounter_due: bool,
    ) -> [Option<RunnerMsg>; 2] {
        if self.is_3ds() {
            return self.update_3ds(mem, team_due);
        }
        let Some(ram) = mem.ram() else {
            return [None, None];
        };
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
            Source::ThreeDs(_) => unreachable!("handled above"),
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

    /// The 3DS team, once a second like the DS reads. Any doubt (unknown title, no
    /// candidate address validating) sends nothing at all, not even an emptying.
    fn update_3ds(&mut self, mem: &mut dyn WatchMemory, team_due: bool) -> [Option<RunnerMsg>; 2] {
        let read = match &mut self.source {
            Source::ThreeDs(tds) => tds.update(mem, team_due),
            _ => None,
        };
        let Some((code, team)) = read else {
            return [None, None];
        };
        self.code = code;
        let team = team_due.then(|| self.update_team(&team)).flatten();
        [team, None]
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

impl ThreeDs {
    /// The title id and team bytes on a due read, once a candidate address validates.
    /// The address that worked is tried first next time; if no candidate validates, any
    /// doubt means nothing is sent.
    fn update(&mut self, mem: &mut dyn WatchMemory, team_due: bool) -> Option<(String, Vec<u8>)> {
        if !team_due {
            return None;
        }
        let title = mem.title_id();
        if title == 0 {
            self.found = None;
            return None;
        }
        let code = format!("{title:016X}");
        let Some(game) = self.games.get(&code) else {
            self.found = None;
            return None;
        };
        let mut candidates: Vec<u32> = Vec::with_capacity(game.teams.len() + 1);
        if let Some(found) = self.found {
            if game.teams.contains(&found) {
                candidates.push(found);
            } else {
                self.found = None;
            }
        }
        for address in &game.teams {
            if !candidates.contains(address) {
                candidates.push(*address);
            }
        }
        for address in candidates {
            if let Some(team) = read_3ds_party(mem, address) {
                self.found = Some(address);
                return Some((code, team));
            }
        }
        self.found = None;
        None
    }
}

/// The party records at a candidate address: the header at `address - 0x8C` holds six u32
/// pointers to the party objects, the member count as a byte at +0x18, and the first
/// object's data address as a u32 at +0x50. Each object points through the u32 at +4 to
/// its 232 encrypted box bytes and through the u32 at +8 to its 28 encrypted stat bytes
/// (box + 0x158); a PK6/PK7 record is the 232 + 28 concatenation, in the header's slot order.
fn read_3ds_party(mem: &mut dyn WatchMemory, address: u32) -> Option<Vec<u8>> {
    let mut header = [0u8; PARTY_HEADER_SIZE as usize];
    let header_at = address.checked_sub(PARTY_HEADER_SIZE)?;
    if !mem.read_virtual(header_at, &mut header) {
        return None;
    }
    // The header names the first object's data address: a mismatch means the candidate
    // address is not a party header at all.
    if u32::from_le_bytes(header[0x50..0x54].try_into().ok()?) != address {
        return None;
    }
    let count = header[0x18];
    if !(1..=6).contains(&count) {
        return None;
    }
    let mut team = Vec::with_capacity(count as usize * PK67_SIZE);
    for slot in 0..count as usize {
        let object = u32::from_le_bytes(header[slot * 4..slot * 4 + 4].try_into().ok()?);
        if !plausible_3ds_pointer(object) {
            return None;
        }
        let mut object_header = [0u8; 12];
        if !mem.read_virtual(object, &mut object_header) {
            return None;
        }
        let box_at = u32::from_le_bytes(object_header[4..8].try_into().ok()?);
        let stats = u32::from_le_bytes(object_header[8..12].try_into().ok()?);
        if !plausible_3ds_pointer(box_at) || stats != box_at + PARTY_STATS_OFFSET {
            return None;
        }
        let mut record = [0u8; PK67_SIZE];
        if !mem.read_virtual(box_at, &mut record[..PK67_BLOCK]) {
            return None;
        }
        if !mem.read_virtual(stats, &mut record[PK67_BLOCK..]) {
            return None;
        }
        if !valid_pk67(&record[..PK67_BLOCK]) {
            return None;
        }
        team.extend_from_slice(&record);
    }
    Some(team)
}

/// A party pointer must sit inside one of the heaps the core's extension accepts, with
/// room for what it names; anything else is a doubt, not a read to try.
fn plausible_3ds_pointer(pointer: u32) -> bool {
    const HEAPS: [(u32, u32); 3] = [
        (0x0800_0000, 0x1000_0000),
        (0x1400_0000, 0x1C00_0000),
        (0x3000_0000, 0x4000_0000),
    ];
    HEAPS.iter().any(|&(low, high)| {
        u64::from(pointer) >= u64::from(low) && u64::from(pointer) < u64::from(high)
    })
}

/// A Gen 6/7 box is valid when its checksum holds: the 224 bytes after the 8-byte header
/// are XOR-encrypted with a keystream seeded by the encryption constant (u32 at +0), the
/// four 56-byte blocks are unshuffled per that constant, and the u16 at +6 equals the sum
/// of the 112 decrypted u16 words. Same check as the Atelier's gen6.pokemon.Pokemon6.
fn valid_pk67(record: &[u8]) -> bool {
    if record.len() < PK67_BLOCK || record[..8].iter().all(|&b| b == 0) {
        return false;
    }
    let ec = u32::from_le_bytes(record[..4].try_into().unwrap());
    let mut seed = ec;
    let mut data = [0u8; PK67_BLOCK - 8];
    for (chunk, src) in data.chunks_exact_mut(2).zip(record[8..].chunks_exact(2)) {
        seed = seed.wrapping_mul(0x41C64E6D).wrapping_add(0x6073);
        let word = u16::from_le_bytes([src[0], src[1]]) ^ (seed >> 16) as u16;
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    let shuffle = ((ec >> 13) & 31) % 24;
    let mut sum = 0u16;
    for i in 0..4 {
        let j = POSITIONS[shuffle as usize * 4 + i] as usize;
        for word in data[j * 56..(j + 1) * 56].chunks_exact(2) {
            sum = sum.wrapping_add(u16::from_le_bytes(word.try_into().unwrap()));
        }
    }
    sum == u16::from_le_bytes(record[6..8].try_into().unwrap())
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
            matches!(watch.update(&mut TestRam(&ram), true, false), [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                         if team.bytes.len() == 236 && team.bytes[0] == 42)
        );
        assert_eq!(watch.update(&mut TestRam(&ram), true, false), [None, None]);
        ram[start] = 43;
        assert!(
            matches!(watch.update(&mut TestRam(&ram), true, false), [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                         if team.bytes[0] == 43)
        );
        ram[2984..2988].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            watch.update(&mut TestRam(&ram), true, false),
            [Some(RunnerMsg::NuzlockeTeam(None)), None]
        );
        assert_eq!(watch.update(&mut TestRam(&ram), true, false), [None, None]);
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
            assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        }
        ram[0x2040] = 0;
        // At startup, two samples with the same PID but different maps are not enough.
        assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        ram[0x2042..0x2044].copy_from_slice(&63u16.to_le_bytes());
        assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        ram[0x2042..0x2044].copy_from_slice(&33u16.to_le_bytes());
        assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        assert!(matches!(
            watch.update(&mut TestRam(&ram), false, true),
            [None, Some(RunnerMsg::NuzlockeEncounter(Some(encounter)))]
                if encounter.map == 33 && encounter.opponent[0] == 1
        ));
        // After a KO the map already shows the respawn town while the same
        // battle lingers: same PID must not record a ghost encounter.
        ram[0x2042..0x2044].copy_from_slice(&63u16.to_le_bytes());
        for _ in 0..2 {
            assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        }
        ram[0x2804] = 3;
        assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        ram[0x2804] = 0;
        assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        ram[0x30..0x32].fill(0);
        assert_eq!(read_party(&ram, layout).unwrap().bytes[0], 42);
        assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        assert_eq!(
            watch.update(&mut TestRam(&ram), false, true),
            [None, Some(RunnerMsg::NuzlockeEncounter(None))]
        );
        // A real battle end is still followed by a new encounter on a new PID.
        ram[0x30..0x32].copy_from_slice(&0x2100u16.to_le_bytes());
        ram[0x2800] = 2;
        assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        assert!(matches!(
            watch.update(&mut TestRam(&ram), false, true),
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
            watch.update(&mut TestRam(&ram), true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                if team.bytes.len() == 236 && team.bytes[..4] == 0x1111_2222u32.to_le_bytes()
        ));
        assert_eq!(watch.update(&mut TestRam(&ram), true, false), [None, None]);
        // In-place decryption (bytes 4..6 set) keeps the found position.
        ram[0x1008 + 4] = 9;
        assert!(matches!(
            watch.update(&mut TestRam(&ram), true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None] if team.bytes[4] == 9
        ));
        // A detected team never reports an encounter.
        assert_eq!(watch.update(&mut TestRam(&ram), false, true), [None, None]);
        // Once the position turns invalid, the search runs again.
        ram[0x1008..0x100c].fill(0);
        plant_team(&mut ram, 0x8000, &[0x3333_4444], GEN4_RECORD_SIZE);
        assert!(matches!(
            watch.update(&mut TestRam(&ram), true, false),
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
            watch.update(&mut TestRam(&ram), true, false),
            [Some(RunnerMsg::NuzlockeTeam(Some(team))), None]
                if team.bytes[..4] == 0xBBBB_0002u32.to_le_bytes()
        ));
        // The first Pokémon arrives in the live party, lower than the copy.
        plant_team(&mut ram, 0x1000, &[0xAAAA_0001], GEN4_RECORD_SIZE);
        assert!(matches!(
            watch.update(&mut TestRam(&ram), true, false),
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
        let empty = NuzlockeLayouts::default();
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
        let mut games = NuzlockeLayouts::default();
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
        let mut families = NuzlockeLayouts::default();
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
            watch.update(&mut TestRam(&ram), true, false),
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
        let [team, encounter] = watch.update(&mut TestRam(&ram), true, false);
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
        let [team, _] = watch.update(&mut TestRam(&ram), true, false);
        let Some(RunnerMsg::NuzlockeTeam(Some(team))) = team else {
            panic!("expected a team packet")
        };
        assert_eq!(record_hp(&team.bytes), (0, 19));
        // Out of battle, the overworld team is sent unchanged.
        plant_gen5_battle(&mut ram, 0xF841, &table, 0x3000, pid, 0, 19);
        let [team, _] = watch.update(&mut TestRam(&ram), true, false);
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

    /// A flat DS RAM view for the watch.
    struct TestRam<'a>(&'a [u8]);

    impl WatchMemory for TestRam<'_> {
        fn ram(&mut self) -> Option<&[u8]> {
            Some(self.0)
        }
        fn read_virtual(&mut self, address: u32, out: &mut [u8]) -> bool {
            let start = address as usize;
            let Some(end) = start.checked_add(out.len()) else {
                return false;
            };
            let Some(bytes) = self.0.get(start..end) else {
                return false;
            };
            out.copy_from_slice(bytes);
            true
        }
        fn title_id(&mut self) -> u64 {
            0
        }
    }

    /// A fake 3DS core: a title id and sparse virtual memory served by address ranges.
    struct Test3ds {
        title: u64,
        regions: Vec<(u32, Vec<u8>)>,
    }

    impl Test3ds {
        fn new(title: u64) -> Self {
            Self {
                title,
                regions: Vec::new(),
            }
        }

        fn plant(&mut self, address: u32, bytes: &[u8]) {
            if let Some((_, existing)) = self.regions.iter_mut().find(|(a, _)| *a == address) {
                *existing = bytes.to_vec();
            } else {
                self.regions.push((address, bytes.to_vec()));
            }
        }
    }

    impl WatchMemory for Test3ds {
        fn ram(&mut self) -> Option<&[u8]> {
            None
        }
        fn read_virtual(&mut self, address: u32, out: &mut [u8]) -> bool {
            for (start, data) in &self.regions {
                if address >= *start {
                    let offset = (address - start) as usize;
                    if offset + out.len() <= data.len() {
                        out.copy_from_slice(&data[offset..offset + out.len()]);
                        return true;
                    }
                }
            }
            false
        }
        fn title_id(&mut self) -> u64 {
            self.title
        }
    }

    /// A real Gen 7 record captured from Pokémon Lune's RAM: Flamiaou, level 5, 20/20 HP,
    /// checksum valid (decoded by the Atelier's gen6.pokemon.Pokemon6).
    fn flamiauou_record() -> Vec<u8> {
        let box_hex = "0021d1b50000436e5fa8732ce8909ec936730d29e1dffa80c0b235a28c90fd601262adbe60dcaf1ccca8ee0cd5ca3ddb200f105f190146734ff000b8b1e1c9c937be548251c21f0030ea2f1e4f09c5561987a404a99871e0adf87c0625cbfa721a4435b37ed34874d3d54e2c54683c69a5d0c1e8633bd18e463a9e2cb9af31e1b797053a9f84df3682d2737b2064934d62720732ac9167f7cd8768664928b9c14bd6a31fbd8004df781626280928fa5cf8563cf053165f332deaeb1a6ccbe94108e3d99d02101852766c33cfa4dee31e238f0baabf3a78b68a70436ebee6b1468ec7ff2c2e40bd09";
        let stats = "19a81f2c8c90f3c94b73782982df8780cdb238a28590fd601262a7be";
        let hex = format!("{box_hex}{stats}");
        (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    /// Plants a party whose first object's data sits at `address`, like the games lay it
    /// out: header at address - 0x8C, objects spaced 484 bytes, each pointing to its box
    /// and its stats.
    fn plant_3ds_party(mem: &mut Test3ds, address: u32, records: &[&[u8]]) {
        let mut header = vec![0u8; PARTY_HEADER_SIZE as usize];
        for (i, record) in records.iter().enumerate() {
            let i = i as u32;
            let object = 0x0800_0000 + i * 0x100;
            let box_at = 0x3000_0000 + i * 0x200;
            header[i as usize * 4..i as usize * 4 + 4].copy_from_slice(&object.to_le_bytes());
            let mut object_header = vec![0u8; 12];
            object_header[4..8].copy_from_slice(&box_at.to_le_bytes());
            object_header[8..12].copy_from_slice(&(box_at + PARTY_STATS_OFFSET).to_le_bytes());
            mem.plant(object, &object_header);
            mem.plant(box_at, &record[..PK67_BLOCK]);
            mem.plant(box_at + PARTY_STATS_OFFSET, &record[PK67_BLOCK..]);
        }
        header[0x18] = records.len() as u8;
        header[0x50..0x54].copy_from_slice(&address.to_le_bytes());
        mem.plant(address - PARTY_HEADER_SIZE, &header);
    }

    fn layouts_3ds(teams: &[(&str, u8, &[u32])]) -> NuzlockeLayouts {
        let mut layouts = NuzlockeLayouts::default();
        for (code, gen, equipes) in teams {
            layouts.games_3ds.insert(
                (*code).to_string(),
                NuzlockeLayout3ds {
                    game: "Soleil/Lune".into(),
                    gen: *gen,
                    teams: equipes.to_vec(),
                    verifie: false,
                },
            );
        }
        layouts
    }

    #[test]
    fn the_captured_gen7_record_passes_the_checksum() {
        let record = flamiauou_record();
        assert!(valid_pk67(&record[..PK67_BLOCK]));
        let mut corrupted = record.clone();
        corrupted[100] ^= 0x40;
        assert!(!valid_pk67(&corrupted[..PK67_BLOCK]));
        assert!(!valid_pk67(&[0u8; PK67_BLOCK]));
    }

    #[test]
    fn reads_a_3ds_team_and_posts_only_changes() {
        let address = 0x3419_5E10;
        let record = flamiauou_record();
        let mut mem = Test3ds::new(0x0004_0000_0017_5E00);
        plant_3ds_party(&mut mem, address, &[&record]);
        let mut watch =
            Watch::new_3ds(layouts_3ds(&[("0004000000175E00", 7, &[address])])).unwrap();
        assert!(watch.is_3ds());
        let [team, encounter] = watch.update(&mut mem, true, false);
        assert_eq!(encounter, None);
        assert!(
            matches!(team, Some(RunnerMsg::NuzlockeTeam(Some(team))) if team.code == "0004000000175E00" && team.bytes == record)
        );
        // Same read again: no new message.
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
        // A doubt (record no longer checksums) sends nothing at all.
        let mut broken = record.clone();
        broken[100] ^= 0x40;
        plant_3ds_party(&mut mem, address, &[&broken]);
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
        // Back to the same valid team: still no message, the bytes did not change.
        plant_3ds_party(&mut mem, address, &[&record]);
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
        // A changed team (stats differ, checksum still valid) is posted again.
        let mut changed = record.clone();
        changed[PK67_BLOCK] ^= 1;
        plant_3ds_party(&mut mem, address, &[&changed]);
        let [team, _] = watch.update(&mut mem, true, false);
        assert!(matches!(team, Some(RunnerMsg::NuzlockeTeam(Some(team))) if team.bytes == changed));
    }

    #[test]
    fn tries_the_candidate_addresses_and_keeps_the_one_that_works() {
        let good = 0x3419_5E10;
        let record = flamiauou_record();
        let mut mem = Test3ds::new(0x0004_0000_0017_5E00);
        // The first candidate points at nothing; the second holds the party.
        plant_3ds_party(&mut mem, good, &[&record]);
        let mut watch = Watch::new_3ds(layouts_3ds(&[(
            "0004000000175E00",
            7,
            &[0x0800_1234, good],
        )]))
        .unwrap();
        let [team, _] = watch.update(&mut mem, true, false);
        assert!(matches!(team, Some(RunnerMsg::NuzlockeTeam(Some(team))) if team.bytes == record));
        // Once the working address stops validating, the other candidates are tried again.
        let mut broken = record.clone();
        broken[100] ^= 0x40;
        plant_3ds_party(&mut mem, good, &[&broken]);
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
    }

    #[test]
    fn a_3ds_doubt_sends_nothing() {
        let address = 0x3419_5E10;
        let record = flamiauou_record();
        let layouts = layouts_3ds(&[("0004000000175E00", 7, &[address])]);
        // Unknown title.
        let mut mem = Test3ds::new(0x0004_0000_0000_0000);
        plant_3ds_party(&mut mem, address, &[&record]);
        let mut watch = Watch::new_3ds(layouts.clone()).unwrap();
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
        // No title loaded.
        let mut mem = Test3ds::new(0);
        let mut watch = Watch::new_3ds(layouts.clone()).unwrap();
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
        // Member count out of range.
        let mut mem = Test3ds::new(0x0004_0000_0017_5E00);
        plant_3ds_party(&mut mem, address, &[&record]);
        mem.plant(address - PARTY_HEADER_SIZE, &{
            let mut header = vec![0u8; PARTY_HEADER_SIZE as usize];
            header[0x18] = 7;
            header[0x50..0x54].copy_from_slice(&address.to_le_bytes());
            header
        });
        let mut watch = Watch::new_3ds(layouts.clone()).unwrap();
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
        // Header's own address field wrong.
        let mut mem = Test3ds::new(0x0004_0000_0017_5E00);
        plant_3ds_party(&mut mem, address, &[&record]);
        mem.plant(address - PARTY_HEADER_SIZE, &{
            let mut header = vec![0u8; PARTY_HEADER_SIZE as usize];
            header[0x18] = 1;
            header[0x50..0x54].copy_from_slice(&0x3419_5E11u32.to_le_bytes());
            header
        });
        let mut watch = Watch::new_3ds(layouts.clone()).unwrap();
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
        // Slot pointer outside every heap.
        let mut mem = Test3ds::new(0x0004_0000_0017_5E00);
        plant_3ds_party(&mut mem, address, &[&record]);
        mem.plant(address - PARTY_HEADER_SIZE, &{
            let mut header = vec![0u8; PARTY_HEADER_SIZE as usize];
            header[0..4].copy_from_slice(&0x2000_0000u32.to_le_bytes());
            header[0x18] = 1;
            header[0x50..0x54].copy_from_slice(&address.to_le_bytes());
            header
        });
        let mut watch = Watch::new_3ds(layouts).unwrap();
        assert_eq!(watch.update(&mut mem, true, false), [None, None]);
        // Without a due read, nothing is even attempted.
        let mut mem = Test3ds::new(0x0004_0000_0017_5E00);
        plant_3ds_party(&mut mem, address, &[&record]);
        let mut watch =
            Watch::new_3ds(layouts_3ds(&[("0004000000175E00", 7, &[address])])).unwrap();
        assert_eq!(watch.update(&mut mem, false, false), [None, None]);
        // No jeux_3ds table: no watch at all.
        assert!(Watch::new_3ds(NuzlockeLayouts::default()).is_none());
    }
}
