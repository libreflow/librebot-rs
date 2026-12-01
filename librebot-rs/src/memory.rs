//! Mémoire persistante du bot + apprentissage inter-sessions (`memory.json`).
//!
//! Trois formes de connaissance apprise, persistées entre les runs :
//! - **Blocs mémorisés** : positions de blocs intéressants déjà trouvés
//!   (`find_block` consulte la mémoire avant de balayer les chunks).
//! - **Chemins appris** : pour un (départ → objectif), les waypoints qui ont
//!   fonctionné, avec un score succès/échec (`goto` les réutilise tant qu'ils
//!   restent valides, et ne re-lance pas l'A* à chaque fois).
//! - **Efficacité de minage** : durée réelle observée par (bloc, outil) ;
//!   `best_tool` en déduit l'outil le plus rapide/fiable pour chaque bloc.
//!
//! Tout est borné en taille (plafonds) pour éviter une croissance infinie du
//! fichier, et sérialisé via le mini-JSON maison (`crate::json`, zéro dep).
//!
//! Le fichier `memory.json` est lu/écrit **à côté de l'exécutable**
//! (`std::env::current_exe`), et non relatif au répertoire courant (CWD) :
//! le bot retrouve ainsi sa mémoire quel que soit d'où il est lancé.

use crate::json::Json;
use std::collections::HashMap;
use std::path::Path;

pub const MEMORY_FILE: &str = "memory.json";
pub const MEMORY_VERSION: i64 = 1;
const MAX_POSITIONS_PER_BLOCK: usize = 64;
const MAX_PATHS: usize = 256;
const MAX_MINING_BLOCKS: usize = 128;

/// Statistiques d'apprentissage pour un (bloc, outil) donné.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ToolStats {
    pub samples: u32,
    pub total_ticks: u64,
    pub failures: u32,
}

impl ToolStats {
    pub fn record_success(&mut self, ticks: u64) {
        self.samples += 1;
        self.total_ticks += ticks;
    }
    pub fn record_failure(&mut self) {
        self.failures += 1;
    }
    /// Durée moyenne réelle (ticks) d'un minage réussi avec cet outil.
    pub fn avg_ticks(&self) -> Option<f64> {
        (self.samples > 0).then(|| self.total_ticks as f64 / self.samples as f64)
    }
    /// Score d'autant plus PETIT que l'outil est bon : moyenne pénalisée par
    /// les échecs (un outil rapide mais peu fiable perd des points).
    pub fn score(&self) -> f64 {
        self.avg_ticks().unwrap_or(f64::MAX) * (1.0 + self.failures as f64 * 0.5)
    }
    fn to_json(self) -> Json {
        Json::obj(vec![
            ("samples".into(), Json::int(self.samples as i64)),
            ("total_ticks".into(), Json::int(self.total_ticks as i64)),
            ("failures".into(), Json::int(self.failures as i64)),
        ])
    }
    fn from_json(v: &Json) -> Option<ToolStats> {
        Some(ToolStats {
            samples: v.get("samples")?.as_i64()? as u32,
            total_ticks: v.get("total_ticks")?.as_i64()? as u64,
            failures: v.get("failures")?.as_i64()? as u32,
        })
    }
}

/// Chemin appris entre deux positions, avec son score de fiabilité.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PathMemory {
    pub waypoints: Vec<(i32, i32, i32)>,
    pub successes: u32,
    pub failures: u32,
}

