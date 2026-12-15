use super::Controller;
use crate::play::RunningGame;
use crate::romm::client::{Client, Error};
use crate::{GameWindow, NuzlockeEncounterRow, NuzlockeMember};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::future::join_all;
use romp_proto::msg::{NuzlockeEncounter, NuzlockeLayouts, NuzlockeTeam};
use serde::Deserialize;
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel, Weak};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use tokio::sync::watch;
use tr::tr;

/// How long an in-game Soul Link notice stays on screen.
const NOTICE_FOR: Duration = Duration::from_secs(5);
/// How often the Soul Link route is polled while a DS game runs.
const SOUL_LINK_EVERY: Duration = Duration::from_secs(10);
/// A panel answer from the Atelier is fresh for this many seconds; past it, the tracking
/// is interrupted.
const FRESH_FOR: i64 = 15;

const SPRITES_URL: &str =
    "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/versions";
/// Sprite par défaut de PokeAPI : un niveau au-dessus de `versions` (SPRITES_URL).
const SPRITES_DEFAULT_URL: &str =
    "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon";

#[derive(Deserialize)]
struct Panel {
    sprites: String,
    equipe: Vec<Pokemon>,
    rencontre: Option<Encounter>,
    plafond: Option<LevelCap>,
    #[serde(default)]
    direct: bool,
    /// Absent means the Atelier did not say; `false` marks an unverified team.
    #[serde(default)]
    verifie: Option<bool>,
    /// Absent on an older server, where the run is then considered started.
    #[serde(default = "started_by_default")]
    demarre: bool,
    /// True when the team comes from a ROM hack: a plain team follow-up, without the
    /// Nuzlocke mode (no level cap, no encounter). Absent or false for a normal game.
    #[serde(default)]
    suivi_seul: bool,
}

#[derive(Deserialize)]
struct LevelCap {
    champion: String,
    niveau: i32,
}

fn exceeds_cap(level: Option<i32>, cap: Option<i32>) -> bool {
    level.zip(cap).is_some_and(|(level, cap)| level > cap)
}

fn cap_text(cap: &LevelCap) -> String {
    tr!(
        "Level cap: Lv. {level} ({boss})",
        level = cap.niveau,
        boss = cap.champion
    )
}

#[derive(Deserialize)]
struct Encounter {
    espece: String,
    niveau: Option<i32>,
    zone: Option<String>,
    autorisee: Option<bool>,
    raison: String,
    /// Set by the Atelier for a horde (3DS): every member of the horde, first first.
    /// Only its length matters here, the first member is already `espece`/`niveau`.
    #[serde(default)]
    horde: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Pokemon {
    national: u16,
    #[serde(default)]
    pid: u32,
    nom: String,
    surnom: String,
    niveau: Option<i32>,
    talent: Option<String>,
    /// Where the Pokemon was met (route, area); absent until the Atelier provides it.
    #[serde(default)]
    zone_rencontre: Option<String>,
    pv: Option<i32>,
    pv_max: Option<i32>,
    mort: bool,
    /// Posé par l'Atelier quand le sprite doit être l'image par défaut de PokeAPI
    /// du numéro `national`, au lieu du dossier de jeu du panneau. Absent = false.
    #[serde(default)]
    sprite_defaut: bool,
}

/// The Soul Link route's answer: whether the run started, and which of my living Pokemon
/// must be removed because their partner fainted on another member's side.
#[derive(Deserialize)]
struct SoulLink {
    #[serde(default = "started_by_default")]
    demarre: bool,
    #[serde(default)]
    a_retirer: Vec<SoulLinkEntry>,
}

#[derive(Deserialize)]
struct Started {
    demarre: bool,
}

/// One removal to notify: my Pokemon `surnom`, whose Soul Link partner `partenaire_surnom`
/// of player `partenaire` fainted in `zone`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct SoulLinkEntry {
    pid: u32,
    surnom: String,
    #[serde(default)]
    zone: String,
    partenaire: String,
    #[serde(default)]
    partenaire_surnom: String,
}

