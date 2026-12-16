//! Extraction, depuis les octets d'une ROM GBA Gen 3, de la table des noms
//! d'espèces et de la table « index interne vers numéro National ».
//!
//! Toute l'information est lue dans la ROM : aucune table externe. Chaque
//! étape est validée strictement et `analyze` renvoie `None` au moindre doute
//! (pas de devinette). Toutes les lectures sont bornées : aucune panique,
//! quelle que soit l'entrée (ROM tronquée, vide ou aléatoire).

use crate::gen3::{decode_char, is_gen3_text_byte};

/// Offset, dans l'en-tête GBA, du pointeur vers la table des noms d'espèces.
/// C'est la table réellement utilisée par le jeu (les ROM hacks peuvent contenir
/// ailleurs d'anciennes copies, qu'il ne faut pas choisir).
const NAMES_PTR_OFFSET: usize = 0x144;
/// Offset du pointeur vers la table des noms d'attaques : quand il pointe après
/// la table des noms, il en borne la longueur ((ptr148 - ptr144) / 11 entrées).
const MOVES_PTR_OFFSET: usize = 0x148;
/// Taille de l'en-tête GBA (les pointeurs doivent pointer après).
const HEADER_SIZE: usize = 0xC0;
/// Taille d'une entrée de la table des noms : 10 caractères + terminateur 0xFF.
const NAME_ENTRY_LEN: usize = 11;
/// La table nationale commence toujours par la suite 1, 2, ..., 251 (index
/// internes 1 à 251 identiques au numéro national en Gen 3 vanilla).
const NATIONAL_PREFIX_LEN: u16 = 251;
/// Numéro national maximum plausible (au-delà, la valeur n'est plus une
/// entrée de table mais le début d'autres données).
const MAX_NATIONAL: u16 = 1500;
/// Nombre minimal d'entrées de noms valides (entrée 0 + les 251 premières espèces).
const MIN_NAMES: usize = NATIONAL_PREFIX_LEN as usize + 1;
/// Plafond de sécurité sur le nombre d'espèces (borne de travail ; une ROM
/// réelle n'en a jamais approché).
const MAX_NAMES: usize = 16_384;
/// Nombre minimal d'ancres concordantes pour faire confiance à toute la table.
const MIN_ANCHORS: usize = 3;

/// Espèces d'ancrage connues : (numéro National attendu, nom anglais, nom
/// français). Servent à détecter une table nationale qui numérote selon un
/// ordre propre au hack au-delà du préfixe Gen 3.
const ANCHORS: &[(u16, &str, &str)] = &[
    (448, "Lucario", "Lucario"),
    (445, "Garchomp", "Carchacrok"),
    (475, "Gallade", "Gallame"),
    (493, "Arceus", "Arceus"),
    (487, "Giratina", "Giratina"),
    (483, "Dialga", "Dialga"),
    (484, "Palkia", "Palkia"),
    (491, "Darkrai", "Darkrai"),
    (643, "Reshiram", "Reshiram"),
    (644, "Zekrom", "Zekrom"),
    (658, "Greninja", "Amphinobi"),
    (700, "Sylveon", "Nymphali"),
];

/// Tables d'une ROM Gen 3 extraites et validées.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomSpecies {
    /// Noms décodés, indexés par index interne (l'entrée 0 est « ?????????? »).
    names: Vec<String>,
    /// `national[i]` = numéro National de l'index interne `i + 1` ; 0 = emplacement
    /// inutilisé (« Oeuf », « Bad Egg », « ?????????? »).
    national: Vec<u16>,
    /// Plus grand index interne dont le numéro National est jugé fiable
    /// (voir `compute_trusted_max`).
    trusted_national_max: u16,
    /// Ancres trouvées dans la table des noms (utile au débogage).
    anchors: Vec<AnchorMatch>,
}

/// Espèce résolue depuis un index interne de la ROM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSpecies {
    pub national: u16,
    pub name: String,
    /// Vrai si le numéro National est fiable : index <= `trusted_national_max`,
    /// ou retrouvé par le nom au-delà (voir `via_name`). Au-delà sans
    /// correspondance par nom, la ROM hack numérote selon son propre ordre et
    /// le numéro n'est pas le National.
    pub national_trusted: bool,
    /// Vrai si le numéro National a été retrouvé par le nom de l'espèce
    /// (`species_names::national_by_name`) au-delà de `trusted_national_max`.
    pub via_name: bool,
}

/// Résultat de la comparaison d'une ancre avec la table nationale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnchorMatch {
    /// Index interne portant le nom de l'ancre (premier trouvé, non factice).
    pub internal: u16,
    /// Numéro National officiel attendu pour cette espèce.
    pub expected_national: u16,
    /// Numéro National lu dans la ROM à cet index.
    pub actual_national: u16,
    /// Vrai si les deux numéros concordent.
    pub matches: bool,
}

impl RomSpecies {
    /// Nombre d'entrées de la table des noms, entrée 0 incluse.
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Indique s'il n'y a aucune entrée (faux après une analyse réussie).
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Plus grand index interne dont le numéro National est fiable.
    pub fn trusted_national_max(&self) -> u16 {
        self.trusted_national_max
    }

    /// Ancres trouvées dans la table des noms, dans l'ordre de `ANCHORS`.
    pub fn anchors(&self) -> &[AnchorMatch] {
        &self.anchors
    }

    /// Résout un index interne de la ROM. Renvoie `None` pour l'index 0, un
    /// index hors table, un numéro National nul (emplacements « Oeuf »,
    /// « Bad Egg », « ?????????? ») ou un nom factice (uniquement des « ? » ou
    /// « - »).
    pub fn resolve(&self, internal: u16) -> Option<ResolvedSpecies> {
        if internal == 0 {
            return None;
        }
        let mut national = *self.national.get(internal as usize - 1)?;
        if national == 0 {
            return None;
        }
        let name = self.names.get(internal as usize)?.clone();
        if is_placeholder_name(&name) {
            return None;
        }
        let mut national_trusted = internal <= self.trusted_national_max;
        let mut via_name = false;
        if !national_trusted {
            // Au-delà de la confiance, la ROM hack numérote selon son propre
            // ordre : on retrouve le numéro National par le nom de l'espèce.
            // Le sprite affiché est alors par construction celui du Pokémon
            // dont on affiche le nom.
            if let Some(by_name) = crate::species_names::national_by_name(&name) {
                national = by_name;
                national_trusted = true;
                via_name = true;
            }
        }
        Some(ResolvedSpecies {
            national,
            name,
            national_trusted,
            via_name,
        })
    }
}