impl PathMemory {
    /// > 0 tant que le chemin réussit plus souvent qu'il n'échoue.
    pub fn score(&self) -> i64 {
        self.successes as i64 - self.failures as i64
    }
    fn to_json(&self) -> Json {
        Json::obj(vec![
            (
                "waypoints".into(),
                Json::arr(
                    self.waypoints
                        .iter()
                        .map(|&(x, y, z)| {
                            Json::arr(vec![
                                Json::int(x as i64),
                                Json::int(y as i64),
                                Json::int(z as i64),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("successes".into(), Json::int(self.successes as i64)),
            ("failures".into(), Json::int(self.failures as i64)),
        ])
    }
    fn from_json(v: &Json) -> Option<PathMemory> {
        let mut waypoints = Vec::new();
        for w in v.get("waypoints")?.as_arr()? {
            let a = w.as_arr()?;
            if a.len() == 3 {
                waypoints.push((
                    a[0].as_i64()? as i32,
                    a[1].as_i64()? as i32,
                    a[2].as_i64()? as i32,
                ));
            }
        }
        Some(PathMemory {
            waypoints,
            successes: v.get("successes")?.as_i64()? as u32,
            failures: v.get("failures")?.as_i64()? as u32,
        })
    }
}

/// Mémoire complète du bot, persistée dans `memory.json`.
#[derive(Debug, Clone, Default)]
pub struct Memory {
    /// Positions mémorisées par nom de bloc (borné par bloc).
    pub blocks: HashMap<String, Vec<(i32, i32, i32)>>,
    /// Chemins appris : clé "sx,sy,sz>gx,gy,gz" → waypoints + score.
    pub paths: HashMap<String, PathMemory>,
    /// Apprentissage minage : bloc → outil → stats.
    pub mining: HashMap<String, HashMap<String, ToolStats>>,
    /// Compteurs globaux (affichage / debug).
    pub blocks_learned: u64,
    pub paths_learned: u64,
    pub mining_samples: u64,
}

pub type Pos = (i32, i32, i32);

pub fn path_key(start: Pos, goal: Pos) -> String {
    format!(
        "{},{},{}>{},{},{}",
        start.0, start.1, start.2, goal.0, goal.1, goal.2
    )
}

fn dist2(a: Pos, b: Pos) -> i64 {
    let dx = (a.0 - b.0) as i64;
    let dy = (a.1 - b.1) as i64;
    let dz = (a.2 - b.2) as i64;
    dx * dx + dy * dy + dz * dz
}

impl Memory {
    pub fn new() -> Self {
        Self::default()
    }

    // ---- Blocs mémorisés ----

    /// Mémorise la position d'un bloc (dédupliqué, borné à MAX_POSITIONS_PER_BLOCK).
    pub fn remember_block(&mut self, name: &str, pos: Pos) {
        let list = self.blocks.entry(name.to_string()).or_default();
        if list.contains(&pos) {
            return;
        }
        if list.len() >= MAX_POSITIONS_PER_BLOCK {
            list.remove(0); // FIFO : on lâche la plus ancienne
        }
        list.push(pos);
        self.blocks_learned += 1;
    }

    /// Oublie une position (bloc cassé / plus là).
    pub fn forget_block(&mut self, name: &str, pos: Pos) {
        if let Some(list) = self.blocks.get_mut(name) {
            list.retain(|&p| p != pos);
            if list.is_empty() {
                self.blocks.remove(name);
            }
        }
    }

    /// Position mémorisée la plus proche de `from` pour ce bloc.
    pub fn nearest_known_block(&self, name: &str, from: Pos) -> Option<Pos> {
        self.blocks
            .get(name)?
            .iter()
            .copied()
            .min_by_key(|&p| dist2(p, from))
    }

    // ---- Chemins appris ----

    /// Enregistre un trajet réussi (appelé quand le bot atteint son objectif).
    /// Un trajet de longueur 0 (start == goal, chemin vide) n'apprend rien.
    pub fn record_path(&mut self, start: Pos, goal: Pos, waypoints: &[Pos]) {
        if start == goal {
            return;
        }
        let key = path_key(start, goal);
        let new = !self.paths.contains_key(&key);
        let e = self.paths.entry(key).or_default();
        e.successes += 1;
        if !waypoints.is_empty() {
            e.waypoints = waypoints.to_vec();
        }
        if new {
            self.paths_learned += 1;
            self.evict_worst_path_if_full();
        }
    }

    /// Enregistre un échec sur un trajet (chemin invalide ou jamais arrivé).
    pub fn record_path_failure(&mut self, start: Pos, goal: Pos) {
        let key = path_key(start, goal);
        if let Some(e) = self.paths.get_mut(&key) {
            e.failures += 1;
        }
    }

    /// Chemin appris réutilisable : uniquement si son score est strictement
    /// positif (plus de succès que d'échecs).
    pub fn learned_path(&self, start: Pos, goal: Pos) -> Option<&PathMemory> {
        self.paths
            .get(&path_key(start, goal))
            .filter(|p| p.score() > 0)
    }

    fn evict_worst_path_if_full(&mut self) {
        if self.paths.len() <= MAX_PATHS {
            return;
        }
        if let Some(k) = self
            .paths
            .iter()
            .min_by_key(|(_, p)| p.score())
            .map(|(k, _)| k.clone())
        {
            self.paths.remove(&k);
        }
    }

    // ---- Apprentissage du minage ----

    /// Un bloc a été cassé en `ticks` avec `tool` : affiner la connaissance.
    pub fn record_mining(&mut self, block: &str, tool: &str, ticks: u64) {
        let tools = self.mining.entry(block.to_string()).or_default();
        if tools.len() >= 8 && !tools.contains_key(tool) {
            // Trop d'outils testés pour ce bloc : lâcher le pire.
            if let Some(worst) = tools
                .iter()
                .min_by(|a, b| {
                    a.1.score()
                        .partial_cmp(&b.1.score())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(k, _)| k.clone())
            {
                tools.remove(&worst);
            }
        }
        tools
            .entry(tool.to_string())
            .or_default()
            .record_success(ticks);
        self.mining_samples += 1;
        if self.mining.len() > MAX_MINING_BLOCKS {
            if let Some(worst) = self
                .mining
                .iter()
                .min_by_key(|(_, m)| m.values().map(|t| t.score()).fold(f64::MAX, f64::min) as i64)
                .map(|(k, _)| k.clone())
            {
                self.mining.remove(&worst);
            }
        }
    }

    /// Le minage d'un bloc avec `tool` a échoué.
    pub fn record_mining_failure(&mut self, block: &str, tool: &str) {
        self.mining
            .entry(block.to_string())
            .or_default()
            .entry(tool.to_string())
            .or_default()
            .record_failure();
    }

    /// Meilleur outil appris pour un bloc : score minimal parmi ceux qui ont
    /// au moins un succès. Retourne (outil, durée moyenne en ticks).
    pub fn best_tool(&self, block: &str) -> Option<(&str, f64)> {
        let tools = self.mining.get(block)?;
        tools
            .iter()
            .filter(|(_, t)| t.samples > 0)
            .min_by(|a, b| {
                a.1.score()
                    .partial_cmp(&b.1.score())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .and_then(|(name, t)| t.avg_ticks().map(|avg| (name.as_str(), avg)))
    }

    pub fn avg_mining_ticks(&self, block: &str, tool: &str) -> Option<f64> {
        self.mining.get(block)?.get(tool)?.avg_ticks()
    }

    // ---- Persistance JSON ----

    pub fn to_json(&self) -> Json {
        let blocks = Json::obj(
            self.blocks
                .iter()
                .map(|(name, list)| {
                    (
                        name.clone(),
                        Json::arr(
                            list.iter()
                                .map(|&(x, y, z)| {
                                    Json::arr(vec![
                                        Json::int(x as i64),
                                        Json::int(y as i64),
                                        Json::int(z as i64),
                                    ])
                                })
                                .collect(),
                        ),
                    )
                })
                .collect(),
        );
        let paths = Json::obj(
            self.paths
                .iter()
                .map(|(k, p)| (k.clone(), p.to_json()))
                .collect(),
        );
        let mining = Json::obj(
            self.mining
                .iter()
                .map(|(block, tools)| {
                    (
                        block.clone(),
                        Json::obj(
                            tools
                                .iter()
                                .map(|(tool, t)| (tool.clone(), t.to_json()))
                                .collect(),
                        ),
                    )
                })
                .collect(),
        );
        Json::obj(vec![
            ("version".into(), Json::int(MEMORY_VERSION)),
            ("blocks".into(), blocks),
            ("paths".into(), paths),
            ("mining".into(), mining),
            (
                "stats".into(),
                Json::obj(vec![
                    (
                        "blocks_learned".into(),
                        Json::int(self.blocks_learned as i64),
                    ),
                    ("paths_learned".into(), Json::int(self.paths_learned as i64)),
                    (
                        "mining_samples".into(),
                        Json::int(self.mining_samples as i64),
                    ),
                ]),
            ),
        ])
    }

    /// Reconstruit depuis du JSON ; tolérant (champs manquants/invalides ignorés).
    pub fn from_json(v: &Json) -> Memory {
        let mut m = Memory::new();
        if let Some(Json::Obj(entries)) = v.get("blocks") {
            for (name, list) in entries {
                if let Some(arr) = list.as_arr() {
                    let positions: Vec<Pos> = arr
                        .iter()
                        .filter_map(|p| {
                            let a = p.as_arr()?;
                            Some((
                                a.first()?.as_i64()? as i32,
                                a.get(1)?.as_i64()? as i32,
                                a.get(2)?.as_i64()? as i32,
                            ))
                        })
                        .collect();
                    if !positions.is_empty() {
                        m.blocks.insert(name.clone(), positions);
                    }
                }
            }
        }
        if let Some(Json::Obj(entries)) = v.get("paths") {
            for (k, p) in entries {
                if let Some(pm) = PathMemory::from_json(p) {
                    m.paths.insert(k.clone(), pm);
                }
            }
        }
        if let Some(Json::Obj(blocks)) = v.get("mining") {
            for (block, tools) in blocks {
                if let Json::Obj(entries) = tools {
                    let mut map = HashMap::new();
                    for (tool, t) in entries {
                        if let Some(ts) = ToolStats::from_json(t) {
                            map.insert(tool.clone(), ts);
                        }
                    }
                    if !map.is_empty() {
                        m.mining.insert(block.clone(), map);
                    }
                }
            }
        }
        if let Some(stats) = v.get("stats") {
            m.blocks_learned = stats
                .get("blocks_learned")
                .and_then(|x| x.as_i64())
                .unwrap_or(0) as u64;
            m.paths_learned = stats
                .get("paths_learned")
                .and_then(|x| x.as_i64())
                .unwrap_or(0) as u64;
            m.mining_samples = stats
                .get("mining_samples")
                .and_then(|x| x.as_i64())
                .unwrap_or(0) as u64;
        }
        m
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_json().to_string() + "\n")
    }

    /// Charge depuis un fichier ; fichier absent ou illisible → mémoire vierge.
    pub fn load_from(path: &Path) -> Memory {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Memory::new();
        };
        match Json::parse(&raw) {
            Ok(v) => Memory::from_json(&v),
            Err(e) => {
                eprintln!("[memory] {path:?} illisible ({e}), mémoire neuve");
                Memory::new()
            }
        }
    }

    pub fn save_to_file(&self) {
        if let Err(e) = self.save_to(&default_memory_path()) {
            eprintln!("[memory] sauvegarde impossible : {e}");
        }
    }

    pub fn load_from_file() -> Memory {
        Memory::load_from(&default_memory_path())
    }
}

/// Chemin effectif de `memory.json` : à côté de l'exécutable quand on peut le
/// déterminer (`std::env::current_exe`), sinon relatif au CWD (fallback).
/// Ainsi le bot retrouve sa mémoire quel que soit le répertoire de lancement.
fn default_memory_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()))
        .map(|dir| dir.join(MEMORY_FILE))
        .unwrap_or_else(|| std::path::PathBuf::from(MEMORY_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    /// Compteur pour des répertoires temporaires uniques (l'horloge Windows a
    /// une résolution d'environ 15 ms : pid + timestamp seul serait flaky).
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn remember_nearest_forget() {
        let mut m = Memory::new();
        m.remember_block("oak_log", (10, 64, 0));
        m.remember_block("oak_log", (100, 64, 0));
        m.remember_block("oak_log", (10, 64, 0)); // doublon ignoré
        assert_eq!(m.blocks["oak_log"].len(), 2);
        assert_eq!(
            m.nearest_known_block("oak_log", (12, 64, 2)),
            Some((10, 64, 0))
        );
        assert_eq!(m.nearest_known_block("birch_log", (0, 0, 0)), None);
        m.forget_block("oak_log", (10, 64, 0));
        assert_eq!(
            m.nearest_known_block("oak_log", (0, 64, 0)),
            Some((100, 64, 0))
        );
        m.forget_block("oak_log", (100, 64, 0));
        assert!(
            !m.blocks.contains_key("oak_log"),
            "liste vide = entrée supprimée"
        );
        assert_eq!(m.blocks_learned, 2);
    }

    #[test]
    fn remember_borne_par_plafond() {
        let mut m = Memory::new();
        for i in 0..(MAX_POSITIONS_PER_BLOCK as i32 + 10) {
            m.remember_block("stone", (i, 0, 0));
        }
        assert_eq!(m.blocks["stone"].len(), MAX_POSITIONS_PER_BLOCK);
        // FIFO : les 10 premières ont été lâchées.
        assert_eq!(m.blocks["stone"][0], (10, 0, 0));
    }

    #[test]
    fn path_learned_score_et_eviction() {
        let mut m = Memory::new();
        let s = (0, 64, 0);
        let g = (10, 64, 0);
        assert!(m.learned_path(s, g).is_none());
        m.record_path(s, g, &[(1, 64, 0), (2, 64, 0)]);
        let p = m.learned_path(s, g).unwrap();
        assert_eq!(p.waypoints, vec![(1, 64, 0), (2, 64, 0)]);
        assert_eq!(p.successes, 1);
        // Un échec puis deux succès => score positif
        m.record_path_failure(s, g);
        m.record_path(s, g, &[]);
        assert_eq!(m.learned_path(s, g).unwrap().score(), 1);
        // Plus d'échecs que de succès => plus réutilisable
        m.record_path_failure(s, g);
        m.record_path_failure(s, g);
        assert!(m.learned_path(s, g).is_none(), "score <= 0 = on oublie");
        // Plafond : remplir au-delà de MAX_PATHS, le pire score est expulsé.
        let mut m2 = Memory::new();
        for i in 0..(MAX_PATHS as i32 + 20) {
            m2.record_path((i, 0, 0), (i + 1, 0, 0), &[(i, 0, 0)]);
        }
        assert!(m2.paths.len() <= MAX_PATHS);
    }

    #[test]
    fn mining_best_tool_apprend() {
        let mut m = Memory::new();
        m.record_mining("stone", "hand", 100);
        m.record_mining("stone", "hand", 120);
        m.record_mining("stone", "wooden_pickaxe", 20);
        m.record_mining("stone", "wooden_pickaxe", 24);
        m.record_mining("stone", "iron_pickaxe", 30);
        for _ in 0..3 {
            m.record_mining_failure("stone", "iron_pickaxe"); // peu fiable
        }
        let (tool, avg) = m.best_tool("stone").unwrap();
        assert_eq!(
            tool, "wooden_pickaxe",
            "iron pénalisé par ses échecs (30 × (1+3×0,5) = 75), hand trop lent (110)"
        );
        assert!((avg - 22.0).abs() < 1e-9);
        // Un outil rapide ET fiable devient le meilleur (autre bloc).
        m.record_mining("obsidian", "diamond_pickaxe", 10);
        m.record_mining("obsidian", "diamond_pickaxe", 12);
        m.record_mining("obsidian", "wooden_pickaxe", 400);
        assert_eq!(m.best_tool("obsidian").unwrap().0, "diamond_pickaxe");
        assert_eq!(m.avg_mining_ticks("stone", "hand"), Some(110.0));
        assert!(m.best_tool("bedrock").is_none());
        assert_eq!(m.mining_samples, 8);
        // Un outil jamais essayé n'apparaît pas ; un outil sans succès non plus.
        m.record_mining_failure("stone", "stick");
        assert_eq!(m.best_tool("stone").unwrap().0, "wooden_pickaxe");
    }

    #[test]
    fn json_roundtrip_complet() {
        let mut m = Memory::new();
        m.remember_block("iron_ore", (5, -20, 33));
        m.remember_block("iron_ore", (-7, 12, 0));
        m.record_path((0, 64, 0), (8, 64, 0), &[(2, 64, 0), (4, 64, 0)]);
        m.record_mining("stone", "wooden_pickaxe", 42);
        m.record_mining_failure("stone", "hand");
        let s = m.to_json().to_string();
        let back = Memory::from_json(&Json::parse(&s).unwrap());
        assert_eq!(back.blocks, m.blocks);
        assert_eq!(back.paths, m.paths);
        assert_eq!(back.mining, m.mining);
        assert_eq!(back.blocks_learned, m.blocks_learned);
        assert_eq!(back.paths_learned, m.paths_learned);
        assert_eq!(back.mining_samples, m.mining_samples);
    }

    #[test]
    fn load_from_fichier_absent_ou_casse() {
        let dir = std::env::temp_dir().join(format!(
            "librebot-mem-test-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("absent.json");
        assert_eq!(Memory::load_from(&missing).blocks.len(), 0);
        let garbage = dir.join("garbage.json");
        std::fs::write(&garbage, "{pas du json").unwrap();
        assert_eq!(Memory::load_from(&garbage).paths.len(), 0);
        // Fichier valide mais schéma partiel : tolérant.
        let partial = dir.join("partial.json");
        std::fs::write(
            &partial,
            r#"{"blocks": {"stone": [[1,2,3], "x"]}, "inconnu": 42}"#,
        )
        .unwrap();
        let m = Memory::load_from(&partial);
        assert_eq!(m.blocks.get("stone"), Some(&vec![(1, 2, 3)]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_zero_length_ignore() {
        // Un trajet start == goal (chemin vide) ne doit rien apprendre.
        let mut m = Memory::new();
        m.record_path((5, 64, 5), (5, 64, 5), &[]);
        m.record_path((5, 64, 5), (5, 64, 5), &[(5, 64, 5)]);
        assert!(m.paths.is_empty());
        assert_eq!(m.paths_learned, 0);
        // Un vrai trajet est bien enregistré.
        m.record_path((5, 64, 5), (8, 64, 5), &[(6, 64, 5)]);
        assert_eq!(m.paths.len(), 1);
    }

    #[test]
    fn memory_file_path_relatif_a_l_executable() {
        let p = default_memory_path();
        assert!(
            p.ends_with(MEMORY_FILE),
            "le fichier s'appelle {MEMORY_FILE}"
        );
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            p.parent(),
            exe.parent(),
            "memory.json est à côté de l'exécutable, pas relatif au CWD"
        );
    }

    #[test]
    fn save_load_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "librebot-mem-io-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("memory.json");
        let mut m = Memory::new();
        m.remember_block("diamond_ore", (1, -59, 2));
        m.record_path((0, 0, 0), (3, 0, 3), &[(1, 0, 1)]);
        m.record_mining("diamond_ore", "iron_pickaxe", 30);
        m.save_to(&f).unwrap();
        let back = Memory::load_from(&f);
        assert_eq!(back.blocks, m.blocks);
        assert_eq!(back.paths, m.paths);
        assert_eq!(back.mining, m.mining);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
