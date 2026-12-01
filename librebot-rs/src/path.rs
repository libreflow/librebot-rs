//! Pathfinding A* sur la grille des blocs du monde.
//! Un nœud (x, y, z) désigne une position debout : solide en y-1, libre en y et y+1.

use crate::world::World;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

pub const MAX_EXPANSIONS: usize = 20_000;

type Node = (i32, i32, i32);

/// Clé ordonnée pour le tas : bits du coût f (toujours >= 0).
fn key(f: f64) -> u64 {
    debug_assert!(f.is_finite() && f >= 0.0);
    f.to_bits()
}

/// Cellule liquide (le bot ne nage pas : on évite de pathfinder dans l'eau/la lave).
fn is_liquid(world: &World, x: i32, y: i32, z: i32) -> bool {
    matches!(
        world
            .block_state(x, y, z)
            .map(crate::blocks_gen::block_name),
        Some("water") | Some("lava")
    )
}

pub fn walkable(world: &World, x: i32, y: i32, z: i32) -> bool {
    world.is_solid(x, y - 1, z)
        && !world.is_solid(x, y, z)
        && !world.is_solid(x, y + 1, z)
        && !is_liquid(world, x, y, z)
        && !is_liquid(world, x, y + 1, z)
}

/// Visite les voisins de `n` avec leur coût — zéro allocation (le A* en
/// produit jusqu'à `max_nodes` par appel, un Vec par nœud costait ~20k allocs).
fn neighbors(world: &World, n: Node, mut visit: impl FnMut(Node, f64)) {
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        let x = n.0 + dx;
        let z = n.2 + dz;
        if walkable(world, x, n.1, z) {
            visit((x, n.1, z), 1.0);
        }
        // Montée d'un bloc (marche + saut).
        if walkable(world, x, n.1 + 1, z)
            && !world.is_solid(n.0, n.1 + 1, n.2)
            && !world.is_solid(n.0, n.1 + 2, n.2)
        {
            visit((x, n.1 + 1, z), 1.6);
        }
        // Chutes jusqu'à 3 blocs. Les cellules intermédiaires doivent être libres
        // ET non liquides : on ne traverse pas une cascade d'eau ou de lave.
        for dy in 1..=3 {
            let y = n.1 - dy;
            if walkable(world, x, y, z)
                && (y + 1..n.1).all(|yy| !world.is_solid(x, yy, z) && !is_liquid(world, x, yy, z))
            {
                visit((x, y, z), 1.0 + 0.3 * dy as f64);
            }
        }
    }
}

/// Heuristique **admissible** (ne surestime jamais le vrai coût, donc l'A*
/// reste optimal) : chaque montée (1.6) couvre aussi un bloc horizontal ;
/// une chute coûte 1.0 + 0.3/bloc mais on ne compte que 0.3/bloc (sous-estime).
fn heuristic(n: Node, goal: Node) -> f64 {
    let dh = (n.0 - goal.0).abs() as f64 + (n.2 - goal.2).abs() as f64;
    let dy = goal.1 - n.1;
    if dy > 0 {
        1.6 * dy as f64 + (dh - dy as f64).max(0.0)
    } else if dy < 0 {
        dh + 0.3 * (-dy) as f64
    } else {
        dh
    }
}