/// Un nom factice est un emplacement vide de la table : uniquement des « ? »
/// (« ?????????? », « ? ») ou un « - » seul (début de la table des attaques).
fn is_placeholder_name(name: &str) -> bool {
    let t = name.trim();
    (!t.is_empty() && t.chars().all(|c| c == '?')) || t == "-"
}

/// Lit un u16 little-endian borné, ou `None` si hors du tampon.
fn u16_le(rom: &[u8], off: usize) -> Option<u16> {
    let bytes = rom.get(off..off + 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Lit un u32 little-endian borné, ou `None` si hors du tampon.
fn u32_le(rom: &[u8], off: usize) -> Option<u32> {
    let bytes = rom.get(off..off + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Convertit un pointeur ROM GBA (0x08xxxxxx ou 0x09xxxxxx) en offset, ou
/// `None` si ce n'est pas une adresse ROM valide.
fn rom_pointer_offset(ptr: u32) -> Option<usize> {
    match ptr >> 24 {
        0x08 | 0x09 => Some((ptr & 0x01FF_FFFF) as usize),
        _ => None,
    }
}

/// Une entrée de nom est valide si elle contient le terminateur 0xFF précédé
/// d'au moins un caractère (un nom d'espèce n'est jamais vide) et si tous les
/// octets avant le 0xFF sont des caractères Gen 3. Le remplissage après le
/// 0xFF est ignoré : certaines traductions (ex. Run & Bun FR) y laissent des
/// résidus non nuls. La fin de table n'est PAS détectée par ce remplissage :
/// elle est bornée par le pointeur 0x148 ou par la première entrée dont les
/// octets avant le 0xFF sont invalides (table des attaques, remplissage 0xFF).
fn is_valid_name_entry(entry: &[u8]) -> bool {
    let end = match entry.iter().position(|&b| b == 0xFF) {
        Some(end) if end >= 1 => end,
        _ => return false,
    };
    entry[..end].iter().all(|&b| is_gen3_text_byte(b))
}

/// Compte les entrées de noms valides consécutives depuis `names_off`.
/// La table déborde dans la table des attaques si on lit trop loin : on
/// s'arrête à la première entrée invalide.
fn count_valid_names(rom: &[u8], names_off: usize) -> Option<usize> {
    let mut count = 0;
    while names_off + (count + 1) * NAME_ENTRY_LEN <= rom.len() {
        let start = names_off + count * NAME_ENTRY_LEN;
        if !is_valid_name_entry(&rom[start..start + NAME_ENTRY_LEN]) {
            break;
        }
        count += 1;
        if count > MAX_NAMES {
            return None;
        }
    }
    Some(count)
}

/// Borne supérieure exacte sur le nombre d'entrées de noms : quand le pointeur
/// 0x148 (noms d'attaques) pointe après la table des noms avec un écart
/// raisonnable, la table des noms ne peut pas dépasser (ptr148 - ptr144) / 11.
/// Renvoie `None` si le pointeur est incohérent (hack qui déplace la table).
fn moves_table_bound(rom: &[u8], names_off: usize) -> Option<usize> {
    let moves_off = rom_pointer_offset(u32_le(rom, MOVES_PTR_OFFSET)?)?;
    if moves_off <= names_off || moves_off > rom.len() {
        return None;
    }
    let bound = (moves_off - names_off) / NAME_ENTRY_LEN;
    if (MIN_NAMES..=MAX_NAMES).contains(&bound) {
        Some(bound)
    } else {
        None
    }
}

/// Recherche la table « index interne vers National » : une suite de u16
/// 1, 2, ..., 251 alignée sur 2 octets. Plusieurs copies peuvent exister dans
/// une ROM hack ; on ne retient que l'unique candidat dont les `nat_len`
/// premières valeurs sont toutes plausibles (cohérence avec le nombre de
/// noms valides de l'en-tête). Zéro ou plusieurs candidats cohérents -> `None`.
fn find_national_base(rom: &[u8], nat_len: usize) -> Option<usize> {
    let span = NATIONAL_PREFIX_LEN as usize * 2;
    let mut coherent = None;
    let mut p = 0;
    while p + span <= rom.len() {
        // Pré-filtre cheap : la suite commence forcément par 1, 2, 3.
        if u16_le(rom, p) == Some(1)
            && u16_le(rom, p + 2) == Some(2)
            && u16_le(rom, p + 4) == Some(3)
            && (0..NATIONAL_PREFIX_LEN as usize)
                .all(|k| u16_le(rom, p + 2 * k) == Some(k as u16 + 1))
        {
            let plausible = p + 2 * nat_len <= rom.len()
                && (0..nat_len).all(|k| u16_le(rom, p + 2 * k).is_some_and(|v| v <= MAX_NATIONAL));
            if plausible {
                if coherent.is_some() {
                    return None; // ambiguïté : deux copies cohérentes
                }
                coherent = Some(p);
            }
        }
        p += 2;
    }
    coherent
}

/// Décode une entrée de nom (déjà validée) en `String`.
fn decode_name(entry: &[u8]) -> String {
    let end = entry.iter().position(|&b| b == 0xFF).unwrap_or(entry.len());
    entry[..end].iter().map(|&b| decode_char(b)).collect()
}

/// Réduit un caractère accentué latin vers sa lettre de base (pour comparer
/// les noms d'ancrage indépendamment des accents et de la casse).
fn fold_char(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ä' | 'å' => 'a',
        'ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'ò' | 'ó' | 'ô' | 'ö' => 'o',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'ý' | 'ÿ' => 'y',
        'ñ' => 'n',
        'À' | 'Á' | 'Â' | 'Ä' | 'Å' => 'A',
        'Ç' => 'C',
        'È' | 'É' | 'Ê' | 'Ë' => 'E',
        'Ì' | 'Í' | 'Î' | 'Ï' => 'I',
        'Ò' | 'Ó' | 'Ô' | 'Ö' => 'O',
        'Ù' | 'Ú' | 'Û' | 'Ü' => 'U',
        'Ý' => 'Y',
        'Ñ' => 'N',
        c => c,
    }
}

/// Normalise un nom pour la comparaison d'ancres : sans accents, en minuscules.
fn norm_name(s: &str) -> String {
    s.chars()
        .map(fold_char)
        .flat_map(char::to_lowercase)
        .collect()
}

/// Cherche les ancres dans la table des noms : pour chaque espèce connue, le
/// PREMIER index portant ce nom (les formes qui répètent le nom de base ne
/// servent pas d'ancres contradictoires), en ignorant les noms factices.
fn find_anchors(names: &[String], national: &[u16]) -> Vec<AnchorMatch> {
    let mut found = Vec::new();
    for &(expected, en, fr) in ANCHORS {
        let want_en = norm_name(en);
        let want_fr = norm_name(fr);
        for (i, name) in names.iter().enumerate().skip(1) {
            if is_placeholder_name(name) {
                continue;
            }
            let norm = norm_name(name);
            if norm == want_en || norm == want_fr {
                let internal = i as u16;
                let actual = national.get(i - 1).copied().unwrap_or(0);
                found.push(AnchorMatch {
                    internal,
                    expected_national: expected,
                    actual_national: actual,
                    matches: actual == expected,
                });
                break;
            }
        }
    }
    found
}

/// Calcule le plus grand index interne dont le numéro National est fiable.
///
/// a. Préfixe : si les index 1..=251 valent 1..=251 et si le bloc des index
///    277..=411 contient exactement les numéros 252..=386 (ordre Gen 3, en
///    tant qu'ensemble : les formes d'Unown/Déoxys y sont intercalées), la
///    confiance va jusqu'à 411. Sinon, si les index 1..=386 valent leur propre
///    valeur (ordre National, ex. Run & Bun), elle va jusqu'à 386. Sinon 251.
/// b. Ancres : si au moins 3 ancres sont trouvées et concordent toutes, toute
///    la table est fiable ; si une ancre trouvée discorde, on reste sur le
///    préfixe (numérotation propre au hack au-delà).
fn compute_trusted_max(national: &[u16], anchors: &[AnchorMatch]) -> u16 {
    let identity_251 = national.len() >= 251 && (1..=251u16).all(|i| national[i as usize - 1] == i);
    let prefix = if identity_251 {
        let gen3_block = national.len() >= 411 && {
            let mut block: Vec<u16> = national[276..411].to_vec();
            block.sort_unstable();
            block == (252..=386u16).collect::<Vec<u16>>()
        };
        if gen3_block {
            411
        } else if national.len() >= 386 && (1..=386u16).all(|i| national[i as usize - 1] == i) {
            386
        } else {
            251
        }
    } else {
        251
    };
    if anchors.len() >= MIN_ANCHORS && anchors.iter().all(|a| a.matches) {
        national.len() as u16
    } else {
        prefix
    }
}

/// Analyse une ROM GBA Gen 3 et extrait ses tables d'espèces.
/// Renvoie `None` si une validation échoue : jamais de devinette.
pub fn analyze(rom: &[u8]) -> Option<RomSpecies> {
    // Le pointeur de l'en-tête doit être une adresse ROM GBA (0x08xxxxxx ou
    // 0x09xxxxxx : les ROM de 32 Mo ont des pointeurs en 0x09...).
    let names_off = rom_pointer_offset(u32_le(rom, NAMES_PTR_OFFSET)?)?;
    if names_off < HEADER_SIZE || names_off + NAME_ENTRY_LEN > rom.len() {
        return None;
    }

    // Nombre de noms valides = longueur de la table nationale + 1 (l'entrée 0
    // n'a pas de numéro national), borné par la table des attaques quand le
    // pointeur 0x148 est cohérent.
    let mut names_len = count_valid_names(rom, names_off)?;
    if names_len < MIN_NAMES {
        return None;
    }
    if let Some(bound) = moves_table_bound(rom, names_off) {
        names_len = names_len.min(bound);
    }
    let nat_len = names_len - 1;
    let base = find_national_base(rom, nat_len)?;

    let mut names = Vec::with_capacity(names_len);
    for i in 0..names_len {
        let start = names_off + i * NAME_ENTRY_LEN;
        names.push(decode_name(&rom[start..start + NAME_ENTRY_LEN]));
    }
    let mut national = Vec::with_capacity(nat_len);
    for k in 0..nat_len {
        national.push(u16_le(rom, base + 2 * k)?);
    }
    let anchors = find_anchors(&names, &national);
    let trusted_national_max = compute_trusted_max(&national, &anchors);
    Some(RomSpecies {
        names,
        national,
        trusted_national_max,
        anchors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encode une chaîne de test en octets Gen 3 (majuscules, minuscules,
    /// chiffres, espace, tiret, point, apostrophe, ?).
    fn enc(s: &str) -> Vec<u8> {
        s.chars()
            .map(|c| match c {
                'A'..='Z' => 0xBB + (c as u8 - b'A'),
                'a'..='z' => 0xD5 + (c as u8 - b'a'),
                '0'..='9' => 0xA1 + (c as u8 - b'0'),
                ' ' => 0x00,
                '-' => 0xAE,
                '.' => 0xAD,
                '\'' => 0x27,
                '?' => 0xAC,
                _ => panic!("caractère non encodable en test : {c}"),
            })
            .collect()
    }

    /// Offset de la table nationale dans une ROM de test, toujours pair
    /// (la vraie table est alignée sur 2 octets dans la ROM).
    fn national_offset(names_len: usize) -> usize {
        (0x200 + names_len * NAME_ENTRY_LEN + 17) & !1
    }

    /// Construit une petite ROM synthétique : en-tête avec pointeurs 0x144 et
    /// 0x148, table de `names` entrées de noms (octets Gen 3 déjà encodés, sans
    /// le terminateur), table nationale `national` (u16 LE). Le remplissage
    /// 0xFF après la table des noms fournit l'entrée invalide qui stoppe le
    /// balayage. `names` et `national` doivent vérifier len(names) ==
    /// len(national) + 1.
    fn build_rom(names: &[Vec<u8>], national: &[u16]) -> Vec<u8> {
        build_rom_with_moves(names, national, true)
    }

    /// Variante où le pointeur 0x148 est incohérent (table des attaques
    /// déplacée avant la table des noms, comme dans certains hacks).
    fn build_rom_no_moves_bound(names: &[Vec<u8>], national: &[u16]) -> Vec<u8> {
        build_rom_with_moves(names, national, false)
    }

    fn build_rom_with_moves(names: &[Vec<u8>], national: &[u16], moves_after: bool) -> Vec<u8> {
        assert_eq!(names.len(), national.len() + 1);
        let names_off = 0x200usize;
        let nat_off = national_offset(names.len());
        let mut rom = vec![0xFFu8; nat_off + national.len() * 2 + 64];
        rom[0xAC..0xB8].copy_from_slice(b"BPEE01\x96\x00\x00\x00\x00\x00");
        let ptr = 0x0800_0000u32 + names_off as u32;
        rom[NAMES_PTR_OFFSET..NAMES_PTR_OFFSET + 4].copy_from_slice(&ptr.to_le_bytes());
        if moves_after {
            // Table des attaques juste après la table des noms.
            let moves_off = names_off + names.len() * NAME_ENTRY_LEN;
            let ptr = 0x0800_0000u32 + moves_off as u32;
            rom[MOVES_PTR_OFFSET..MOVES_PTR_OFFSET + 4].copy_from_slice(&ptr.to_le_bytes());
        } else {
            // Pointeur incohérent : avant la table des noms.
            rom[MOVES_PTR_OFFSET..MOVES_PTR_OFFSET + 4]
                .copy_from_slice(&0x0800_0100u32.to_le_bytes());
        }
        for (i, raw) in names.iter().enumerate() {
            assert!(raw.len() <= 10);
            let mut entry = [0x00u8; NAME_ENTRY_LEN];
            entry[..raw.len()].copy_from_slice(raw);
            entry[raw.len()] = 0xFF;
            let start = names_off + i * NAME_ENTRY_LEN;
            rom[start..start + NAME_ENTRY_LEN].copy_from_slice(&entry);
        }
        for (k, v) in national.iter().enumerate() {
            rom[nat_off + 2 * k..nat_off + 2 * k + 2].copy_from_slice(&v.to_le_bytes());
        }
        rom
    }

    /// Noms encodés d'une ROM synthétique : entrée 0, 251 espèces ESP1..=ESP251,
    /// puis 9 emplacements vides de national 0.
    fn synth_names() -> (Vec<Vec<u8>>, Vec<u16>, Vec<String>) {
        let mut raw_names = vec![enc("??????????")];
        let mut national = Vec::new();
        let mut decoded = vec!["??????????".to_string()];
        for i in 1..=251u16 {
            raw_names.push(enc(&format!("ESP{i}")));
            decoded.push(format!("ESP{i}"));
            national.push(i);
        }
        for _ in 0..9 {
            raw_names.push(enc("??????????"));
            decoded.push("??????????".to_string());
            national.push(0);
        }
        (raw_names, national, decoded)
    }

    /// ROM synthétique avec 251 espèces (1..=251) puis 9 emplacements vides.
    fn synth_rom() -> (Vec<u8>, Vec<String>) {
        let (raw_names, national, decoded) = synth_names();
        (build_rom(&raw_names, &national), decoded)
    }

    #[test]
    fn synthetic_rom_analyzes_and_resolves() {
        let (rom, names) = synth_rom();
        let sp = analyze(&rom).expect("ROM synthétique valide");
        assert_eq!(sp.len(), 261); // 260 espèces + entrée 0
        assert!(!sp.is_empty());
        let r = sp.resolve(1).unwrap();
        assert_eq!(r.national, 1);
        assert_eq!(r.name, names[1]);
        assert!(r.national_trusted); // préfixe 1..=251
        assert_eq!(sp.resolve(251).unwrap().national, 251);
        // Emplacements vides (national 0) -> None.
        assert_eq!(sp.resolve(252), None);
        assert_eq!(sp.resolve(260), None);
        // Index 0 et hors table -> None.
        assert_eq!(sp.resolve(0), None);
        assert_eq!(sp.resolve(261), None);
        assert_eq!(sp.resolve(u16::MAX), None);
        // Table sans ancres et sans bloc Gen 3 : confiance limitée au préfixe 251.
        assert_eq!(sp.trusted_national_max(), 251);
        assert!(sp.anchors().is_empty());
    }

    #[test]
    fn synthetic_rom_with_french_names_and_symbols() {
        let (mut raw_names, mut national, _) = synth_names();
        // Quatre dernières espèces avec accents (0x06=É, 0x1A=è), espace, point
        // et symbole ♂, comme dans les vraies ROM françaises.
        let special: [&str; 4] = ["Évoli", "Salamèche", "M. MIME", "NIDORAN♂"];
        let special_raw: [Vec<u8>; 4] = [
            vec![0x06, 0xEA, 0xE3, 0xE0, 0xDD],
            vec![0xCD, 0xD5, 0xE0, 0xD5, 0xE1, 0x1A, 0xD7, 0xDC, 0xD9],
            vec![0xC7, 0xAD, 0x00, 0xC7, 0xC3, 0xC7, 0xBF],
            vec![0xC8, 0xC3, 0xBE, 0xC9, 0xCC, 0xBB, 0xC8, 0xB5],
        ];
        for (i, raw) in special_raw.iter().enumerate() {
            raw_names[252 + i] = raw.clone();
            national[251 + i] = 1 + i as u16;
        }
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).expect("ROM synthétique avec caractères spéciaux");
        assert_eq!(sp.len(), 261);
        for (i, expected) in special.iter().enumerate() {
            assert_eq!(sp.resolve(252 + i as u16).unwrap().name, *expected);
        }
    }

    #[test]
    fn placeholder_names_resolve_to_none() {
        let (mut raw_names, mut national, _) = synth_names();
        // Index 252 : nom « ? » avec un national non nul -> None (factice).
        raw_names[252] = vec![0xAC];
        national[251] = 387;
        // Index 253 : nom « - » -> None (bord de table des attaques).
        raw_names[253] = vec![0xAE];
        national[252] = 252;
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).unwrap();
        assert_eq!(sp.resolve(252), None);
        assert_eq!(sp.resolve(253), None);
        // Un vrai nom reste résolu.
        assert_eq!(sp.resolve(1).unwrap().national, 1);
    }

    #[test]
    fn moves_table_pointer_bounds_the_names() {
        // 261 vraies entrées puis 2 noms d'attaques (« - », «   Pound »)
        // encore valides : sans borne, le balayage lit 263 entrées.
        let (mut raw_names, mut national, _) = synth_names();
        raw_names.push(vec![0xAE]); // « - » (attaque)
        national.push(252);
        raw_names.push(enc("  Pound")); // attaque suivante
        national.push(253);
        let rom_unbounded = build_rom_no_moves_bound(&raw_names, &national);
        let sp = analyze(&rom_unbounded).unwrap();
        assert_eq!(sp.len(), 263); // 261 + 2 débordements

        // Avec le pointeur 0x148 placé juste après les 261 vraies entrées,
        // la borne (ptr148 - ptr144) / 11 = 261 exclut les noms d'attaques.
        let mut rom_bounded = build_rom(&raw_names, &national);
        let moves_off = 0x200 + 261 * NAME_ENTRY_LEN;
        rom_bounded[MOVES_PTR_OFFSET..MOVES_PTR_OFFSET + 4]
            .copy_from_slice(&(0x0800_0000u32 + moves_off as u32).to_le_bytes());
        let sp = analyze(&rom_bounded).unwrap();
        assert_eq!(sp.len(), 261);
        assert_eq!(sp.resolve(261), None); // hors table maintenant
    }

    #[test]
    fn dirty_padding_after_terminator_is_accepted() {
        // Résidu de traduction après le 0xFF (comme Run & Bun FR, entrée 317 :
        // « 5c 13 » au lieu de « 00 00 ») : l'entrée reste valide et ne tronque
        // pas la table.
        let (mut rom, _) = synth_rom();
        let start = 0x200 + 100 * NAME_ENTRY_LEN;
        let raw_len = enc("ESP100").len();
        rom[start + raw_len + 1..start + NAME_ENTRY_LEN].copy_from_slice(&[0x5C, 0x13, 0x5C, 0x13]);
        let sp = analyze(&rom).expect("remplissage sale toléré après le 0xFF");
        assert_eq!(sp.len(), 261);
        assert_eq!(sp.resolve(100).unwrap().name, "ESP100");
        assert_eq!(sp.trusted_national_max(), 251);
    }

    #[test]
    fn invalid_byte_before_terminator_still_truncates() {
        // Un octet hors jeu de caractères AVANT le 0xFF invalide l'entrée et
        // stoppe le balayage : la table n'est pas lue au-delà.
        let (raw_names, national, _) = synth_names();
        let mut raw_names = raw_names[..252].to_vec();
        let national = national[..252].to_vec();
        raw_names.push(vec![0x20, 0xBB]); // 0x20 n'est pas un caractère Gen 3
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).unwrap();
        assert_eq!(sp.len(), 252); // tronquée à la première entrée invalide
        assert_eq!(sp.resolve(251).unwrap().national, 251);
        assert_eq!(sp.resolve(252), None);
    }

    /// ROM synthétique en ordre Gen 3 : 1..=251, 25 vides, 252..=386, puis une
    /// queue personnalisée jusqu'à `tail_len` entrées nationales.
    fn synth_gen3_order(tail_len: usize) -> (Vec<Vec<u8>>, Vec<u16>) {
        let mut raw_names = vec![enc("??????????")];
        let mut national = Vec::new();
        for i in 1..=251u16 {
            raw_names.push(enc(&format!("ESP{i}")));
            national.push(i);
        }
        for _ in 0..25 {
            raw_names.push(enc("?"));
            national.push(0);
        }
        for i in 252..=386u16 {
            raw_names.push(enc(&format!("HOENN{i}")));
            national.push(i);
        }
        for i in 0..tail_len {
            raw_names.push(enc(&format!("TAIL{}", 387 + i)));
            national.push(387 + i as u16);
        }
        (raw_names, national)
    }

    #[test]
    fn trusted_max_gen3_prefix_is_411() {
        let (raw_names, national) = synth_gen3_order(0);
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).unwrap();
        assert_eq!(sp.len(), 412);
        assert_eq!(sp.trusted_national_max(), 411); // ordre Gen 3 reconnu
        assert!(sp.resolve(411).unwrap().national_trusted);
    }

    #[test]
    fn trusted_max_national_order_prefix_is_386() {
        // Ordre National : 1..=386 valent leur propre valeur.
        let mut raw_names = vec![enc("??????????")];
        let mut national = Vec::new();
        for i in 1..=386u16 {
            raw_names.push(enc(&format!("ESP{i}")));
            national.push(i);
        }
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).unwrap();
        assert_eq!(sp.trusted_national_max(), 386);
    }

    #[test]
    fn concordant_anchors_extend_trust_to_whole_table() {
        // Ordre National 1..=525 avec les ancres à leur index officiel.
        let mut raw_names = vec![enc("??????????")];
        let mut national = Vec::new();
        for i in 1..=525u16 {
            let name = match i {
                448 => "Lucario",
                445 => "Carchacrok", // nom FR, comparaison insensible aux accents/casse
                475 => "Gallame",
                _ => "ESP{i}",
            };
            let name = if name.contains("{i}") {
                format!("ESP{i}")
            } else {
                name.to_string()
            };
            raw_names.push(enc(&name));
            national.push(i);
        }
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).unwrap();
        assert_eq!(sp.trusted_national_max(), 525); // 3 ancres concordantes
        let anchors = sp.anchors();
        assert_eq!(anchors.len(), 3);
        assert!(anchors.iter().all(|a| a.matches));
        assert!(sp.resolve(448).unwrap().national_trusted);
        assert!(sp.resolve(525).unwrap().national_trusted);
    }

    #[test]
    fn discordant_anchor_keeps_trust_at_prefix() {
        // Ordre Gen 3 (préfixe 411) + queue ; Gallame porte un numéro propre
        // au hack (423 au lieu de 475) -> la confiance reste à 411.
        let (mut raw_names, mut national) = synth_gen3_order(200);
        let idx = 528;
        while raw_names.len() <= idx {
            raw_names.push(enc("TAILX"));
            national.push(400);
        }
        raw_names[idx] = enc("Gallame");
        national[idx - 1] = 423; // discord
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).unwrap();
        assert_eq!(sp.trusted_national_max(), 411);
        let gallame = sp.anchors().iter().find(|a| a.internal == 528).unwrap();
        assert!(!gallame.matches);
        assert_eq!(gallame.actual_national, 423);
        // La table dit 423, mais le nom officiel « Gallame » retrouve le
        // National 475 : résolu par le nom, marqué fiable.
        let r = sp.resolve(528).unwrap();
        assert_eq!(r.national, 475);
        assert!(r.national_trusted);
        assert!(r.via_name);
        assert!(sp.resolve(411).unwrap().national_trusted);
        assert!(!sp.resolve(411).unwrap().via_name);
    }

    #[test]
    fn resolve_via_name_au_dela_de_trusted_max() {
        // Ordre Gen 3 (confiance à 411) + queue avec un nom officiel à un index
        // non fiable : le National est retrouvé par le nom.
        let (mut raw_names, mut national) = synth_gen3_order(200);
        raw_names[500] = enc("Dracaufeu");
        national[499] = 999; // valeur propre au hack, fausse
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).unwrap();
        assert_eq!(sp.trusted_national_max(), 411);
        let r = sp.resolve(500).unwrap();
        assert_eq!((r.national, r.name.as_str()), (6, "Dracaufeu"));
        assert!(r.national_trusted);
        assert!(r.via_name);
        // Nom hors liste officielle au-delà de 411 : comportement inchangé,
        // numéro de la table exposé comme non fiable.
        let r = sp.resolve(450).unwrap();
        assert_eq!(r.national, 425); // valeur de la queue synthétique (387 + 38)
        assert!(!r.national_trusted);
        assert!(!r.via_name);
        // Index fiable : jamais de résolution par le nom.
        let r = sp.resolve(200).unwrap();
        assert_eq!(r.national, 200);
        assert!(r.national_trusted);
        assert!(!r.via_name);
    }

    #[test]
    fn repeated_base_names_are_not_contradictory_anchors() {
        // Run & Bun répète « Venusaur » à partir de l'index 906 : on ne retient
        // que le PREMIER index portant un nom d'ancre. Ici « Arceus » apparaît
        // d'abord à 493 (concordant) puis à 600 (discordant) : l'ancre retenue
        // est 493, la table reste fiable.
        let mut raw_names = vec![enc("??????????")];
        let mut national = Vec::new();
        for i in 1..=650u16 {
            let name = match i {
                448 => "Lucario".to_string(),
                475 => "Gallade".to_string(),
                493 => "Arceus".to_string(),
                600 => "Arceus".to_string(), // répétition, ignorée
                _ => format!("ESP{i}"),
            };
            raw_names.push(enc(&name));
            national.push(if i == 600 { 999 } else { i });
        }
        let rom = build_rom(&raw_names, &national);
        let sp = analyze(&rom).unwrap();
        let arceus = sp
            .anchors()
            .iter()
            .find(|a| a.expected_national == 493)
            .unwrap();
        assert_eq!(arceus.internal, 493);
        assert!(arceus.matches);
        assert_eq!(sp.trusted_national_max(), 650);
    }

    #[test]
    fn rejects_empty_truncated_and_bad_pointer() {
        assert_eq!(analyze(&[]), None);
        assert_eq!(analyze(&[0u8; 100]), None);
        assert_eq!(analyze(&[0u8; 0x150]), None); // pointeur nul
        let (mut rom, _) = synth_rom();
        // Pointeur hors ROM.
        rom[NAMES_PTR_OFFSET..NAMES_PTR_OFFSET + 4].copy_from_slice(&0x0900_0000u32.to_le_bytes());
        assert_eq!(analyze(&rom), None);
        // Pointeur qui n'est pas une adresse ROM GBA.
        rom[NAMES_PTR_OFFSET..NAMES_PTR_OFFSET + 4].copy_from_slice(&0x0201_0000u32.to_le_bytes());
        assert_eq!(analyze(&rom), None);
        // ROM tronquée au milieu de la table des noms.
        let (rom, _) = synth_rom();
        assert_eq!(analyze(&rom[..0x300]), None);
    }

    #[test]
    fn rejects_missing_or_incoherent_national_table() {
        let nat_off = national_offset(261);

        // Noms valides mais aucune suite 1..=251 ailleurs dans la ROM.
        let (mut rom, _) = synth_rom();
        rom[nat_off..].fill(0xFF);
        assert_eq!(analyze(&rom), None);

        // Table nationale présente (1..=251) mais une valeur implausible avant
        // la fin attendue : aucune candidate cohérente avec les 260 noms.
        let (mut rom3, _) = synth_rom();
        rom3[nat_off + 2 * 251..nat_off + 2 * 252].copy_from_slice(&0xFFFFu16.to_le_bytes());
        assert_eq!(analyze(&rom3), None);
    }

    #[test]
    fn random_data_never_panics() {
        // Générateur pseudo-aléatoire déterministe (LCG).
        let mut state = 0x1234_5678u32;
        let mut random = move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as u8
        };
        for size in [0usize, 1, 0x14F, 0x150, 0x1000, 0x10000] {
            let buf: Vec<u8> = (0..size).map(|_| random()).collect();
            if let Some(sp) = analyze(&buf) {
                // Si par hasard une validation passe, resolve ne doit jamais paniquer.
                for i in 0..=u16::MAX {
                    let _ = sp.resolve(i);
                }
            }
        }
        // Tampons uniformes.
        for fill in [0x00u8, 0xFF, 0xA5] {
            let buf = vec![fill; 0x10000];
            assert_eq!(analyze(&buf), None);
        }
    }

    // --- Tests sur les ROM locales (lecture seule), ignorés si absentes ---

    fn rom_path(env: &str, default: &str) -> Option<Vec<u8>> {
        let path = std::env::var(env).unwrap_or_else(|_| default.to_string());
        match std::fs::read(&path) {
            Ok(data) => Some(data),
            Err(_) => {
                eprintln!("test ignoré : {path} absente ({env})");
                None
            }
        }
    }

    #[test]
    fn rom_firered_fr() {
        let Some(rom) = rom_path(
            "ROMP_TEST_ROM_FIRERED",
            "/home/noah/.local/share/Romp/roms/server-97a15947/gba/7/Pokémon Version Rouge Feu.gba",
        ) else {
            return;
        };
        let sp = analyze(&rom).expect("FireRed FR analysable");
        assert_eq!(sp.len(), 412); // borné par la table des attaques (ptr 0x148)
        assert_eq!(sp.trusted_national_max(), 411);
        let r = sp.resolve(1).unwrap();
        assert_eq!((r.national, r.name.as_str()), (1, "BULBIZARRE"));
        assert!(r.national_trusted);
        assert_eq!(sp.resolve(277).unwrap().national, 252); // Arcko
        assert_eq!(sp.resolve(412), None); // hors table : plus de « - »
        assert_eq!(sp.resolve(252), None); // nom factice « ? »
    }

    #[test]
    fn rom_emeraude_fr() {
        let Some(rom) = rom_path(
            "ROMP_TEST_ROM_EMERALD",
            "/home/noah/.cache/gba-direct/BPEF/game.gba",
        ) else {
            return;
        };
        let sp = analyze(&rom).expect("Émeraude FR analysable");
        assert_eq!(sp.len(), 412);
        assert_eq!(sp.trusted_national_max(), 411);
        let r = sp.resolve(1).unwrap();
        assert_eq!((r.national, r.name.as_str()), (1, "BULBIZARRE"));
        assert_eq!(sp.resolve(277).unwrap().national, 252);
        assert_eq!(sp.resolve(412), None);
    }

    #[test]
    fn rom_kanto_reforged() {
        let Some(rom) = rom_path(
            "ROMP_TEST_ROM_KANTO",
            "/home/noah/.local/share/Romp/roms/server-97a15947/gba/38/Kanto-Reforged-v1.2.gba",
        ) else {
            return;
        };
        let sp = analyze(&rom).expect("Kanto Reforged analysable");
        assert_eq!(sp.len(), 1268);
        // Noms français de l'en-tête (pas l'ancienne table anglaise à 0x245EE0).
        let r = sp.resolve(1).unwrap();
        assert_eq!((r.national, r.name.as_str()), (1, "Bulbizarre"));
        // Gallame (index 528) vaut 423 au lieu de 475 dans la table : la
        // confiance s'arrête au préfixe Gen 3, mais le nom retrouve 475.
        assert_eq!(sp.trusted_national_max(), 411);
        let g = sp.resolve(528).unwrap();
        assert_eq!(g.national, 475);
        assert!(g.national_trusted);
        assert!(g.via_name);
        // Au moins 800 index au-delà de 411 sont résolus par le nom.
        let via_nom = ((sp.trusted_national_max() + 1)..sp.len() as u16)
            .filter(|&i| sp.resolve(i).is_some_and(|r| r.via_name))
            .count();
        assert!(via_nom >= 800, "seulement {via_nom} résolus par le nom");
    }

    #[test]
    fn rom_kanto_reforged_sans_desaccord_avec_unbound() {
        let Some(kanto) = rom_path(
            "ROMP_TEST_ROM_KANTO",
            "/home/noah/.local/share/Romp/roms/server-97a15947/gba/38/Kanto-Reforged-v1.2.gba",
        ) else {
            return;
        };
        let Some(unbound) = rom_path(
            "ROMP_TEST_ROM_UNBOUND",
            "/home/noah/.local/share/Romp/roms/server-97a15947/gba/39/Pokemon Unbound (FR).gba",
        ) else {
            return;
        };
        let k = analyze(&kanto).expect("Kanto Reforged analysable");
        let u = analyze(&unbound).expect("Unbound FR analysable");
        // Table de référence Unbound (entièrement fiable) : nom normalisé -> National.
        let mut reference: std::collections::HashMap<String, u16> =
            std::collections::HashMap::new();
        for internal in 1..u.len() as u16 {
            if let Some(r) = u.resolve(internal) {
                if r.national_trusted {
                    reference
                        .entry(crate::species_names::normalize(&r.name))
                        .or_insert(r.national);
                }
            }
        }
        // Comparaison nom normalisé -> numéro des deux côtés, au-delà de 411,
        // pour les noms officiels (résolus par le nom) présents chez Unbound.
        // Les noms propres aux hacks (Fakemon « Manza! », « Sarmura! »…) sont
        // exclus : ils n'ont pas de numéro National officiel.
        let mut compares = 0u32;
        let mut desaccords = 0u32;
        for internal in (k.trusted_national_max() + 1)..k.len() as u16 {
            if let Some(r) = k.resolve(internal) {
                if !r.via_name {
                    continue;
                }
                let key = crate::species_names::normalize(&r.name);
                if let Some(&nat_unbound) = reference.get(&key) {
                    compares += 1;
                    if nat_unbound != r.national {
                        desaccords += 1;
                    }
                }
            }
        }
        assert!(
            compares >= 300,
            "seulement {compares} noms communs comparés"
        );
        assert_eq!(
            desaccords, 0,
            "{desaccords} désaccords avec la table d'Unbound"
        );
    }

    #[test]
    fn via_name_reste_faux_sur_les_index_fiables() {
        // Sur les ROM dont la table est fiable (vanilla, Unbound, Run & Bun),
        // via_name est toujours faux : aucun comportement ne change.
        let roms = [
            (
                "ROMP_TEST_ROM_FIRERED",
                "/home/noah/.local/share/Romp/roms/server-97a15947/gba/7/Pokémon Version Rouge Feu.gba",
                412,
                411,
            ),
            (
                "ROMP_TEST_ROM_UNBOUND",
                "/home/noah/.local/share/Romp/roms/server-97a15947/gba/39/Pokemon Unbound (FR).gba",
                1294,
                1293,
            ),
            (
                "ROMP_TEST_ROM_RUNBUN",
                "/home/noah/.cache/gba-direct/run-bun/game.gba",
                1234,
                1233,
            ),
            (
                "ROMP_TEST_ROM_RUNBUN_FR",
                "/home/noah/.local/share/Romp/roms/server-97a15947/gba/47/Pokémon Run & Bun FR.gba",
                1234,
                1233,
            ),
        ];
        for (env, chemin, attendu_len, attendu_trusted) in roms {
            let Some(rom) = rom_path(env, chemin) else {
                continue;
            };
            let sp = analyze(&rom).expect("ROM analysable");
            assert_eq!(sp.len(), attendu_len, "{chemin}");
            assert_eq!(sp.trusted_national_max(), attendu_trusted, "{chemin}");
            for internal in 1..sp.len() as u16 {
                if let Some(r) = sp.resolve(internal) {
                    assert!(!r.via_name, "{chemin} index {internal}");
                    if internal <= sp.trusted_national_max() {
                        assert!(r.national_trusted, "{chemin} index {internal}");
                    }
                }
            }
        }
    }

    #[test]
    fn rom_unbound_fr() {
        let Some(rom) = rom_path(
            "ROMP_TEST_ROM_UNBOUND",
            "/home/noah/.local/share/Romp/roms/server-97a15947/gba/39/Pokemon Unbound (FR).gba",
        ) else {
            return;
        };
        let sp = analyze(&rom).expect("Unbound FR analysable");
        assert_eq!(sp.resolve(246).unwrap().national, 246); // Embrylex
        assert_eq!(sp.resolve(252), None); // emplacement vide
        assert_eq!(sp.resolve(277).unwrap().national, 252); // Arcko
        assert_eq!(sp.resolve(386).unwrap().national, 313); // Muciole
        assert_eq!(sp.resolve(411).unwrap().national, 358);
        assert_eq!(sp.resolve(412), None);
        let g = sp.resolve(528).unwrap();
        assert_eq!(g.national, 475); // Gallame
        assert!(g.national_trusted);
        // Ancres concordantes : toute la table est fiable.
        assert_eq!(sp.trusted_national_max(), sp.len() as u16 - 1);
        assert!(sp.anchors().len() >= 3);
        assert!(sp.anchors().iter().all(|a| a.matches));
    }

    #[test]
    fn rom_run_and_bun() {
        let Some(rom) = rom_path(
            "ROMP_TEST_ROM_RUNBUN",
            "/home/noah/.cache/gba-direct/run-bun/game.gba",
        ) else {
            return;
        };
        let sp = analyze(&rom).expect("Run & Bun analysable");
        assert_eq!(sp.len(), 1234); // borné par la table des attaques (ptr 0x148)
        assert_eq!(sp.resolve(390).unwrap().national, 390); // Chimchar
        assert_eq!(sp.resolve(987).unwrap().national, 263);
        let r = sp.resolve(906).unwrap();
        assert_eq!((r.national, r.name.as_str()), (3, "Venusaur"));
        assert_eq!(sp.resolve(1234), None); // plus « Pound » en débordement
                                            // Ordre National + ancres concordantes : toute la table est fiable.
        assert_eq!(sp.trusted_national_max(), 1233);
        let g = sp.resolve(528).unwrap();
        assert_eq!(g.national, 528);
        assert!(g.national_trusted);
    }

    #[test]
    fn rom_run_and_bun_fr() {
        let Some(rom) = rom_path(
            "ROMP_TEST_ROM_RUNBUN_FR",
            "/home/noah/.local/share/Romp/roms/server-97a15947/gba/47/Pokémon Run & Bun FR.gba",
        ) else {
            return;
        };
        let sp = analyze(&rom).expect("Run & Bun FR analysable");
        // Entrée 317 a un remplissage sale après le 0xFF ("5c 13") : elle ne
        // doit pas tronquer la table (1234 entrées comme la version anglaise).
        assert_eq!(sp.len(), 1234);
        let r = sp.resolve(1).unwrap();
        assert_eq!((r.national, r.name.as_str()), (1, "Bulbizarre"));
        let r317 = sp.resolve(317).unwrap();
        assert_eq!(r317.name, "Avaltout"); // nom non vide malgré le remplissage sale
        assert!(r317.national_trusted);
        // 12 ancres concordantes (noms français) : toute la table est fiable.
        assert_eq!(sp.trusted_national_max(), 1233);
        assert_eq!(sp.anchors().len(), 12);
        assert!(sp.anchors().iter().all(|a| a.matches));
    }
}
