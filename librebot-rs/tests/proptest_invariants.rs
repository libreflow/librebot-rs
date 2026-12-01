//! Tests de propriétés (proptest) sur les invariants du projet :
//! - sérialisation protocole : round-trip varint / position / string quels que
//!   soient les octets (bornes du protocole incluses),
//! - parser NBT : aucune entrée aléatoire ne doit provoquer de panic,
//! - pathfinding : un chemin retourné est toujours valide (nœuds traversables,
//!   pas adjacents, se termine au goal).

mod common;

use common::{floor_chunk_body, floor_chunk_body_at};
use librebot_rs::protocol::{decode_varint, write_position, write_string, write_varint, Body};
use librebot_rs::world::{World, MIN_Y};
use librebot_rs::{nbt, path};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn varint_roundtrip(v in any::<i32>()) {
        let mut buf = Vec::new();
        write_varint(v, &mut buf);
        prop_assert_eq!(buf.len(), librebot_rs::protocol::varint_len(v));
        prop_assert!(!buf.is_empty() && buf.len() <= 5);
        let mut slice: &[u8] = &buf;
        prop_assert_eq!(decode_varint(&mut slice), v);
        prop_assert!(slice.is_empty(), "tout le buffer doit être consommé");
    }

    #[test]
    fn position_roundtrip(
        // Protocole vanilla : x/z signés 26 bits (±2^25), y signé 12 bits (±2^11).
        x in -33_554_432i32..=33_554_431,
        y in -2048i32..=2047,
        z in -33_554_432i32..=33_554_431,
    ) {
        let mut buf = Vec::new();
        write_position(x, y, z, &mut buf);
        prop_assert_eq!(buf.len(), 8);
        let mut b = Body(&buf);
        prop_assert_eq!(b.position(), (x, y, z));
    }

    #[test]
    fn string_roundtrip(s in any::<String>()) {
        // write_string encode la longueur en VarInt : aucune limite u16.
        let mut buf = Vec::new();
        write_string(&s, &mut buf);
        let mut b = Body(&buf);
        prop_assert_eq!(b.string(), s);
        prop_assert!(b.rest().is_empty());
    }

    #[test]
    fn nbt_parse_ne_panique_jamais(data in proptest::collection::vec(any::<u8>(), 0..512)) {
        // Un parser réseau/NBT ne doit JAMAIS paniquer, quelle que soit l'entrée.
        let mut slice: &[u8] = &data;
        let _ = nbt::parse(&mut slice);
    }

    #[test]
    fn nbt_text_ne_panique_pas_sur_parse_ok(data in proptest::collection::vec(any::<u8>(), 0..512)) {
        let mut slice: &[u8] = &data;
        if let Some(n) = nbt::parse(&mut slice) {
            let _ = nbt::text(&n);
        }
    }

    #[test]
    fn chemin_toujours_valide(dx in -8..8i32, dz in -8..8i32) {
        // Monde plat : sol de stone à MIN_Y via chunks mock (floor_chunk_body).
        let mut w = World::new();
        for cx in -3..=3 {
            for cz in -3..=3 {
                w.apply_map_chunk(&floor_chunk_body(cx, cz, None)).unwrap();
            }
        }
        let sol = MIN_Y + 1;
        let start = (0i32, sol, 0i32);
        let goal = (dx, sol, dz);
        if start == goal {
            // start == goal : chemin vide (ou None) accepté, jamais de panic.
            return Ok(());
        }
        if let Some(chemin) = path::find_path(&w, start, goal, 30_000) {
            // Contrat de find_path : le nœud de départ est EXCLU du chemin
            // (le bot y est déjà) ; le chemin finit au goal, chaque nœud est
            // traversable et chaque pas est adjacent au précédent (start inclus).
            // Contrat réel de `neighbors` : |Δx| <= 1, |Δz| <= 1 et |Δy| <= 3
            // (les chutes jusqu'à 3 blocs sont autorisées).
            prop_assert!(!chemin.is_empty());
            prop_assert_eq!(*chemin.last().unwrap(), goal);
            let mut prev = start;
            for n in &chemin {
                prop_assert!(
                    (prev.0 - n.0).abs() <= 1 && (prev.2 - n.2).abs() <= 1,
                    "saut non adjacent dans le chemin : {prev:?} → {n:?}"
                );
                prop_assert!(
                    (prev.1 - n.1).abs() <= 3,
                    "dénivelé > 3 blocs dans le chemin : {prev:?} → {n:?}"
                );
                prop_assert!(
                    path::walkable(&w, n.0, n.1, n.2),
                    "nœud non traversable dans le chemin : {n:?}"
                );
                prev = *n;
            }
        } else {
            // Sur un sol plat dégagé, un chemin existe toujours : None = bug.
            prop_assert!(false, "aucun chemin trouvé sur sol plat vers ({dx}, {sol}, {dz})");
        }
    }

    #[test]
    fn chemin_en_falaise_reste_walkable(h in 1..=3i32, gx in -8..=-2i32, gz in -8..8i32) {
        // Monde en falaise (floor_chunk_body_at avec dénivelé) : sol à MIN_Y+h
        // pour cx >= 0, sol à MIN_Y pour cx < 0. La marche haute vers la basse
        // n'est possible que par une chute de h <= 3 blocs.
        let mut w = World::new();
        for cx in -3..=3 {
            for cz in -3..=3 {
                let floor_y = if cx >= 0 { h } else { 0 };
                w.apply_map_chunk(&floor_chunk_body_at(cx, cz, None, floor_y))
                    .unwrap();
            }
        }
        let start = (2i32, MIN_Y + h + 1, 0i32);
        let goal = (gx, MIN_Y + 1, gz);
        prop_assert!(path::walkable(&w, start.0, start.1, start.2));
        prop_assert!(path::walkable(&w, goal.0, goal.1, goal.2));
        // Un chemin existe toujours (chute de h <= 3 en bord de falaise) :
        // None = bug.
        let Some(chemin) = path::find_path(&w, start, goal, 30_000) else {
            prop_assert!(false, "aucun chemin en falaise h={h} de {start:?} vers {goal:?}");
            return Ok(());
        };
        prop_assert!(!chemin.is_empty());
        prop_assert_eq!(*chemin.last().unwrap(), goal);
        let mut prev = start;
        for n in &chemin {
            prop_assert!(
                (prev.0 - n.0).abs() <= 1 && (prev.2 - n.2).abs() <= 1,
                "saut non adjacent dans le chemin : {prev:?} → {n:?}"
            );
            prop_assert!(
                (prev.1 - n.1).abs() <= 3,
                "dénivelé > 3 blocs dans le chemin : {prev:?} → {n:?}"
            );
            prop_assert!(
                path::walkable(&w, n.0, n.1, n.2),
                "nœud non traversable dans le chemin en falaise : {n:?}"
            );
            prev = *n;
        }
    }
}