/// Chemin du `start` (exclu) au `goal` (inclus). `None` si introuvable ou budget dépassé.
pub fn find_path(world: &World, start: Node, goal: Node, max_nodes: usize) -> Option<Vec<Node>> {
    if start == goal {
        return Some(Vec::new());
    }
    let mut open: BinaryHeap<Reverse<(u64, Node)>> = BinaryHeap::new();
    // g et parent fusionnés en une seule map : nœud -> (coût g, parent).
    let mut came: HashMap<Node, (f64, Option<Node>)> = HashMap::new();
    came.insert(start, (0.0, None));
    open.push(Reverse((key(heuristic(start, goal)), start)));
    let mut expanded = 0usize;

    while let Some(Reverse((_, current))) = open.pop() {
        if current == goal {
            let mut path = vec![goal];
            let mut c = goal;
            while let Some((_, Some(p))) = came.get(&c) {
                path.push(*p);
                c = *p;
            }
            path.reverse();
            path.remove(0);
            return Some(path);
        }
        expanded += 1;
        if expanded > max_nodes {
            return None;
        }
        let gc = came.get(&current).map(|e| e.0).unwrap_or(f64::INFINITY);
        neighbors(world, current, |nb, cost| {
            let t = gc + cost;
            if t < came.get(&nb).map(|e| e.0).unwrap_or(f64::INFINITY) {
                came.insert(nb, (t, Some(current)));
                let f = t + heuristic(nb, goal);
                open.push(Reverse((key(f), nb)));
            }
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{World, MIN_Y, SECTION_COUNT};

    /// Chunk minimal au format réel du protocole 767 (Data Array Length VarInt
    /// présent dans chaque conteneur paletted) : sol plat de stone en y=MIN_Y
    /// (section 0), air ailleurs.
    fn chunk_sol_plat(cx: i32, cz: i32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&cx.to_be_bytes());
        body.extend_from_slice(&cz.to_be_bytes());
        body.push(0x0a);
        body.push(0x00);
        let mut sections = Vec::new();
        for s in 0..SECTION_COUNT {
            sections.extend_from_slice(&0u16.to_be_bytes());
            if s == 0 {
                // bits=4, palette [air, stone] : les 16 premiers longs = 0x1111…
                // → seule la couche y=MIN_Y (idx 0..255) est en stone.
                sections.push(4u8);
                crate::protocol::write_varint(2, &mut sections);
                crate::protocol::write_varint(0, &mut sections);
                crate::protocol::write_varint(1, &mut sections);
                crate::protocol::write_varint(256, &mut sections); // Data Array Length (767)
                for long in 0..256u32 {
                    let v: u64 = if long < 16 { 0x1111111111111111 } else { 0 };
                    sections.extend_from_slice(&v.to_be_bytes());
                }
            } else {
                // single air (767) : bits=0, valeur 0, Data Array Length = 0
                sections.push(0x00);
                crate::protocol::write_varint(0, &mut sections);
                crate::protocol::write_varint(0, &mut sections);
            }
            // biome : single air (format 767)
            sections.push(0x00);
            crate::protocol::write_varint(0, &mut sections);
            crate::protocol::write_varint(0, &mut sections);
        }
        crate::protocol::write_varint(sections.len() as i32, &mut body);
        body.extend_from_slice(&sections);
        body
    }

    fn monde_plat() -> World {
        let mut w = World::new();
        for cx in -3..=3 {
            for cz in -3..=3 {
                w.apply_map_chunk(&chunk_sol_plat(cx, cz)).unwrap();
            }
        }
        w
    }

    #[test]
    fn chemin_droit_optimal_sur_plat() {
        let w = monde_plat();
        let sol = MIN_Y + 1;
        let path = find_path(&w, (0, sol, 0), (5, sol, 0), 30_000).unwrap();
        assert_eq!(path.len(), 5, "5 blocs à plat = 5 étapes de coût 1.0");
        assert_eq!(*path.last().unwrap(), (5, sol, 0));
    }

    /// Régression : une chute de 3 blocs ne doit pas traverser une cellule
    /// liquide intermédiaire (cascade d'eau entre deux niveaux).
    #[test]
    fn chute_ne_traverse_pas_l_eau() {
        // Un seul chunk chargé : sol plat en MIN_Y, pilier de 3 blocs en x=0
        // (toute la rangée Z), cascade d'eau en (1, MIN_Y+3, z) pour tout z.
        let mut w = World::new();
        w.apply_map_chunk(&chunk_sol_plat(0, 0)).unwrap();
        let stone = crate::blocks_gen::block_state_by_name("stone").unwrap();
        let water = crate::blocks_gen::block_state_by_name("water").unwrap();
        for z in 0..16i32 {
            for dy in 1..=3i32 {
                assert!(w.set_block_state(0, MIN_Y + dy, z, stone));
            }
            assert!(w.set_block_state(1, MIN_Y + 3, z, water));
        }
        let start = (0, MIN_Y + 4, 0);
        let goal = (3, MIN_Y + 1, 0);
        assert!(walkable(&w, start.0, start.1, start.2));
        assert!(walkable(&w, goal.0, goal.1, goal.2));
        // La seule descente possible (chute de 3 en x=1) passe par l'eau :
        // aucun chemin ne doit exister.
        assert_eq!(
            find_path(&w, start, goal, 30_000),
            None,
            "une chute ne doit pas traverser la cascade d'eau"
        );
        // Contrôle : sans eau, le chemin existe et emprunte bien la chute de 3
        // (le nœud de départ est exclu du chemin retourné : on le rajoute).
        for z in 0..16i32 {
            assert!(w.set_block_state(1, MIN_Y + 3, z, 0)); // air
        }
        let chemin = find_path(&w, start, goal, 30_000).expect("chemin attendu sans eau");
        assert_eq!(*chemin.last().unwrap(), goal);
        let mut complet = vec![start];
        complet.extend_from_slice(&chemin);
        assert!(
            complet.windows(2).any(|w2| w2[0].1 - w2[1].1 == 3),
            "le chemin doit emprunter la chute de 3 blocs : {complet:?}"
        );
    }

    #[test]
    fn heuristique_admissible() {
        // h(n) <= coût(n→n') + h(n') pour chaque mouvement autorisé, quel que
        // soit le goal (y compris en contrebas, là où l'ancienne heuristique
        // en 1.1*|dy| surestimait le coût réel d'une chute).
        for goal in [(10, 70, -4), (0, 61, 0), (5, 64, 5), (0, 64, 0)] {
            for n in [(0, 64, 0), (10, 70, -4), (3, 80, 7), (10, 60, -4), goal] {
                let h = heuristic(n, goal);
                let check = |np: Node, cost: f64| {
                    assert!(
                        h <= cost + heuristic(np, goal) + 1e-9,
                        "non admissible: h({n:?})={h} > coût {cost} + h({np:?}) (goal {goal:?})"
                    );
                };
                for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    check((n.0 + dx, n.1, n.2 + dz), 1.0); // plat
                    check((n.0 + dx, n.1 + 1, n.2 + dz), 1.6); // montée
                }
                for dy in 1..=3 {
                    check((n.0 + 1, n.1 - dy, n.2), 1.0 + 0.3 * dy as f64); // chute
                }
            }
        }
    }
}
