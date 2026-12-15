//! Fiches d'équipe en clair extraites des états mGBA de ROM hacks GBA (RAM réelle,
//! pas de contenu de ROM) : octet de compteur (0x02024029) suivi des 600 octets
//! de l'équipe (0x02024284), soit 601 octets par fixture.
//!
//! `runbun_equipes.bin` est d'un autre type : plage RAM 0x02023A90..0x02023F50
//! (adresse de base 0x0202_3A90, 1216 octets) extraite de l'état mGBA d'une
//! partie de Pokémon Run & Bun, couvrant le compteur et l'équipe du joueur
//! (0x02023A95 / 0x02023A98) et l'équipe adverse à +0x258 (0x02023CF0). Fiches
//! PK3 chiffrées standard, utilisée par les tests de romp-runner.

use romp_pkmem::gen3::{decode_party, looks_clear_pk3, pk3_from_clear, PK3_PARTY_SIZE};

const UNBOUND: &[u8] = include_bytes!("fixtures/unbound_equipe.bin");
const KANTO_REFORGED: &[u8] = include_bytes!("fixtures/kanto_reforged_equipe.bin");

struct Case {
    blob: &'static [u8],
    species: u16,
    level: u8,
    hp: u16,
    nick: &'static str,
}

const CASES: &[Case] = &[
    // Pokémon Unbound : Embrylex (246) niveau 10, PV 33/33, surnom « A ».
    Case {
        blob: UNBOUND,
        species: 246,
        level: 10,
        hp: 33,
        nick: "A",
    },
    // Kanto Reforged : Bulbizarre (1) niveau 5, PV 19/19, surnom « Bulbizarre ».
    Case {
        blob: KANTO_REFORGED,
        species: 1,
        level: 5,
        hp: 19,
        nick: "Bulbizarre",
    },
];

#[test]
fn fixtures_are_clear_pk3_party_zones() {
    for case in CASES {
        let blob = case.blob;
        let (species, level, hp, nick) = (case.species, case.level, case.hp, case.nick);
        assert_eq!(blob.len(), 1 + 6 * PK3_PARTY_SIZE);
        let count = blob[0];
        assert_eq!(count, 1);
        let record = &blob[1..1 + PK3_PARTY_SIZE];
        assert!(looks_clear_pk3(record));
        // La conversion produit un PK3 vanilla accepté par le décodeur existant.
        let converted = pk3_from_clear(record).unwrap();
        assert!(!looks_clear_pk3(&converted));
        let p = decode_party(&converted).unwrap();
        assert_eq!(p.species, species);
        assert_eq!(p.level, level);
        assert_eq!(p.current_hp, hp);
        assert_eq!(p.max_hp, hp);
        assert_eq!(p.nickname, nick);
    }
}