fn started_by_default() -> bool {
    true
}

/// The part of the Soul Link state the team panel also needs.
#[derive(Clone, Default)]
struct SoulLinkShared {
    demarre: bool,
    pids: HashSet<u32>,
}

/// Remembers the removals already notified, keyed by (pid, partner). The first answer after
/// launch only marks them: it never notifies, so reopening a run mid-way stays quiet.
#[derive(Default)]
struct SoulLinkTracker {
    marked: bool,
    seen: HashSet<(u32, String)>,
}

impl SoulLinkTracker {
    /// The entries not seen before, in the order the server listed them.
    fn update(&mut self, entries: &[SoulLinkEntry]) -> Vec<SoulLinkEntry> {
        if !self.marked {
            self.marked = true;
            self.seen.extend(
                entries
                    .iter()
                    .map(|entry| (entry.pid, entry.partenaire.clone())),
            );
            return Vec::new();
        }
        entries
            .iter()
            .filter(|entry| self.seen.insert((entry.pid, entry.partenaire.clone())))
            .cloned()
            .collect()
    }
}

/// The panel's tracking state, from the last answer the Atelier gave and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrackState {
    /// A live answer read from the RAM, received at this time.
    Direct(i64),
    /// The panel was built from the save file.
    FromSave,
    /// No valid answer since this time, while a game is tracked.
    Interrupted(i64),
}

/// Which state the panel is in. `last_ok` is when the Atelier last answered validly,
/// `failing` that the last send failed, `started_at` when the tracked game began.
fn track_state(
    now: i64,
    started_at: i64,
    direct: bool,
    last_ok: Option<i64>,
    failing: bool,
    running: bool,
) -> Option<TrackState> {
    if !running {
        return None;
    }
    match last_ok {
        Some(at) if !failing && now - at < FRESH_FOR => Some(if direct {
            TrackState::Direct(at)
        } else {
            TrackState::FromSave
        }),
        Some(at) => Some(TrackState::Interrupted(at)),
        // No answer yet: interrupted once the first FRESH_FOR seconds pass without one.
        None if failing || now - started_at >= FRESH_FOR => {
            Some(TrackState::Interrupted(started_at))
        }
        None => None,
    }
}

/// Local HH:MM of a moment, from the computer's clock offset at that time.
fn clock(at_secs: i64) -> String {
    let tod = (at_secs + crate::sync::local_offset(at_secs)).rem_euclid(86_400);
    format!("{:02}:{:02}", tod / 3_600, tod % 3_600 / 60)
}

