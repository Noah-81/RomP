//! Retrouve un numéro National à partir d'un nom d'espèce officiel, pour les
//! ROM hacks dont la table « index interne vers National » suit un ordre propre
//! au-delà d'un certain index. Les données sont embarquées
//! (`data/species_names.tsv`, noms français/anglais issus de PokeAPI) : aucune
//! devinette, un nom inconnu renvoie `None`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// Table « nom normalisé -> numéro National », construite une seule fois.
static TABLE: OnceLock<HashMap<String, u16>> = OnceLock::new();

/// Noms embarqués : espèces 1 à 1025, français et anglais (voir l'en-tête du
/// fichier pour la source, la licence et la méthode de régénération).
const TSV: &str = include_str!("../data/species_names.tsv");

/// Retrouve le numéro National d'une espèce à partir de son nom (français ou
/// anglais, accents et casse indifférents). Renvoie `None` si le nom est
/// inconnu ou ambigu.
pub fn national_by_name(name: &str) -> Option<u16> {
    // Règle spéciale Zarbi testée AVANT normalisation : « ! » et « ? »
    // disparaissent à la normalisation, et les lettres des formes
    // (« Zarbi B » … « Zarbi Z ») ne figurent pas dans la liste officielle.
    if let Some(n) = forme_zarbi(name) {
        return Some(n);
    }
    table().get(&normalize(name)).copied()
}

/// « Zarbi X » / « Unown X » avec un seul caractère après l'espace (lettre,
/// « ! » ou « ? ») désigne une forme de Zarbi, soit le numéro 201.
fn forme_zarbi(name: &str) -> Option<u16> {
    let t = name.trim().to_lowercase();
    let reste = t
        .strip_prefix("zarbi ")
        .or_else(|| t.strip_prefix("unown "))?;
    let mut chars = reste.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_alphabetic() || c == '!' || c == '?' => Some(201),
        _ => None,
    }
}

/// Normalise un nom pour la comparaison : minuscules, accents et ligatures
/// repliés (table à la main, pas de crate Unicode), « ♂ » -> `m`, « ♀ » -> `f`,
/// tout le reste non alphanumérique supprimé (espaces, apostrophes, points,
/// tirets…).
pub(crate) fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        for l in c.to_lowercase() {
            match l {
                'à' | 'á' | 'â' | 'ä' | 'å' => out.push('a'),
                'ç' => out.push('c'),
                'è' | 'é' | 'ê' | 'ë' => out.push('e'),
                'ì' | 'í' | 'î' | 'ï' => out.push('i'),
                'ò' | 'ó' | 'ô' | 'ö' => out.push('o'),
                'ù' | 'ú' | 'û' | 'ü' => out.push('u'),
                'ý' | 'ÿ' => out.push('y'),
                'ñ' => out.push('n'),
                'œ' => out.push_str("oe"),
                'æ' => out.push_str("ae"),
                'ß' => out.push_str("ss"),
                '♂' => out.push('m'),
                '♀' => out.push('f'),
                c if c.is_alphanumeric() => out.push(c),
                _ => {}
            }
        }
    }
    out
}

/// Construit la table « nom normalisé -> numéro » à partir du TSV embarqué.
/// Un nom normalisé qui correspond à PLUSIEURS numéros différents est retiré
/// (ambiguïté : jamais de devinette).
fn build_table(tsv: &str) -> HashMap<String, u16> {
    let mut map: HashMap<String, u16> = HashMap::new();
    let mut ambigus: HashSet<String> = HashSet::new();
    for line in tsv.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let mut fields = line.split('\t');
        let (Some(nat), Some(_lang), Some(name)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Ok(nat) = nat.parse::<u16>() else {
            continue;
        };
        let key = normalize(name);
        if key.is_empty() || ambigus.contains(&key) {
            continue;
        }
        match map.get(&key) {
            Some(&old) if old != nat => {
                map.remove(&key);
                ambigus.insert(key);
            }
            Some(_) => {}
            None => {
                map.insert(key, nat);
            }
        }
    }
    map
}

/// La table embarquée, construite au premier appel.
fn table() -> &'static HashMap<String, u16> {
    TABLE.get_or_init(|| build_table(TSV))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation_replie_accents_et_symboles() {
        assert_eq!(normalize("Évoli"), "evoli");
        assert_eq!(normalize("Salamèche"), "salameche");
        assert_eq!(normalize("Cœlacanthe"), "coelacanthe");
        assert_eq!(normalize("Nidoran♀"), "nidoranf");
        assert_eq!(normalize("Nidoran♂"), "nidoranm");
        assert_eq!(normalize("Farfetch’d"), "farfetchd"); // apostrophe typographique
        assert_eq!(normalize("Ho-Oh"), "hooh");
        assert_eq!(normalize("Mr. Mime"), "mrmime");
        // « M. Mime » (nom FR) et « Mr. Mime » (nom EN) donnent deux clés
        // distinctes ; toutes deux mènent au 122, voir le test suivant.
        assert_eq!(normalize("M. Mime"), "mmime");
        assert_eq!(normalize("  Bulbizarre  "), "bulbizarre");
    }

    #[test]
    fn national_by_name_retrouve_fr_et_en() {
        assert_eq!(national_by_name("Gallame"), Some(475));
        assert_eq!(national_by_name("gallame"), Some(475));
        assert_eq!(national_by_name("GALLAME"), Some(475));
        assert_eq!(national_by_name("Gallade"), Some(475));
        assert_eq!(national_by_name("Bulbizarre"), Some(1));
        assert_eq!(national_by_name("Mr. Mime"), Some(122));
        assert_eq!(national_by_name("M. Mime"), Some(122));
        assert_eq!(national_by_name("Nidoran♀"), Some(29));
        assert_eq!(national_by_name("Nidoran♂"), Some(32));
        assert_eq!(national_by_name("Zarbi"), Some(201));
        assert_eq!(national_by_name("Unown"), Some(201));
        assert_eq!(national_by_name("Pokémon inexistant"), None);
        assert_eq!(national_by_name(""), None);
    }

    #[test]
    fn formes_de_zarbi_donnent_201() {
        assert_eq!(national_by_name("Zarbi B"), Some(201));
        assert_eq!(national_by_name("Zarbi Z"), Some(201));
        assert_eq!(national_by_name("zarbi c"), Some(201));
        assert_eq!(national_by_name("Unown Q"), Some(201));
        assert_eq!(national_by_name("Zarbi !"), Some(201));
        assert_eq!(national_by_name("Zarbi ?"), Some(201));
        // Deux caractères après l'espace : hors règle, nom inconnu.
        assert_eq!(national_by_name("Zarbi AB"), None);
        assert_eq!(national_by_name("Zarbi 1"), None);
    }

    #[test]
    fn nom_ambiguous_retire_de_la_table() {
        // Deux numéros pour le même nom normalisé : retiré, jamais deviné.
        let t = build_table("1\ten\tFoo\n2\tfr\tFOO\n3\ten\tBar\n");
        assert!(!t.contains_key("foo"));
        assert_eq!(t.get("bar"), Some(&3));
        // Même numéro en double : conservé.
        let t = build_table("1\ten\tFoo\n1\tfr\tfoo\n");
        assert_eq!(t.get("foo"), Some(&1));
    }
}
