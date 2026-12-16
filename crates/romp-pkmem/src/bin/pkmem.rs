//! Lit l'équipe d'un fichier de sauvegarde et l'affiche en JSON.
//!
//! `pkmem <fichier_save> [--code <CODE> | --gen <gen1..gen7>]`

use std::process::ExitCode;

use romp_pkmem::catalog::ProfileCatalog;
use romp_pkmem::model::{Console, GameId, Generation};
use romp_pkmem::profile::{GameProfile, SaveOffsets};
use romp_pkmem::rominfo;
use romp_pkmem::save;

const USAGE: &str =
    "usage : pkmem <fichier_save> [--code <CODE> | --gen <gen1..gen7>]\n       pkmem rom <fichier.gba>";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };

    // Sous-commande « rom » : analyse une ROM GBA Gen 3 (tables d'espèces).
    if path == "rom" {
        let Some(rom_path) = args.next() else {
            eprintln!("usage : pkmem rom <fichier.gba>");
            return ExitCode::from(2);
        };
        return rom_command(&rom_path);
    }

    let mut code = None;
    let mut gen = None;
    while let Some(arg) = args.next() {
        let value = match arg.as_str() {
            "--code" => &mut code,
            "--gen" => &mut gen,
            other => {
                eprintln!("option inconnue : {other}\n{USAGE}");
                return ExitCode::from(2);
            }
        };
        match args.next() {
            Some(v) => *value = Some(v),
            None => {
                eprintln!("valeur manquante pour {arg}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }

    let profile = match (code, gen) {
        (Some(code), None) => match ProfileCatalog::builtin().find_by_code(&code) {
            Some(profile) => profile.clone(),
            None => {
                eprintln!("code {code:?} absent du catalogue embarqué\n{USAGE}");
                return ExitCode::from(2);
            }
        },
        (None, Some(gen)) => match parse_generation(&gen) {
            Some(generation) => minimal_profile(generation),
            None => {
                eprintln!("génération inconnue : {gen:?} (attendu gen1..gen7)\n{USAGE}");
                return ExitCode::from(2);
            }
        },
        (Some(_), Some(_)) => {
            eprintln!("--code et --gen sont exclusifs\n{USAGE}");
            return ExitCode::from(2);
        }
        (None, None) => {
            eprintln!("indique --code <CODE> ou --gen <gen1..gen7>\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(err) => {
            eprintln!("lecture de {path} impossible : {err}");
            return ExitCode::FAILURE;
        }
    };

    match save::read_save_team(&profile, &data) {
        Ok(team) => match serde_json::to_string_pretty(&team) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("serialisation impossible : {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

/// Affiche les tables d'espèces extraites d'une ROM GBA Gen 3, avec le temps
/// d'analyse et la résolution de quelques index internes.
fn rom_command(path: &str) -> ExitCode {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(err) => {
            eprintln!("lecture de {path} impossible : {err}");
            return ExitCode::FAILURE;
        }
    };
    let start = std::time::Instant::now();
    let Some(species) = rominfo::analyze(&data) else {
        eprintln!("{path} : aucune table d'espèces Gen 3 valide trouvée");
        return ExitCode::FAILURE;
    };
    let elapsed = start.elapsed();
    println!("ROM : {} octets", data.len());
    println!(
        "espèces : {} entrées (analyse en {:?})",
        species.len(),
        elapsed
    );
    println!(
        "national fiable jusqu'à l'index interne {}",
        species.trusted_national_max()
    );
    let anchors = species.anchors();
    if anchors.is_empty() {
        println!("ancres : aucune trouvée");
    } else {
        println!("ancres : {} trouvées", anchors.len());
        for a in anchors {
            let etat = if a.matches { "OK" } else { "DISCORD" };
            println!(
                "  index {:>4} -> lu {:>4}, attendu {:>4} ({etat})",
                a.internal, a.actual_national, a.expected_national
            );
        }
    }
    let last = species.len() as u16 - 1;
    for internal in [1u16, 252, 277, 386, 411, 528, last] {
        match species.resolve(internal) {
            Some(r) => println!(
                "  index {internal:>4} -> national {:>4} « {} » (fiable : {}{})",
                r.national,
                r.name,
                r.national_trusted,
                if r.via_name { ", via le nom" } else { "" }
            ),
            None => println!("  index {internal:>4} -> aucune espèce"),
        }
    }
    // Récapitulatif au-delà de la confiance : combien d'index sont retrouvés par
    // le nom, combien restent sans numéro National fiable.
    let trusted = species.trusted_national_max();
    let mut via_nom = 0u32;
    let mut sans_fiable = 0u32;
    for internal in (trusted + 1)..=last {
        match species.resolve(internal) {
            Some(r) if r.via_name => via_nom += 1,
            Some(_) => sans_fiable += 1,
            None => {}
        }
    }
    println!(
        "au-delà de l'index {trusted} : {via_nom} résolus par le nom, {sans_fiable} sans numéro fiable"
    );
    ExitCode::SUCCESS
}

fn parse_generation(arg: &str) -> Option<Generation> {
    match arg.to_ascii_lowercase().as_str() {
        "gen1" => Some(Generation::Gen1),
        "gen2" => Some(Generation::Gen2),
        "gen3" => Some(Generation::Gen3),
        "gen4" => Some(Generation::Gen4),
        "gen5" => Some(Generation::Gen5),
        "gen6" => Some(Generation::Gen6),
        "gen7" => Some(Generation::Gen7),
        _ => None,
    }
}

/// Profil minimal pour une génération : console adaptée et offsets de
/// sauvegarde laissés à leurs valeurs par défaut dans `save::read_save_team`.
fn minimal_profile(generation: Generation) -> GameProfile {
    let (console, code) = match generation {
        Generation::Gen1 => (Console::Gb, "GEN1"),
        Generation::Gen2 => (Console::Gbc, "GEN2"),
        Generation::Gen3 => (Console::Gba, "GEN3"),
        Generation::Gen4 => (Console::Nds, "GEN4"),
        Generation::Gen5 => (Console::Nds, "GEN5"),
        Generation::Gen6 => (Console::ThreeDs, "GEN6"),
        Generation::Gen7 => (Console::ThreeDs, "GEN7"),
    };
    GameProfile {
        game: GameId {
            generation,
            console,
            code: code.into(),
            revision: None,
        },
        team: None,
        battle: None,
        save: Some(SaveOffsets {
            base: None,
            party_count: None,
            party: None,
            map: None,
            parent_map: None,
        }),
    }
}