/// The panel's status line for a state, with the hour of the moment it names.
fn track_text(state: TrackState) -> String {
    match state {
        TrackState::Direct(at) => tr!("Live · {time}", time = clock(at)),
        TrackState::FromSave => tr!("From the last save"),
        TrackState::Interrupted(since) => {
            tr!("Tracking interrupted since {time}", time = clock(since))
        }
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Remembers the last send to the Atelier for the diagnostic block.
fn record_send(ok: bool) {
    super::with_controller(|c| c.nuzlocke_last_send.set(Some((now_secs(), ok))));
}

#[derive(Default)]
struct SpriteCache {
    folder: String,
    /// Clé (sprite par défaut PokeAPI, national) : la clé distingue les deux
    /// sources pour ne pas mélanger l'image par défaut et celle du dossier de jeu.
    images: HashMap<(bool, u16), Option<SharedPixelBuffer<Rgba8Pixel>>>,
}

/// URL du sprite d'un membre : image par défaut de PokeAPI quand l'Atelier a posé
/// `sprite_defaut`, sinon le dossier de jeu du panneau. National 0 ou dossier de jeu
/// invalide (hors sprite par défaut) : None, donc image de remplacement.
fn sprite_url(folder: &str, defaut: bool, national: u16) -> Option<String> {
    if national == 0 {
        return None;
    }
    if defaut {
        Some(format!("{SPRITES_DEFAULT_URL}/{national}.png"))
    } else if valid_folder(folder) {
        Some(format!("{SPRITES_URL}/{folder}/{national}.png"))
    } else {
        None
    }
}

impl SpriteCache {
    async fn load(&mut self, http: &reqwest::Client, folder: &str, team: &[Pokemon]) {
        if self.folder != folder {
            self.folder = folder.to_owned();
            self.images.clear();
        }
        let mut missing: Vec<_> = team
            .iter()
            .map(|pokemon| (pokemon.sprite_defaut, pokemon.national))
            .filter(|key| key.1 != 0 && !self.images.contains_key(key))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        let images = join_all(missing.into_iter().filter_map(|(defaut, id)| {
            sprite_url(folder, defaut, id)
                .map(|url| async move { ((defaut, id), sprite(http, url).await) })
        }))
        .await;
        self.images.extend(images);
    }
}

impl Controller {
    /// `single` is true for a single-screen console (GB, GBC, GBA): the team panel then
    /// sits beside the game image instead of in a free corner of it.
    pub(super) fn watch_nuzlocke(&self, rom_id: i64, running: &RunningGame, single: bool) {
        if self.offline.get() {
            return;
        }
        let Some(client) = self.client.borrow().clone().filter(|c| c.token().is_some()) else {
            return;
        };
        let (layouts_tx, layouts) = mpsc::channel();
        let (team_tx, mut teams) = watch::channel(None);
        let (encounter_tx, mut encounters) = tokio::sync::mpsc::unbounded_channel();
        // Dies with the game's team sender, so the Soul Link poll stops when the game closes.
        let mut alive = team_tx.subscribe();
        let Some(window) = running.watch_nuzlocke(layouts, team_tx, encounter_tx) else {
            return;
        };
        let (soul_tx, soul) = watch::channel(SoulLinkShared::default());
        let (notices_tx, mut notices) = tokio::sync::mpsc::unbounded_channel();
        // Soul Link: one poll every 10 s in a single loop, so requests never stack; any
        // error, a 404 or an older server just stays silent.
        let soul_client = client.clone();
        let soul_window = window.clone();
        let soul_state = soul_tx.clone();
        self.shared.rt.spawn(async move {
            let mut tracker = SoulLinkTracker::default();
            let mut every = tokio::time::interval(SOUL_LINK_EVERY);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let path = format!("/echanges/api/nuzlocke/{rom_id}/soul-link");
            loop {
                tokio::select! {
                    _ = every.tick() => {}
                    changed = alive.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        continue;
                    }
                }
                let request = soul_client
                    .request(reqwest::Method::GET, &path)
                    .timeout(Duration::from_secs(8));
                let link = match soul_client.send(request).await {
                    Ok(response) => match response.json::<SoulLink>().await {
                        Ok(link) => link,
                        Err(_) => continue,
                    },
                    // An older server has no such route: stop asking, silently.
                    Err(Error::Status(404)) => break,
                    Err(_) => continue,
                };
                let pids = link.a_retirer.iter().map(|entry| entry.pid).collect();
                let _ = soul_state.send(SoulLinkShared {
                    demarre: link.demarre,
                    pids,
                });
                let demarre = link.demarre;
                let _ = soul_window.upgrade_in_event_loop(move |window| {
                    window.set_nuzlocke_demarre(demarre);
                });
                for entry in tracker.update(&link.a_retirer) {
                    let _ = notices_tx.send(entry);
                }
            }
        });
        // Each new removal is shown in turn, a few seconds each, in its own notice on the
        // screen so an achievement popup in progress is never overwritten.
        let notice_window = window.clone();
        self.shared.rt.spawn(async move {
            while let Some(entry) = notices.recv().await {
                let partner = if entry.partenaire_surnom.is_empty() {
                    entry.partenaire.clone()
                } else {
                    entry.partenaire_surnom.clone()
                };
                let text = tr!(
                    "{partner} of {player} died: {pokemon} must be removed",
                    partner = partner,
                    player = entry.partenaire,
                    pokemon = entry.surnom
                );
                let _ = notice_window.upgrade_in_event_loop(move |window| {
                    window.set_nuzlocke_notice(text.into());
                });
                tokio::time::sleep(NOTICE_FOR).await;
                let _ = notice_window
                    .upgrade_in_event_loop(|window| window.set_nuzlocke_notice("".into()));
            }
        });
        // The panel's start button posts here.
        let start_client = client.clone();
        let start_window = window.clone();
        let start_soul = soul_tx.clone();
        let start_state = soul_tx.subscribe();
        let rt = self.shared.rt.handle().clone();
        if let Some(window) = window.upgrade() {
            window.set_nuzlocke_single(single);
            window.on_start_nuzlocke(move || {
                let path = format!("/echanges/api/nuzlocke/{rom_id}/demarrer");
                let client = start_client.clone();
                let window = start_window.clone();
                let soul = start_soul.clone();
                let mut state = start_state.clone();
                rt.spawn(async move {
                    let request = client
                        .request(reqwest::Method::POST, &path)
                        .timeout(Duration::from_secs(8))
                        .json(&serde_json::json!({}));
                    let Ok(response) = client.send(request).await else {
                        return;
                    };
                    let Ok(started) = response.json::<Started>().await else {
                        return;
                    };
                    if started.demarre {
                        let mut shared = state.borrow_and_update().clone();
                        shared.demarre = true;
                        let _ = soul.send(shared);
                        let _ = window
                            .upgrade_in_event_loop(|window| window.set_nuzlocke_demarre(true));
                    }
                });
            });
        }
        let table_client = client.clone();
        self.shared.rt.spawn(async move {
            if let Ok(table) = table_client
                .get_json::<NuzlockeLayouts>("/echanges/jeux-direct.json", &[])
                .await
            {
                let _ = layouts_tx.send(table);
            }
        });
        let path = format!("/echanges/api/nuzlocke/{rom_id}");
        let from_save = format!("{path}/panneau");
        let direct = format!("{path}/direct");
        let encounter_path = direct.clone();
        let encounter_client = client.clone();
        let encounter_window = window.clone();
        self.shared.rt.spawn(async move {
            // Process confirmed encounters in order even if the player leaves battle before a reply.
            while let Some((revision, encounter)) = encounters.recv().await {
                if let Some(result) =
                    send_encounter(&encounter_client, &encounter_path, encounter).await
                {
                    let _ = encounter_window.upgrade_in_event_loop(move |window| {
                        if window.get_nuzlocke_encounter_revision() != revision {
                            return;
                        }
                        // A horde shows as such; a single wild Pokémon shows its species.
                        let name = if result.horde.len() > 1 {
                            tr!("horde")
                        } else {
                            result.espece.clone()
                        };
                        window.set_nuzlocke_encounter(NuzlockeEncounterRow {
                            name: name.into(),
                            level: result.niveau.unwrap_or(0),
                            zone: result.zone.unwrap_or_default().into(),
                            verdict: match result.autorisee {
                                Some(true) => 1,
                                Some(false) => -1,
                                None => 0,
                            },
                            reason: result.raison.into(),
                        });
                    });
                }
            }
        });
        self.shared.rt.spawn(async move {
            // The public sprite host has its own client, without the RomM player's token.
            let Ok(http) = reqwest::Client::builder()
                .timeout(Duration::from_secs(8))
                .build()
            else {
                return;
            };
            let mut sprites = SpriteCache::default();
            let soul = soul;
            let started_at = now_secs();
            let mut last_ok: Option<i64> = None;
            let mut failing = false;
            let panel: Option<Panel> = client.get_json(&from_save, &[]).await.ok().flatten();
            let from_ram = panel.as_ref().is_some_and(|p| p.direct);
            if panel.is_some() {
                last_ok = Some(now_secs());
            } else {
                failing = true;
            }
            record_send(panel.is_some());
            show_panel(
                &http,
                &window,
                &mut sprites,
                &soul,
                panel,
                track_state(now_secs(), started_at, from_ram, last_ok, failing, true),
            )
            .await;
            while teams.changed().await.is_ok() {
                let team = teams.borrow_and_update().clone();
                let (panel, ok) = match team.as_ref() {
                    Some(team) => match send_team(&client, &direct, team, &teams).await {
                        Some(panel) => (Some(panel), true),
                        None => (None, false),
                    },
                    None => match client.get_json(&from_save, &[]).await.ok().flatten() {
                        Some(panel) => (Some(panel), true),
                        None => (None, false),
                    },
                };
                if ok {
                    last_ok = Some(now_secs());
                    failing = false;
                } else {
                    failing = true;
                }
                record_send(ok);
                // A rejected RAM sample can return the older save in the middle of a battle.
                if team.is_some() && panel.as_ref().is_some_and(|panel| !panel.direct) {
                    continue;
                }
                let from_ram = panel.as_ref().is_some_and(|p| p.direct);
                show_panel(
                    &http,
                    &window,
                    &mut sprites,
                    &soul,
                    panel,
                    track_state(now_secs(), started_at, from_ram, last_ok, failing, true),
                )
                .await;
            }
        });
    }
}

fn team_body(team: &NuzlockeTeam) -> serde_json::Value {
    let mut body = serde_json::json!({ "code": team.code, "equipe": STANDARD.encode(&team.bytes) });
    // Uniquement pour une ROM hack : le champ reste absent pour un jeu reconnu,
    // donc un ancien Atelier qui ne le connaît pas continue de marcher.
    if team.hack {
        body["hack"] = serde_json::json!(true);
    }
    // idem pour les espèces lues dans la ROM : absent quand le vecteur est vide.
    if !team.especes.is_empty() {
        body["especes"] = serde_json::json!(team.especes);
    }
    body
}

async fn send_encounter(
    client: &Client,
    path: &str,
    encounter: NuzlockeEncounter,
) -> Option<Encounter> {
    let mut body = team_body(&encounter.team);
    // GBA/DS: one opponent's record (PK3/PK4/PK5) with both maps. 3DS: the wild opponents as
    // {national, niveau} (all of a horde, or the single first one of a SOS battle) with
    // the zone as the map.
    body["combat"] = if let Some(adversaires) = &encounter.adversaires {
        serde_json::json!({
            "adversaires": adversaires.iter().map(|a| serde_json::json!({
                "national": a.national,
                "niveau": a.niveau,
            })).collect::<Vec<_>>(),
            "carte": encounter.map,
        })
    } else {
        serde_json::json!({
            "adversaire": STANDARD.encode(encounter.opponent),
            "carte": encounter.map,
            "carte_parent": encounter.parent_map,
        })
    };
    for attempt in 0..3 {
        let request = client
            .request(reqwest::Method::POST, path)
            .timeout(Duration::from_secs(8))
            .json(&body);
        match client.send(request).await {
            Ok(response) => {
                return response
                    .json::<Option<Panel>>()
                    .await
                    .ok()
                    .flatten()?
                    .rencontre
            }
            Err(Error::Unreachable | Error::Status(429 | 500..=599)) if attempt < 2 => {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Err(_) => return None,
        }
    }
    None
}

async fn send_team(
    client: &Client,
    path: &str,
    team: &NuzlockeTeam,
    teams: &watch::Receiver<Option<NuzlockeTeam>>,
) -> Option<Panel> {
    let body = team_body(team);
    loop {
        let request = client.request(reqwest::Method::POST, path).json(&body);
        match client.send(request).await {
            Ok(response) => {
                let panel: Option<Panel> = response.json().await.ok().flatten();
                tracing::info!(
                    reponse = panel.is_some(),
                    "équipe Nuzlocke envoyée à l'Atelier"
                );
                return panel;
            }
            Err(Error::Unreachable | Error::Status(429 | 500..=599)) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                // Retry the current team only while the game is open and there is no newer read.
                if !matches!(teams.has_changed(), Ok(false)) {
                    return None;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "l'Atelier a refusé l'équipe Nuzlocke");
                return None;
            }
        }
    }
}

async fn show_panel(
    http: &reqwest::Client,
    window: &Weak<GameWindow>,
    sprites: &mut SpriteCache,
    soul: &watch::Receiver<SoulLinkShared>,
    panel: Option<Panel>,
    track: Option<TrackState>,
) {
    let soul = soul.borrow().clone();
    let (status, status_kind) = match track {
        Some(state) => {
            let kind = match state {
                TrackState::Direct(_) => 1,
                TrackState::FromSave => 2,
                TrackState::Interrupted(_) => 3,
            };
            (track_text(state), kind)
        }
        None => (String::new(), 0),
    };
    let unverified = panel.as_ref().is_some_and(|p| p.verifie == Some(false));
    let demarre = panel.as_ref().is_some_and(|p| p.demarre) || soul.demarre;
    // ROM hack : suivi d'équipe seul, sans mode Nuzlocke.
    let suivi_seul = panel.as_ref().is_some_and(|p| p.suivi_seul);
    let cap = panel.as_ref().and_then(|p| p.plafond.as_ref());
    let cap_level = cap.map(|cap| cap.niveau);
    let cap_label = cap.map(cap_text).unwrap_or_default();
    let team = if let Some(mut panel) = panel {
        panel.equipe.truncate(6);
        sprites.load(http, &panel.sprites, &panel.equipe).await;
        Some(
            panel
                .equipe
                .into_iter()
                .map(|pokemon| {
                    let image = sprites
                        .images
                        .get(&(pokemon.sprite_defaut, pokemon.national))
                        .cloned()
                        .flatten();
                    (pokemon, image)
                })
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    let _ = window.upgrade_in_event_loop(move |window| {
        if let Some(team) = team {
            let members: Vec<_> = team
                .into_iter()
                .map(|(pokemon, image)| NuzlockeMember {
                    sprite: image.map(Image::from_rgba8).unwrap_or_default(),
                    name: if pokemon.surnom.is_empty() {
                        pokemon.nom
                    } else {
                        pokemon.surnom
                    }
                    .into(),
                    level: pokemon.niveau.unwrap_or(0),
                    over_level_cap: exceeds_cap(pokemon.niveau, cap_level),
                    ability: pokemon.talent.unwrap_or_default().into(),
                    // En suivi seul, aucune zone de rencontre n'est affichée.
                    zone: if suivi_seul {
                        String::new()
                    } else {
                        pokemon.zone_rencontre.unwrap_or_default()
                    }
                    .into(),
                    hp: pokemon.pv.unwrap_or(-1),
                    hp_max: pokemon.pv_max.unwrap_or(0),
                    knocked_out: pokemon.mort,
                    to_remove: soul.pids.contains(&pokemon.pid),
                })
                .collect();
            window.set_nuzlocke_cap(cap_label.into());
            window.set_nuzlocke_team(ModelRc::from(Rc::new(VecModel::from(members))));
        }
        window.set_nuzlocke_status(status.into());
        window.set_nuzlocke_status_kind(status_kind);
        window.set_nuzlocke_unverified(unverified);
        window.set_nuzlocke_demarre(demarre);
        window.set_nuzlocke_suivi_seul(suivi_seul);
    });
}

fn valid_folder(folder: &str) -> bool {
    let Some((generation, game)) = folder.split_once('/') else {
        return false;
    };
    [generation, game]
        .into_iter()
        .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_lowercase() || c == b'-'))
}

async fn sprite(http: &reqwest::Client, url: String) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let response = http.get(url).send().await.ok()?.error_for_status().ok()?;
    let bytes = response.bytes().await.ok()?;
    let rgba = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_level_above_the_cap_is_flagged() {
        assert!(exceeds_cap(Some(16), Some(15)));
        assert!(!exceeds_cap(Some(15), Some(15)));
        assert!(!exceeds_cap(Some(14), Some(15)));
        assert!(!exceeds_cap(None, Some(15)));
        assert!(!exceeds_cap(Some(16), None));
    }

    #[test]
    fn the_optional_cap_from_the_atelier_formats_as_a_label() {
        let mut data = serde_json::json!({"sprites": "generation-iii/emerald", "equipe": []});
        let panel: Panel = serde_json::from_value(data.clone()).unwrap();
        assert!(panel.plafond.is_none());
        data["plafond"] = serde_json::json!({"niveau": 15, "champion": "Roxanne"});
        let panel: Panel = serde_json::from_value(data).unwrap();
        assert_eq!(
            cap_text(&panel.plafond.unwrap()),
            "Level cap: Lv. 15 (Roxanne)"
        );
    }

    #[test]
    fn suivi_seul_defaults_to_false_and_reads_true() {
        // Champ absent (jeu normal ou ancien Atelier) : false.
        let data = serde_json::json!({"sprites": "generation-iii/emerald", "equipe": []});
        let panel: Panel = serde_json::from_value(data.clone()).unwrap();
        assert!(!panel.suivi_seul);
        let mut data = data;
        data["suivi_seul"] = serde_json::json!(true);
        let panel: Panel = serde_json::from_value(data).unwrap();
        assert!(panel.suivi_seul);
    }

    #[test]
    fn team_body_sends_hack_only_for_a_rom_hack() {
        let team = NuzlockeTeam {
            code: "BPEE".into(),
            bytes: vec![1, 2, 3],
            hack: false,
            especes: Vec::new(),
        };
        let body = team_body(&team);
        assert!(body.get("hack").is_none());
        assert_eq!(body["code"], "BPEE");
        let team = NuzlockeTeam { hack: true, ..team };
        let body = team_body(&team);
        assert_eq!(body["hack"], serde_json::json!(true));
    }

    #[test]
    fn team_body_sends_especes_only_when_not_empty() {
        use romp_proto::msg::EspeceRom;
        let team = NuzlockeTeam {
            code: "BPRE".into(),
            bytes: vec![0; 100],
            hack: false,
            especes: Vec::new(),
        };
        // Vecteur vide : le champ reste absent, un ancien Atelier marche encore.
        assert!(team_body(&team).get("especes").is_none());
        let team = NuzlockeTeam {
            especes: vec![
                EspeceRom {
                    national: 246,
                    nom: "Embrylex".into(),
                },
                EspeceRom {
                    national: 0,
                    nom: String::new(),
                },
            ],
            ..team
        };
        let body = team_body(&team);
        assert_eq!(
            body["especes"],
            serde_json::json!([
                {"national": 246, "nom": "Embrylex"},
                {"national": 0, "nom": ""}
            ])
        );
    }

    #[test]
    fn sprite_defaut_defaults_to_false_and_reads_true() {
        // Champ absent (ancien Atelier) : false, le sprite vient du dossier de jeu.
        let data = serde_json::json!({
            "sprites": "generation-iii/emerald",
            "equipe": [{"national": 246, "nom": "Embrylex", "surnom": "", "mort": false}]
        });
        let panel: Panel = serde_json::from_value(data.clone()).unwrap();
        assert!(!panel.equipe[0].sprite_defaut);
        let mut data = data;
        data["equipe"][0]["sprite_defaut"] = serde_json::json!(true);
        let panel: Panel = serde_json::from_value(data).unwrap();
        assert!(panel.equipe[0].sprite_defaut);
    }

    #[test]
    fn sprite_url_chooses_between_default_and_game_folder() {
        // Sprite par défaut PokeAPI : un niveau au-dessus de `versions`.
        assert_eq!(
            sprite_url("generation-iii/emerald", true, 246),
            Some(format!("{SPRITES_DEFAULT_URL}/246.png"))
        );
        // Dossier de jeu du panneau.
        assert_eq!(
            sprite_url("generation-iii/emerald", false, 246),
            Some(format!("{SPRITES_URL}/generation-iii/emerald/246.png"))
        );
        // National 0 : pas de sprite, quelle que soit la source.
        assert_eq!(sprite_url("generation-iii/emerald", true, 0), None);
        assert_eq!(sprite_url("generation-iii/emerald", false, 0), None);
        // Dossier invalide : pas de sprite de jeu, mais le sprite par défaut suffit.
        assert_eq!(sprite_url("", false, 246), None);
        assert_eq!(
            sprite_url("", true, 246),
            Some(format!("{SPRITES_DEFAULT_URL}/246.png"))
        );
    }

    fn entry(pid: u32, partenaire: &str) -> SoulLinkEntry {
        SoulLinkEntry {
            pid,
            surnom: format!("P{pid}"),
            zone: String::new(),
            partenaire: partenaire.to_owned(),
            partenaire_surnom: String::new(),
        }
    }

    #[test]
    fn the_first_answer_only_marks() {
        let mut tracker = SoulLinkTracker::default();
        let entries = vec![entry(1, "Lucas"), entry(2, "Lucas")];
        assert!(tracker.update(&entries).is_empty());
        // The same entries again stay silent.
        assert!(tracker.update(&entries).is_empty());
    }

    #[test]
    fn new_entries_are_reported_once_in_order() {
        let mut tracker = SoulLinkTracker::default();
        tracker.update(&[entry(1, "Lucas")]);
        let fresh = tracker.update(&[entry(1, "Lucas"), entry(3, "Lucas"), entry(2, "Lea")]);
        assert_eq!(fresh, vec![entry(3, "Lucas"), entry(2, "Lea")]);
        assert!(tracker
            .update(&[entry(3, "Lucas"), entry(2, "Lea")])
            .is_empty());
    }

    #[test]
    fn the_same_pid_with_another_partner_is_a_new_notice() {
        let mut tracker = SoulLinkTracker::default();
        tracker.update(&[entry(1, "Lucas")]);
        assert_eq!(tracker.update(&[entry(1, "Lea")]), vec![entry(1, "Lea")]);
    }

    #[test]
    fn a_fresh_live_answer_is_direct() {
        assert_eq!(
            track_state(1_000, 900, true, Some(990), false, true),
            Some(TrackState::Direct(990))
        );
        // Exactly FRESH_FOR seconds old is no longer fresh.
        assert_eq!(
            track_state(1_000, 900, true, Some(1_000 - FRESH_FOR), false, true),
            Some(TrackState::Interrupted(1_000 - FRESH_FOR))
        );
    }

    #[test]
    fn a_fresh_answer_from_the_save_is_the_last_save() {
        assert_eq!(
            track_state(1_000, 900, false, Some(995), false, true),
            Some(TrackState::FromSave)
        );
    }

    #[test]
    fn a_stale_or_failed_answer_interrupts_the_tracking_since_the_last_one() {
        assert_eq!(
            track_state(1_000, 900, true, Some(980), false, true),
            Some(TrackState::Interrupted(980))
        );
        // A send that just failed interrupts right away, since the last valid answer.
        assert_eq!(
            track_state(1_000, 900, true, Some(999), true, true),
            Some(TrackState::Interrupted(999))
        );
    }

    #[test]
    fn without_any_answer_yet_it_interrupts_only_after_fifteen_seconds() {
        assert_eq!(track_state(1_000, 990, false, None, false, true), None);
        assert_eq!(
            track_state(1_000, 985, false, None, false, true),
            Some(TrackState::Interrupted(985))
        );
        assert_eq!(
            track_state(1_000, 990, false, None, true, true),
            Some(TrackState::Interrupted(990))
        );
    }

    #[test]
    fn no_game_tracked_means_no_state() {
        assert_eq!(track_state(1_000, 900, true, Some(999), false, false), None);
        assert_eq!(track_state(1_000, 900, true, None, true, false), None);
    }

    #[test]
    fn the_clock_reads_hh_mm() {
        let text = clock(0);
        let tod = crate::sync::local_offset(0).rem_euclid(86_400);
        assert_eq!(text, format!("{:02}:{:02}", tod / 3_600, tod % 3_600 / 60));
        assert_eq!(text.len(), 5);
        assert_eq!(&text[2..3], ":");
    }
}
