use super::Controller;
use crate::play::RunningGame;
use crate::romm::client::{Client, Error};
use crate::GameWindow;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::future::join_all;
use romp_proto::msg::{NuzlockeLayouts, NuzlockeTeam};
use serde::Deserialize;
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel, Weak};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use tokio::sync::watch;

const SPRITES_URL: &str =
    "https://raw.githubusercontent.com/PokeAPI/sprites/master/sprites/pokemon/versions";

#[derive(Deserialize)]
struct Panel {
    #[serde(flatten)]
    roster: Roster,
    #[serde(default)]
    direct: bool,
}

#[derive(Deserialize, PartialEq)]
struct Roster {
    sprites: String,
    equipe: Vec<Pokemon>,
}

#[derive(Deserialize, PartialEq)]
struct Pokemon {
    national: u16,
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
        let Some(window) = running.watch_nuzlocke(layouts, team_tx) else {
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
        self.shared.rt.spawn(async move {
            // The public sprite host has its own client, without the RomM player's token.
            let Ok(http) = reqwest::Client::builder()
                .timeout(Duration::from_secs(8))
                .build()
            else {
                return;
            };
            let path = format!("/echanges/api/nuzlocke/{rom_id}");
            let from_save = format!("{path}/panneau");
            let direct = format!("{path}/direct");
            let mut shown = None;
            let panel = client.get_json(&from_save, &[]).await.ok().flatten();
            show_panel(&http, &window, &mut shown, panel).await;
            while teams.changed().await.is_ok() {
                let team = teams.borrow_and_update().clone();
                let panel = match team {
                    Some(team) => send_team(&client, &direct, &team, &teams).await,
                    None => client.get_json(&from_save, &[]).await.ok().flatten(),
                };
                show_panel(&http, &window, &mut shown, panel).await;
            }
        });
    }
}

async fn send_team(
    client: &Client,
    path: &str,
    team: &NuzlockeTeam,
    teams: &watch::Receiver<Option<NuzlockeTeam>>,
) -> Option<Panel> {
    let body = serde_json::json!({ "code": team.code, "equipe": STANDARD.encode(&team.bytes) });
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
    shown: &mut Option<Roster>,
    panel: Option<Panel>,
) {
    let live = panel.as_ref().is_some_and(|p| p.direct);
    let mut sprites = None;
    if let Some(panel) = panel {
        let roster = panel.roster;
        if shown.as_ref() != Some(&roster) && valid_folder(&roster.sprites) {
            let images: Vec<_> = join_all(roster.equipe.iter().take(6).map(|p| {
                sprite(
                    http,
                    format!("{SPRITES_URL}/{}/{id}.png", roster.sprites, id = p.national),
                )
            }))
            .await
            .into_iter()
            .flatten()
            .collect();
            *shown = Some(roster);
            sprites = Some(images);
        }
    }
    let _ = window.upgrade_in_event_loop(move |window| {
        if let Some(sprites) = sprites {
            let images: Vec<_> = sprites.into_iter().map(Image::from_rgba8).collect();
            window.set_nuzlocke_sprites(ModelRc::from(Rc::new(VecModel::from(images))));
        }
        window.set_nuzlocke_live(live);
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
