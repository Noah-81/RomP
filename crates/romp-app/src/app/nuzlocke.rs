use super::Controller;
use crate::play::RunningGame;
use crate::romm::client::{Client, Error};
use crate::{GameWindow, NuzlockeEncounterRow, NuzlockeMember};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::future::join_all;
use romp_proto::msg::{NuzlockeEncounter, NuzlockeLayouts, NuzlockeTeam};
use serde::Deserialize;
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel, Weak};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use tokio::sync::watch;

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
}

#[derive(Deserialize)]
struct Encounter {
    espece: String,
    niveau: Option<i32>,
    zone: Option<String>,
    autorisee: Option<bool>,
    raison: String,
}

#[derive(Deserialize)]
struct Pokemon {
    national: u16,
    nom: String,
    surnom: String,
    niveau: Option<i32>,
    talent: Option<String>,
    pv: Option<i32>,
    pv_max: Option<i32>,
    mort: bool,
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
        let Some(window) = running.watch_nuzlocke(layouts, team_tx, encounter_tx) else {
            return;
        };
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
                        window.set_nuzlocke_encounter(NuzlockeEncounterRow {
                            name: result.espece.into(),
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
            let panel = client.get_json(&from_save, &[]).await.ok().flatten();
            show_panel(&http, &window, &mut sprites, panel).await;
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
                show_panel(&http, &window, &mut sprites, panel).await;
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
    body["combat"] = serde_json::json!({
        "adversaire": STANDARD.encode(encounter.opponent),
        "carte": encounter.map,
        "carte_parent": encounter.parent_map,
    });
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
    panel: Option<Panel>,
) {
    let live = panel.as_ref().is_some_and(|p| p.direct);
    let unverified = panel.as_ref().is_some_and(|p| p.verifie == Some(false));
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
                })
                .collect();
            window.set_nuzlocke_team(ModelRc::from(Rc::new(VecModel::from(members))));
        }
        window.set_nuzlocke_live(live);
        window.set_nuzlocke_unverified(unverified);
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
