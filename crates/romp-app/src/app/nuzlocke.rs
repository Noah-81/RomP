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

const SPRITES_URL: &str =
    "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/versions";

#[derive(Deserialize)]
struct Panel {
    sprites: String,
    equipe: Vec<Pokemon>,
    rencontre: Option<Encounter>,
    #[serde(default)]
    direct: bool,
    /// Absent means the Atelier did not say; `false` marks an unverified team.
    #[serde(default)]
    verifie: Option<bool>,
    /// Absent on an older server, where the run is then considered started.
    #[serde(default = "started_by_default")]
    demarre: bool,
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
    pv: Option<i32>,
    pv_max: Option<i32>,
    mort: bool,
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

#[derive(Default)]
struct SpriteCache {
    folder: String,
    images: HashMap<u16, Option<SharedPixelBuffer<Rgba8Pixel>>>,
}

impl SpriteCache {
    async fn load(&mut self, http: &reqwest::Client, folder: &str, team: &[Pokemon]) {
        if self.folder != folder {
            self.folder = folder.to_owned();
            self.images.clear();
        }
        if !valid_folder(folder) {
            return;
        }
        let mut missing: Vec<_> = team
            .iter()
            .map(|pokemon| pokemon.national)
            .filter(|id| !self.images.contains_key(id))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        let images = join_all(missing.into_iter().map(|id| async move {
            (
                id,
                sprite(http, format!("{SPRITES_URL}/{folder}/{id}.png")).await,
            )
        }))
        .await;
        self.images.extend(images);
    }
}

impl Controller {
    pub(super) fn watch_nuzlocke(&self, rom_id: i64, running: &RunningGame) {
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
            let panel = client.get_json(&from_save, &[]).await.ok().flatten();
            show_panel(&http, &window, &mut sprites, &soul, panel).await;
            while teams.changed().await.is_ok() {
                let team = teams.borrow_and_update().clone();
                let panel = match team.as_ref() {
                    Some(team) => send_team(&client, &direct, team, &teams).await,
                    None => client.get_json(&from_save, &[]).await.ok().flatten(),
                };
                // A rejected RAM sample can return the older save in the middle of a battle.
                if team.is_some() && panel.as_ref().is_some_and(|panel| !panel.direct) {
                    continue;
                }
                show_panel(&http, &window, &mut sprites, &soul, panel).await;
            }
        });
    }
}

fn team_body(team: &NuzlockeTeam) -> serde_json::Value {
    serde_json::json!({ "code": team.code, "equipe": STANDARD.encode(&team.bytes) })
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
            Ok(response) => return response.json().await.ok().flatten(),
            Err(Error::Unreachable | Error::Status(429 | 500..=599)) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                // Retry the current team only while the game is open and there is no newer read.
                if !matches!(teams.has_changed(), Ok(false)) {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

async fn show_panel(
    http: &reqwest::Client,
    window: &Weak<GameWindow>,
    sprites: &mut SpriteCache,
    soul: &watch::Receiver<SoulLinkShared>,
    panel: Option<Panel>,
) {
    let soul = soul.borrow().clone();
    let live = panel.as_ref().is_some_and(|p| p.direct);
    let unverified = panel.as_ref().is_some_and(|p| p.verifie == Some(false));
    let demarre = panel.as_ref().is_some_and(|p| p.demarre) || soul.demarre;
    let team = if let Some(mut panel) = panel {
        panel.equipe.truncate(6);
        sprites.load(http, &panel.sprites, &panel.equipe).await;
        Some(
            panel
                .equipe
                .into_iter()
                .map(|pokemon| {
                    let image = sprites.images.get(&pokemon.national).cloned().flatten();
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
                    ability: pokemon.talent.unwrap_or_default().into(),
                    hp: pokemon.pv.unwrap_or(-1),
                    hp_max: pokemon.pv_max.unwrap_or(0),
                    knocked_out: pokemon.mort,
                    to_remove: soul.pids.contains(&pokemon.pid),
                })
                .collect();
            window.set_nuzlocke_team(ModelRc::from(Rc::new(VecModel::from(members))));
        }
        window.set_nuzlocke_live(live);
        window.set_nuzlocke_unverified(unverified);
        window.set_nuzlocke_demarre(demarre);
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
}
