//! Monde : réception des chunks (palets compacts) et interrogation des blocs.
//!
//! # Lazy loading des sections
//! Les sections d'un chunk arrivent sous forme d'octets bruts (paletted compact)
//! dans le paquet `map_chunk`. Au lieu de tout décoder à la réception (24
//! sections × ~4 Ko par chunk, la plupart de l'air), on ne retient que les
//! **octets bruts** (~2 Ko, 2 octets pour une section d'air uniforme) et on
//! décode une section en `Paletted` uniquement au **premier accès** à un bloc.
//! Les sections décodées vivent dans un **cache LRU borné** (384 sections) :
//! au-delà, la moins récemment utilisée est simplement lâchée — les octets
//! bruts restant la source de vérité, aucune ré-écriture n'est nécessaire.
//! `set_block_state` matérialise la section, la ré-encode en brut (15 bits
//! directs) et met le cache à jour : le brut reste toujours à jour.

use crate::blocks_gen;
use crate::protocol::{decode_varint, write_varint, Body};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

pub const MIN_Y: i32 = -64;
pub const WORLD_HEIGHT: i32 = 384;
pub const SECTION_COUNT: usize = 24;
const SECTION_VOLUME: usize = 16 * 16 * 16;

/// Nombre maximal de sections décodées conservées en mémoire (~384 × 4 Ko ≈ 1,5 Mo).
pub const DECODED_CACHE_CAP: usize = 384;

/// Conteneur paletted d'une section (blocs ou biomes).
#[derive(Clone)]
pub struct Paletted {
    palette: Vec<u32>,
    single: Option<u32>,
    data: Vec<u64>,
    bits: u32,
}

impl Paletted {
    /// `idx` : ordre Y*(256) + Z*(16) + X dans la section.
    /// Robuste : jamais de panic ni de shift overflow, même sur un chunk
    /// malformé (bits >= 32, data tronquée, idx hors limites) — regression
    /// trouvée par l'E2E (panic "shift left with overflow" en phase_wood).
    pub fn get(&self, idx: usize, _count: usize) -> u32 {
        if let Some(v) = self.single {
            return v;
        }
        let bits = self.bits as usize;
        if bits == 0 || self.data.is_empty() {
            return 0;
        }
        let epl = (64 / bits).max(1);
        let Some(&long) = self.data.get(idx / epl) else {
            return 0;
        };
        let shift = ((idx % epl) * bits).min(63);
        let mask = if bits >= 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        let value = ((long >> shift) & mask) as u32;
        if self.palette.is_empty() {
            value
        } else {
            *self.palette.get(value as usize).unwrap_or(&0)
        }
    }
}

/// Chunk en mémoire : uniquement les octets bruts des sections "blocks"
/// (les biomes sont ignorés). Le décodage est fait à la demande (voir `World`).
pub struct Chunk {
    /// Octets exacts du paletted "blocks" de chaque section (24 entrées).
    pub raw_sections: Vec<Vec<u8>>,
    /// Somme des tailles de `raw_sections` (pour les stats mémoire).
    pub raw_bytes: usize,
}

/// Entrée du cache LRU : section décodée, ou **marqueur d'échec** (cache
/// négatif : une section corrompue n'est re-décodée qu'une fois, pas à chaque
/// accès `block_state`).
enum Cached {
    Ok(Paletted),
    Failed,
}

/// Cache LRU des sections décodées, indexé par (chunk_x, chunk_z, section).
/// Politique : stamp monotonique ; à l'insertion au-delà du plafond, on
/// expulse l'entrée au stamp minimal. Pas de ré-écriture : le brut du chunk
/// fait foi, on peut donc lâcher une entrée décodée sans risque.
#[derive(Default)]
struct LruCache {
    map: HashMap<(i32, i32, usize), (Cached, u64)>,
    stamp: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl LruCache {
    fn get(&mut self, key: &(i32, i32, usize)) -> Option<&Cached> {
        self.stamp += 1;
        match self.map.get_mut(key) {
            Some((c, s)) => {
                *s = self.stamp;
                self.hits += 1;
                Some(c)
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    fn insert(&mut self, key: (i32, i32, usize), c: Cached) {
        self.stamp += 1;
        if !self.map.contains_key(&key) && self.map.len() >= DECODED_CACHE_CAP {
            if let Some(&k) = self.map.iter().min_by_key(|(_, (_, s))| *s).map(|(k, _)| k) {
                self.map.remove(&k);
                self.evictions += 1;
            }
        }
        self.map.insert(key, (c, self.stamp));
    }

    /// Supprime toutes les sections décodées d'un chunk (unload / remplacement).
    fn remove_chunk(&mut self, cx: i32, cz: i32) {
        self.map.retain(|k, _| !(k.0 == cx && k.1 == cz));
    }
}

/// Statistiques du lazy loading (pour les logs et les métriques).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LazyStats {
    pub cache_hits: u64,
    pub cache_misses: u64,
    /// Tentatives de décodage depuis les octets bruts (succès + échecs, ces
    /// derniers étant mis en cache négatif).
    pub decodes: u64,
    pub evictions: u64,
    /// Sections décodées actuellement en cache.
    pub cached_sections: usize,
    /// Octets bruts retenus pour tous les chunks chargés.
    pub raw_bytes: usize,
}

/// Indexation Y-major comme vanilla : (y & 15) * 256 + (z & 15) * 16 + (x & 15).
fn section_index(x: i32, y: i32, z: i32) -> usize {
    ((y & 15) as usize) * 256 + ((z & 15) as usize) * 16 + (x & 15) as usize
}

#[derive(Default)]
pub struct World {
    chunks: HashMap<(i32, i32), Chunk>,
    /// Cache LRU des sections décodées (RefCell : `block_state(&self)` décode
    /// paresseusement sans casser l'API existante ; le bot est mono-tâche).
    decoded: RefCell<LruCache>,
    decodes: Cell<u64>,
}

impl World {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Le chunk (cx, cz) est-il chargé ?
    pub fn has_chunk(&self, cx: i32, cz: i32) -> bool {
        self.chunks.contains_key(&(cx, cz))
    }

    /// Stats du lazy loading (hits/misses/décodes/évictions + mémoire brute).
    pub fn lazy_stats(&self) -> LazyStats {
        let c = self.decoded.borrow();
        LazyStats {
            cache_hits: c.hits,
            cache_misses: c.misses,
            decodes: self.decodes.get(),
            evictions: c.evictions,
            cached_sections: c.map.len(),
            raw_bytes: self.chunks.values().map(|c| c.raw_bytes).sum(),
        }
    }

    /// Paquet `map_chunk` (0x2d en protocole 775).
    /// **Lazy** : on ne décode rien, on stocke les octets bruts des sections.
    pub fn apply_map_chunk(&mut self, body: &[u8]) -> std::io::Result<()> {
        let mut b = Body(body);
        let x = b.i32();
        let z = b.i32();
        // heightmaps : composant NBT anonyme (protocole 767)
        if crate::nbt::parse(&mut b.0).is_none() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "heightmaps NBT illisibles",
            ));
        }
        // chunkData : ByteArray (varint length + bytes)
        let size = b.varint().max(0) as usize;
        let data_bytes = b.take(size).0;
        let mut data = Body(data_bytes);
        let mut raw_sections = Vec::with_capacity(SECTION_COUNT);
        let mut raw_bytes = 0usize;
        for _ in 0..SECTION_COUNT {
            let _block_count = data.u16();
            // Section "blocks" : on saute en calculant juste son empreinte octets.
            let off0 = data_bytes.len() - data.rest().len();
            skip_paletted(&mut data, SECTION_VOLUME)?;
            let off1 = data_bytes.len() - data.rest().len();
            raw_sections.push(data_bytes[off0..off1].to_vec());
            raw_bytes += off1 - off0;
            // Section "biomes" : ignorée (on avance juste le curseur).
            skip_paletted(&mut data, 64)?;
        }
        // Le chunk est remplacé : purger ses éventuelles sections décodées.
        self.decoded.borrow_mut().remove_chunk(x, z);
        self.chunks.insert(
            (x, z),
            Chunk {
                raw_sections,
                raw_bytes,
            },
        );
        // Le reste (blockEntities, masques de lumière, skyLight, blockLight) est ignoré
        Ok(())
    }

    /// Paquet `unload_chunk` (0x21, protocole 767) : Chunk X (VarInt) PUIS Chunk Z (VarInt).
    pub fn apply_unload_chunk(&mut self, body: &[u8]) {
        let mut b = Body(body);
        let x = b.varint();
        let z = b.varint();
        self.chunks.remove(&(x, z));
        self.decoded.borrow_mut().remove_chunk(x, z);
    }

    /// Tente de décoder une section depuis ses octets bruts et met le résultat
    /// en cache (décodage ou **marqueur d'échec**). Retourne la section décodée.
    fn decode_raw(&self, key: (i32, i32, usize)) -> Option<Paletted> {
        let (cx, cz, s) = key;
        let raw = self.chunks.get(&(cx, cz))?.raw_sections.get(s)?;
        self.decodes.set(self.decodes.get() + 1);
        match decode_paletted(raw, SECTION_VOLUME) {
            Ok(p) => {
                self.decoded.borrow_mut().insert(key, Cached::Ok(p.clone()));
                Some(p)
            }
            Err(_) => {
                // Cache négatif : la section corrompue ne sera pas re-décodée
                // à chaque accès.
                self.decoded.borrow_mut().insert(key, Cached::Failed);
                None
            }
        }
    }

    /// Lit l'état d'index `idx` dans une section : cache LRU d'abord, sinon
    /// décodage depuis les octets bruts (mis en cache, y compris en cas d'échec).
    fn read_block(&self, key: (i32, i32, usize), idx: usize) -> Option<u32> {
        {
            let mut c = self.decoded.borrow_mut();
            match c.get(&key) {
                Some(Cached::Ok(p)) => return Some(p.get(idx, SECTION_VOLUME)),
                Some(Cached::Failed) => return None,
                None => {}
            }
        }
        let p = self.decode_raw(key)?;
        Some(p.get(idx, SECTION_VOLUME))
    }

    /// Décode une section depuis le cache ou les octets bruts (et la met en cache).
    /// Retourne une copie propre (utilisé par les mutations, plus rares).
    /// `None` aussi si la section est connue corrompue (cache négatif).
    fn decode_section_owned(&self, key: (i32, i32, usize)) -> Option<Paletted> {
        {
            let mut c = self.decoded.borrow_mut();
            match c.get(&key) {
                Some(Cached::Ok(p)) => return Some(p.clone()),
                Some(Cached::Failed) => return None,
                None => {}
            }
        }
        self.decode_raw(key)
    }

    /// ID d'état du bloc aux coordonnées monde. `None` si chunk non chargé, hors
    /// monde ou section illisible. **Lazy** : décode la section au premier accès,
    /// puis servi par le cache LRU.
    pub fn block_state(&self, x: i32, y: i32, z: i32) -> Option<u32> {
        if !(MIN_Y..MIN_Y + WORLD_HEIGHT).contains(&y) {
            return None;
        }
        let key = (x >> 4, z >> 4, ((y - MIN_Y) >> 4) as usize);
        let idx = section_index(x, y, z);
        self.read_block(key, idx)
    }

    pub fn is_solid(&self, x: i32, y: i32, z: i32) -> bool {
        self.block_state(x, y, z)
            .map(blocks_gen::is_solid)
            .unwrap_or(false)
    }

    pub fn block_name(&self, x: i32, y: i32, z: i32) -> Option<&'static str> {
        self.block_state(x, y, z).map(blocks_gen::block_name)
    }

    /// Cherche le bloc nommé `target_name` (n'importe quel état, ex: toutes les
    /// orientations d'une bûche) le plus proche de (bx, by, bz) dans un rayon,
    /// uniquement dans les chunks chargés. Retourne (x, y, z) ou None.
    pub fn find_block_named(
        &self,
        bx: i32,
        by: i32,
        bz: i32,
        radius: i32,
        target_name: &str,
    ) -> Option<(i32, i32, i32)> {
        // Le rayon demandé est respecté tel quel (plus de minimum forcé à 16).
        let r = radius;
        let cx0 = (bx - r).div_euclid(16);
        let cx1 = (bx + r).div_euclid(16);
        let cz0 = (bz - r).div_euclid(16);
        let cz1 = (bz + r).div_euclid(16);
        let y0 = (by - r).max(MIN_Y);
        let y1 = (by + r).min(MIN_Y + WORLD_HEIGHT - 1);
        let mut best: Option<(i32, i32, i32, i64)> = None;
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                if !self.has_chunk(cx, cz) {
                    continue;
                }
                for lx in 0..16i32 {
                    for lz in 0..16i32 {
                        let x = cx * 16 + lx;
                        let z = cz * 16 + lz;
                        for y in y0..=y1 {
                            if self.block_state(x, y, z).map(blocks_gen::block_name)
                                == Some(target_name)
                            {
                                let dx = (x - bx) as i64;
                                let dy = (y - by) as i64;
                                let dz = (z - bz) as i64;
                                let d = dx * dx + dy * dy + dz * dz;
                                // Hors du rayon demandé : ignoré.
                                if d > r as i64 * r as i64 {
                                    continue;
                                }
                                if best.map(|(_, _, _, bd)| d < bd).unwrap_or(true) {
                                    best = Some((x, y, z, d));
                                }
                            }
                        }
                    }
                }
            }
        }
        best.map(|(x, y, z, _)| (x, y, z))
    }

    /// Remplace l'état d'un bloc (paquet `block_change` et pose future).
    /// La section est matérialisée puis reconstruite en stockage direct 15 bits,
    /// ré-encodée en octets bruts (source de vérité) et remise dans le cache.
    pub fn set_block_state(&mut self, x: i32, y: i32, z: i32, state: u32) -> bool {
        // Le re-encodage se fait en direct 15 bits (4 états par long de 64 bits) :
        // un état > 0x7FFF déborderait sur les 3 voisins du même long → refusé.
        if state > 0x7FFF {
            return false;
        }
        if !(MIN_Y..MIN_Y + WORLD_HEIGHT).contains(&y) {
            return false;
        }
        let key = (x >> 4, z >> 4, ((y - MIN_Y) >> 4) as usize);
        let idx = section_index(x, y, z);
        let Some(old_p) = self.decode_section_owned(key) else {
            return false;
        };
        if old_p.get(idx, SECTION_VOLUME) == state {
            return true;
        }
        let bits = 15u32;
        let epl = (64 / bits) as usize;
        let mut data = vec![0u64; SECTION_VOLUME.div_ceil(epl)];
        for i in 0..SECTION_VOLUME {
            let v = if i == idx {
                state
            } else {
                old_p.get(i, SECTION_VOLUME)
            } as u64;
            data[i / epl] |= v << ((i % epl) * bits as usize);
        }
        let new_p = Paletted {
            palette: Vec::new(),
            single: None,
            data,
            bits,
        };
        self.decoded
            .borrow_mut()
            .insert(key, Cached::Ok(new_p.clone()));
        if let Some(chunk) = self.chunks.get_mut(&(key.0, key.1)) {
            let enc = encode_paletted(&new_p, SECTION_VOLUME);
            let old_len = chunk.raw_sections.get(key.2).map_or(0, |s| s.len());
            chunk.raw_bytes = chunk.raw_bytes + enc.len() - old_len;
            if let Some(slot) = chunk.raw_sections.get_mut(key.2) {
                *slot = enc;
            }
        }
        true
    }
}

/// Nombre de longs du Data Array pour un conteneur de `count` entrées à `bits`
/// bits par entrée (1 long minimum dès que bits > 0).
fn paletted_longs(bits: u32, count: usize) -> usize {
    if bits == 0 {
        return 0;
    }
    let epl = if bits >= 64 {
        1
    } else {
        (64 / bits as usize).max(1)
    };
    count.div_ceil(epl)
}

/// Avance le curseur sur un conteneur paletted SANS rien allouer/décoder.
/// Protocole 767 : bits(1o) → palette (si bits <= max) → **Data Array Length
/// (VarInt)** → longs. Le varint est lu et validé (il doit valoir exactement
/// le nombre de longs attendu), sinon le conteneur est déclaré illisible.
fn skip_paletted(b: &mut Body, count: usize) -> std::io::Result<()> {
    let bits = b.u8() as u32;
    let max_palette_bits: u32 = if count == SECTION_VOLUME { 8 } else { 3 };
    if bits == 0 {
        b.varint(); // valeur unique (single value)
    } else if bits <= max_palette_bits {
        // Chaque entrée de palette fait au moins 1 octet : on borne la boucle.
        let n = (b.varint().max(0) as usize).min(b.rest().len());
        for _ in 0..n {
            b.varint();
        }
    }
    let longs = paletted_longs(bits, count);
    // Protocole 767 : VarInt "Data Array Length" entre la palette et les longs.
    let declared = b.varint();
    if declared < 0 || declared as usize != longs {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "paletted: Data Array Length invalide",
        ));
    }
    b.take(longs * 8);
    Ok(())
}

/// Décode un conteneur paletted depuis ses octets bruts (lazy : appelé au
/// premier accès à une section, pas à la réception du chunk).
/// Protocole 767 : bits(1o) → palette (si bits <= max) → **Data Array Length
/// (VarInt)** → longs.
fn decode_paletted(raw: &[u8], count: usize) -> std::io::Result<Paletted> {
    let mut b = Body(raw);
    let bits = b.u8() as u32;
    let max_palette_bits: u32 = if count == SECTION_VOLUME { 8 } else { 3 };
    if bits == 0 {
        let value = b.varint();
        // Data Array Length (VarInt) : toujours présent sur le fil, nul en single value.
        if b.varint() != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "paletted single value: Data Array Length non nul",
            ));
        }
        return Ok(Paletted {
            palette: Vec::new(),
            single: Some(value as u32),
            data: Vec::new(),
            bits: 0,
        });
    }
    // Palette envoyée seulement pour les petites largeurs : blocs bits 1-8, biomes bits 1-3.
    // Au-delà, c'est la palette globale (registry) : RIEN n'est écrit sur le fil.
    let mut palette = Vec::new();
    if bits <= max_palette_bits {
        let n = (b.varint().max(0) as usize).min(b.rest().len());
        for _ in 0..n {
            palette.push(b.varint() as u32);
        }
    }
    let longs = paletted_longs(bits, count);
    // Protocole 767 : VarInt "Data Array Length" entre la palette et les longs.
    let declared = b.varint();
    if declared < 0 || declared as usize != longs {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "paletted: Data Array Length invalide",
        ));
    }
    let mut data = Vec::with_capacity(longs);
    for _ in 0..longs {
        data.push(b.i64() as u64);
    }
    Ok(Paletted {
        palette,
        single: None,
        data,
        bits,
    })
}

/// Ré-encode une section décodée en octets bruts (format fil du protocole 767 :
/// bits(1o) → palette (si bits <= max) → **Data Array Length (VarInt)** → longs) :
/// utilisé par `set_block_state` pour garder la source de vérité (le brut) à jour.
fn encode_paletted(p: &Paletted, count: usize) -> Vec<u8> {
    let mut out = Vec::new();
    if p.bits == 0 {
        // Single value : bits=0, valeur (VarInt), Data Array Length = 0 (protocole 767).
        out.push(0);
        write_varint(p.single.unwrap_or(0) as i32, &mut out);
        write_varint(0, &mut out);
        return out;
    }
    out.push(p.bits.min(255) as u8);
    let max_palette_bits: u32 = if count == SECTION_VOLUME { 8 } else { 3 };
    if p.bits <= max_palette_bits {
        write_varint(p.palette.len() as i32, &mut out);
        for v in &p.palette {
            write_varint(*v as i32, &mut out);
        }
    }
    let longs = paletted_longs(p.bits, count);
    // Protocole 767 : Data Array Length (VarInt) avant les longs.
    write_varint(longs as i32, &mut out);
    for long in &p.data {
        out.extend_from_slice(&(*long as i64).to_be_bytes());
    }
    out
}

/// Utilitaire : décode un VarInt au début de `buf` (exposé pour les tests).
pub fn varint(buf: &mut &[u8]) -> i32 {
    decode_varint(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Régression E2E (découverte 2026-12-01) : un Paletted malformé
    /// (bits >= 32, data tronquée, idx hors limites) ne doit JAMAIS paniquer
    /// ("attempt to shift left with overflow" en debug).
    #[test]
    fn regression_paletted_get_borne_toujours() {
        // bits = 32 (palette globale / chunk malformé)
        let p = Paletted {
            single: None,
            palette: vec![],
            data: vec![u64::MAX; 8],
            bits: 32,
        };
        let _ = p.get(0, 4096);
        let _ = p.get(4095, 4096);
        // bits = 64
        let p = Paletted {
            single: None,
            palette: vec![],
            data: vec![u64::MAX; 8],
            bits: 64,
        };
        let _ = p.get(0, 4096);
        // data tronquée : idx hors limites → 0, sans panic
        let mut palette = vec![0u32; 11];
        palette[0b1010] = 99; // l'index 10 pointe vers 99 dans la palette
        let p = Paletted {
            single: None,
            palette,
            data: vec![0b1010u64],
            bits: 4,
        };
        assert_eq!(p.get(100_000, 4096), 0);
        assert_eq!(p.get(0, 4096), 99); // value=0b1010 → palette[10] = 99
                                        // single value court-circuite tout
        let p = Paletted {
            single: Some(42),
            palette: vec![],
            data: vec![],
            bits: 0,
        };
        assert_eq!(p.get(0, 4096), 42);
    }

    /// Conteneur paletted "single value" au format réel du protocole 767 :
    /// bits=0, valeur (VarInt), Data Array Length = 0 (VarInt).
    fn push_single(out: &mut Vec<u8>, value: u32) {
        out.push(0x00);
        crate::protocol::write_varint(value as i32, out);
        crate::protocol::write_varint(0, out);
    }

    /// Corps d'un paquet map_chunk minimal au format réel du protocole 767
    /// (chaque conteneur paletted = bits → palette → Data Array Length (VarInt)
    /// → longs) : sol de stone en y=MIN_Y (section 0), air ailleurs.
    fn map_chunk_body(cx: i32, cz: i32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&cx.to_be_bytes());
        body.extend_from_slice(&cz.to_be_bytes());
        body.push(0x0a);
        body.push(0x00);
        let mut sections_blob = Vec::new();
        for s in 0..SECTION_COUNT {
            sections_blob.extend_from_slice(&4096u16.to_be_bytes());
            if s == 0 {
                sections_blob.extend_from_slice(&build_section(4, &[0, 1], 1));
            } else {
                push_single(&mut sections_blob, 0); // blocs : single air
            }
            push_single(&mut sections_blob, 0); // biomes : single air
        }
        crate::protocol::write_varint(sections_blob.len() as i32, &mut body);
        body.extend_from_slice(&sections_blob);
        body
    }

    /// Section "blocks" au format 767 : bits, palette (VarInt len + entrées),
    /// Data Array Length (VarInt), puis les longs (le premier long = `first_value`).
    fn build_section(bits: u8, palette: &[u32], first_value: u32) -> Vec<u8> {
        let mut out = vec![bits];
        crate::protocol::write_varint(palette.len() as i32, &mut out);
        for p in palette {
            crate::protocol::write_varint(*p as i32, &mut out);
        }
        let longs = paletted_longs(bits as u32, SECTION_VOLUME);
        // Protocole 767 : VarInt Data Array Length entre la palette et les longs.
        crate::protocol::write_varint(longs as i32, &mut out);
        for i in 0..longs {
            let value = if i == 0 { first_value as u64 } else { 0 };
            out.extend_from_slice(&value.to_be_bytes());
        }
        out
    }

    #[test]
    fn decode_chunk_et_requete() {
        let body = map_chunk_body(0, 0);

        let mut w = World::new();
        w.apply_map_chunk(&body).unwrap();
        assert_eq!(w.chunk_count(), 1);
        let stone = w.block_state(0, MIN_Y, 0).unwrap();
        assert_eq!(blocks_gen::block_name(stone), "stone");
        assert!(w.is_solid(0, MIN_Y, 0));
        assert!(!w.is_solid(5, MIN_Y, 5));
        assert!(!w.is_solid(0, 10000, 0));
    }

    /// Format réel du protocole 767 : chaque conteneur paletted sur le fil
    /// contient le VarInt Data Array Length entre la palette et les longs.
    /// Section 0 en palette 4 bits (stone en idx 0), section 1 en single value
    /// stone : la section suivante ne doit PAS être corrompue (pas de
    /// désalignement).
    #[test]
    fn map_chunk_format_767_reel_sections_alignees() {
        let mut body = Vec::new();
        body.extend_from_slice(&0i32.to_be_bytes());
        body.extend_from_slice(&0i32.to_be_bytes());
        body.push(0x0a);
        body.push(0x00);
        let mut blob = Vec::new();
        for s in 0..SECTION_COUNT {
            blob.extend_from_slice(&4096u16.to_be_bytes());
            match s {
                0 => blob.extend_from_slice(&build_section(4, &[0, 1], 1)),
                1 => push_single(&mut blob, 1), // blocs : single stone
                _ => push_single(&mut blob, 0), // blocs : single air
            }
            push_single(&mut blob, 0); // biomes : single air
        }
        crate::protocol::write_varint(blob.len() as i32, &mut body);
        body.extend_from_slice(&blob);

        let mut w = World::new();
        w.apply_map_chunk(&body).unwrap();
        // Section 0 : idx 0 = palette[1] = 1 = stone.
        assert_eq!(w.block_state(0, MIN_Y, 0), Some(1));
        assert_eq!(
            blocks_gen::block_name(w.block_state(0, MIN_Y, 0).unwrap()),
            "stone"
        );
        // Section suivante non corrompue : single stone lu correctement.
        let stone = blocks_gen::block_state_by_name("stone").unwrap();
        assert_eq!(w.block_state(0, MIN_Y + 16, 0), Some(stone));
        assert_eq!(w.block_state(15, MIN_Y + 16, 15), Some(stone));
        // Section 2 et biome : air, alignés.
        assert_eq!(w.block_state(0, MIN_Y + 32, 0), Some(0));
    }

    /// Protocole 767 : unload_chunk (0x21) = Chunk X (VarInt) PUIS Chunk Z (VarInt).
    /// Le chunk visé est supprimé ET son cache LRU de sections décodées est purgé.
    #[test]
    fn unload_chunk_format_767_varint_x_puis_z() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(7, 3)).unwrap();
        w.apply_map_chunk(&map_chunk_body(3, 7)).unwrap();
        // Peupler le cache LRU avec une section décodée de chaque chunk.
        assert!(w.block_state(7 * 16, MIN_Y, 3 * 16).is_some());
        assert!(w.block_state(3 * 16, MIN_Y, 7 * 16).is_some());
        let cached_before = w.lazy_stats().cached_sections;
        assert_eq!(cached_before, 2);
        assert!(w.has_chunk(7, 3));
        assert!(w.has_chunk(3, 7));
        // Protocole 767 : unload_chunk = Chunk X (VarInt) PUIS Chunk Z (VarInt).
        let mut body = Vec::new();
        crate::protocol::write_varint(7, &mut body); // Chunk X = 7
        crate::protocol::write_varint(3, &mut body); // Chunk Z = 3
        w.apply_unload_chunk(&body);
        assert!(!w.has_chunk(7, 3), "le chunk (7,3) doit être supprimé");
        assert!(
            w.has_chunk(3, 7),
            "le chunk (3,7) ne doit PAS être supprimé"
        );
        let st = w.lazy_stats();
        assert!(
            st.cached_sections < cached_before,
            "le cache LRU du chunk (7,3) doit être purgé ({cached_before} -> {})",
            st.cached_sections
        );
        assert_eq!(
            st.cached_sections, 1,
            "seule la section du chunk (3,7) reste en cache"
        );
        assert_eq!(
            w.block_state(7 * 16, MIN_Y, 3 * 16),
            None,
            "chunk déchargé = None"
        );
    }

    #[test]
    fn palette_biome_globale_sans_palette_sur_le_fil() {
        // Biomes en bits=4 : palette globale -> AUCUN varint de palette sur le
        // fil, mais le VarInt Data Array Length (4 longs) est bien présent.
        let mut body = Vec::new();
        body.extend_from_slice(&0i32.to_be_bytes());
        body.extend_from_slice(&0i32.to_be_bytes());
        body.push(0x0a);
        body.push(0x00);
        let mut blob = Vec::new();
        for s in 0..SECTION_COUNT {
            blob.extend_from_slice(&0u16.to_be_bytes());
            match s {
                0 => {
                    push_single(&mut blob, 0); // blocs : single air
                                               // biomes : bits=4, palette globale (rien sur le fil) + Data Array Length
                    blob.push(0x04);
                    crate::protocol::write_varint(4, &mut blob); // ceil(64/16) = 4 longs
                    for _ in 0..4 {
                        blob.extend_from_slice(&0u64.to_be_bytes());
                    }
                }
                1 => {
                    push_single(&mut blob, 1); // blocs : single stone
                    push_single(&mut blob, 0); // biomes : single air
                }
                _ => {
                    push_single(&mut blob, 0);
                    push_single(&mut blob, 0);
                }
            }
        }
        crate::protocol::write_varint(blob.len() as i32, &mut body);
        body.extend_from_slice(&blob);
        let mut w = World::new();
        w.apply_map_chunk(&body).unwrap();
        let stone = blocks_gen::block_state_by_name("stone").unwrap();
        assert_eq!(
            w.block_state(0, MIN_Y + 16, 0),
            Some(stone),
            "la section 1 doit être lue correctement (pas de désalignement)"
        );
        // Les autres sections restent alignées aussi.
        assert_eq!(w.block_state(0, MIN_Y, 0), Some(0));
        assert_eq!(w.block_state(0, MIN_Y + 32, 0), Some(0));
    }

    #[test]
    fn walkable_exclut_l_eau_et_la_lave() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(0, 0)).unwrap();
        // sol stone en MIN_Y, air au-dessus : marchable
        assert!(crate::path::walkable(&w, 0, MIN_Y + 1, 0));
        let water = blocks_gen::block_state_by_name("water").unwrap();
        w.set_block_state(0, MIN_Y + 1, 0, water);
        assert!(
            !crate::path::walkable(&w, 0, MIN_Y + 1, 0),
            "une cellule d'eau ne doit pas être walkable"
        );
        w.set_block_state(
            0,
            MIN_Y + 1,
            0,
            blocks_gen::block_state_by_name("air").unwrap(),
        );
        assert!(crate::path::walkable(&w, 0, MIN_Y + 1, 0));
    }

    #[test]
    fn find_block_named_dans_chunks_charges() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(0, 0)).unwrap();
        // map_chunk_body met l'état 1 (stone) en section 0
        assert_eq!(
            w.find_block_named(2, MIN_Y, 2, 32, "stone"),
            Some((0, MIN_Y, 0))
        );
        assert_eq!(w.find_block_named(0, MIN_Y, 0, 32, "bedrock"), None);
        // Hors des chunks chargés : rien
        assert_eq!(w.find_block_named(1000, MIN_Y, 1000, 64, "stone"), None);
    }

    // ---- Lazy loading ----

    #[test]
    fn lazy_aucune_section_decodee_a_la_reception() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(0, 0)).unwrap();
        let st = w.lazy_stats();
        assert_eq!(
            st.cached_sections, 0,
            "rien ne doit être décodé à la réception"
        );
        assert_eq!(st.decodes, 0);
        assert!(st.raw_bytes > 0, "les octets bruts sont retenus");
        // Une section d'air uniforme = 3 octets bruts (bits=0 + valeur + Data Array Length=0).
        assert!(
            st.raw_bytes < 24 * 2100,
            "le brut doit rester compact (section air = 3 o), reçu {} o",
            st.raw_bytes
        );
    }

    #[test]
    fn lazy_decode_au_premier_acces_puis_cache() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(0, 0)).unwrap();
        let stone = blocks_gen::block_state_by_name("stone").unwrap();
        // Premier accès à la section 0 : decode.
        assert_eq!(w.block_state(0, MIN_Y, 0), Some(stone));
        let st = w.lazy_stats();
        assert_eq!(st.decodes, 1);
        assert_eq!(st.cached_sections, 1);
        assert_eq!(st.cache_misses, 1);
        // Second accès à la même section : servi par le cache, pas de re-décode.
        assert_eq!(w.block_state(0, MIN_Y, 0), Some(stone));
        let st2 = w.lazy_stats();
        assert_eq!(st2.decodes, 1, "pas de re-décode");
        assert_eq!(st2.cache_hits, 1);
        assert_eq!(st2.cached_sections, 1);
        // Une autre section (air) déclenche un décodage distinct.
        let _ = w.block_state(0, MIN_Y + 16, 0);
        assert_eq!(w.lazy_stats().decodes, 2);
        assert_eq!(w.lazy_stats().cached_sections, 2);
    }

    #[test]
    fn lazy_eviction_lru_et_redecode_depuis_le_brut() {
        let mut w = World::new();
        // Charger assez de chunks pour dépasser le plafond du cache
        // (DECODED_CACHE_CAP sections) : 17 chunks × 24 sections = 408 > 384.
        for cx in 0..17i32 {
            w.apply_map_chunk(&map_chunk_body(cx, 0)).unwrap();
        }
        let stone = blocks_gen::block_state_by_name("stone").unwrap();
        // Toucher toutes les sections du chunk 0 (24 sections, dont stone en s=0).
        for s in 0..SECTION_COUNT {
            let _ = w.block_state(0, MIN_Y + (s as i32) * 16, 0);
        }
        assert_eq!(w.lazy_stats().cached_sections, 24);
        // Remplir le cache avec les sections des chunks suivants.
        for cx in 1..17i32 {
            for s in 0..SECTION_COUNT {
                let _ = w.block_state(cx * 16, MIN_Y + (s as i32) * 16, 0);
            }
        }
        let st = w.lazy_stats();
        assert!(st.evictions > 0, "le plafond doit provoquer des expulsions");
        assert!(st.cached_sections <= DECODED_CACHE_CAP);
        // Le chunk 0 a été expulsé : relire stone doit re-décoder depuis le brut.
        let decodes_before = st.decodes;
        assert_eq!(w.block_state(0, MIN_Y, 0), Some(stone));
        assert!(
            w.lazy_stats().decodes > decodes_before,
            "section expulsée = re-décodage depuis les octets bruts"
        );
    }

    #[test]
    fn lazy_set_block_state_survit_a_l_eviction() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(0, 0)).unwrap();
        let water = blocks_gen::block_state_by_name("water").unwrap();
        assert!(w.set_block_state(0, MIN_Y + 1, 0, water));
        // Forcer l'expulsion de la section 0 du chunk (0,0) en remplissant le
        // cache avec les sections d'autres chunks (17 × 24 = 408 > 384).
        for cx in 1..18i32 {
            w.apply_map_chunk(&map_chunk_body(cx, 0)).unwrap();
        }
        for cx in 1..18i32 {
            for s in 0..SECTION_COUNT {
                let _ = w.block_state(cx * 16, MIN_Y + (s as i32) * 16, 0);
            }
        }
        // La mutation doit persister via la ré-encodage en brut.
        assert_eq!(
            w.block_state(0, MIN_Y + 1, 0),
            Some(water),
            "set_block_state doit survivre à l'éviction du cache (brut ré-encodé)"
        );
        // Et unload purge aussi le cache des sections de CE chunk.
        let before = w.lazy_stats().cached_sections;
        let mut body = Vec::new();
        crate::protocol::write_varint(0, &mut body); // Chunk X = 0 (VarInt, protocole 767)
        crate::protocol::write_varint(0, &mut body); // Chunk Z = 0 (VarInt, protocole 767)
        w.apply_unload_chunk(&body);
        assert!(w.lazy_stats().cached_sections < before);
        assert_eq!(
            w.block_state(0, MIN_Y + 1, 0),
            None,
            "chunk déchargé = None"
        );
    }

    #[test]
    fn encode_decode_paletted_roundtrip() {
        // single value : bits=0, valeur (VarInt), Data Array Length = 0 (protocole 767)
        let p = Paletted {
            palette: Vec::new(),
            single: Some(42),
            data: Vec::new(),
            bits: 0,
        };
        let raw = encode_paletted(&p, SECTION_VOLUME);
        assert_eq!(
            raw,
            vec![0x00, 42, 0x00],
            "format 767 : bits + valeur + Data Array Length"
        );
        let back = decode_paletted(&raw, SECTION_VOLUME).unwrap();
        assert_eq!(back.get(123, SECTION_VOLUME), 42);
        // palette 4 bits : bits + len + palette + Data Array Length + longs
        let p = Paletted {
            palette: vec![0, 1, 2, 3],
            single: None,
            data: vec![0b0011_0001u64; SECTION_VOLUME.div_ceil(16)],
            bits: 4,
        };
        let raw = encode_paletted(&p, SECTION_VOLUME);
        // 1 (bits) + 1 (len) + 4 (palette) + 2 (varint 256 = 0x80 0x02) + 256*8
        assert_eq!(raw.len(), 1 + 1 + 4 + 2 + 256 * 8);
        assert_eq!(
            &raw[6..8],
            &[0x80, 0x02],
            "Data Array Length = 256 en varint"
        );
        let back = decode_paletted(&raw, SECTION_VOLUME).unwrap();
        assert_eq!(back.get(0, SECTION_VOLUME), 1);
        assert_eq!(back.get(1, SECTION_VOLUME), 3);
        // direct 15 bits (forme produite par set_block_state) : pas de palette sur le fil
        let p = Paletted {
            palette: Vec::new(),
            single: None,
            data: vec![7u64; SECTION_VOLUME.div_ceil(4)],
            bits: 15,
        };
        let raw = encode_paletted(&p, SECTION_VOLUME);
        // 1 (bits) + 2 (varint 1024 = 0x80 0x08) + 1024*8
        assert_eq!(raw.len(), 1 + 2 + 1024 * 8);
        assert_eq!(
            &raw[1..3],
            &[0x80, 0x08],
            "Data Array Length = 1024 en varint"
        );
        let back = decode_paletted(&raw, SECTION_VOLUME).unwrap();
        // 15 bits : 4 valeurs par long ; seules les positions shift=0 valent 7.
        assert_eq!(back.get(0, SECTION_VOLUME), 7);
        assert_eq!(back.get(4, SECTION_VOLUME), 7);
        assert_eq!(back.get(1, SECTION_VOLUME), 0);
    }

    /// Le varint Data Array Length est lu ET validé : un conteneur qui déclare
    /// un mauvais nombre de longs est rejeté (pas de désalignement silencieux).
    #[test]
    fn skip_et_decode_valident_le_data_array_length() {
        // bits=4, palette 2 entrées, Data Array Length = 256 (attendu) → OK.
        let good = build_section(4, &[0, 1], 0);
        let mut b = Body(&good);
        skip_paletted(&mut b, SECTION_VOLUME).unwrap();
        assert!(b.rest().is_empty(), "tout le conteneur doit être consommé");
        assert!(decode_paletted(&good, SECTION_VOLUME).is_ok());
        // Data Array Length truqué (999 au lieu de 256) → erreur des deux côtés.
        let mut bad = vec![0x04u8];
        crate::protocol::write_varint(2, &mut bad);
        crate::protocol::write_varint(0, &mut bad);
        crate::protocol::write_varint(1, &mut bad);
        crate::protocol::write_varint(999, &mut bad);
        bad.extend_from_slice(&[0u8; 8]);
        let mut b = Body(&bad);
        assert!(skip_paletted(&mut b, SECTION_VOLUME).is_err());
        assert!(decode_paletted(&bad, SECTION_VOLUME).is_err());
        // Single value avec Data Array Length non nul → erreur.
        let bad_single = vec![0x00u8, 0x01, 0x05];
        assert!(decode_paletted(&bad_single, SECTION_VOLUME).is_err());
    }

    /// Régression : un état > 0x7FFF ne tient pas en 15 bits (4 états/long) et
    /// corromprait les 3 voisins du même long → `set_block_state` retourne false
    /// et ne touche à rien.
    #[test]
    fn set_block_state_rejette_les_etats_hors_15_bits() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(0, 0)).unwrap();
        let stone = blocks_gen::block_state_by_name("stone").unwrap();
        let air = blocks_gen::block_state_by_name("air").unwrap();
        assert_eq!(w.block_state(0, MIN_Y, 0), Some(stone));
        // idx 0 et idx 1 partagent le même long (bits=4, epl=16).
        assert_eq!(w.block_state(1, MIN_Y, 0), Some(air));
        // u32::MAX et 0x8000 : refusés.
        assert!(!w.set_block_state(1, MIN_Y, 0, u32::MAX));
        assert!(!w.set_block_state(1, MIN_Y, 0, 0x8000));
        // Ni la cible ni ses voisins du même long n'ont bougé.
        assert_eq!(w.block_state(1, MIN_Y, 0), Some(air));
        assert_eq!(
            w.block_state(0, MIN_Y, 0),
            Some(stone),
            "voisin du même long intact"
        );
        assert_eq!(w.block_state(2, MIN_Y, 0), Some(air));
        assert_eq!(w.block_state(0, MIN_Y, 1), Some(air));
        // La borne 0x7FFF, elle, est acceptée.
        assert!(w.set_block_state(2, MIN_Y, 0, 0x7FFF));
        assert_eq!(w.block_state(2, MIN_Y, 0), Some(0x7FFF));
        assert_eq!(w.block_state(0, MIN_Y, 0), Some(stone), "toujours intact");
        // Un état valide normal fonctionne.
        assert!(w.set_block_state(1, MIN_Y, 0, stone));
        assert_eq!(w.block_state(1, MIN_Y, 0), Some(stone));
    }

    /// Régression : `find_block_named` respecte le rayon demandé (l'ancien
    /// `radius.max(16)` forçait un minimum de 16 blocs).
    #[test]
    fn find_block_named_respecte_le_rayon_demande() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(0, 0)).unwrap();
        let ore = blocks_gen::block_state_by_name("diamond_ore").unwrap();
        assert!(w.set_block_state(10, MIN_Y, 0, ore));
        // Distance 10 > rayon 4 → None.
        assert_eq!(w.find_block_named(0, MIN_Y, 0, 4, "diamond_ore"), None);
        // Rayon 9 → toujours None ; rayon 10 (distance exacte) → trouvé.
        assert_eq!(w.find_block_named(0, MIN_Y, 0, 9, "diamond_ore"), None);
        assert_eq!(
            w.find_block_named(0, MIN_Y, 0, 10, "diamond_ore"),
            Some((10, MIN_Y, 0))
        );
        // Rayon 16 → trouvé aussi.
        assert_eq!(
            w.find_block_named(0, MIN_Y, 0, 16, "diamond_ore"),
            Some((10, MIN_Y, 0))
        );
    }

    /// Cache négatif : une section corrompue (Data Array Length incohérent) est
    /// décodée une seule fois, puis servie par le marqueur d'échec.
    #[test]
    fn lazy_cache_negatif_section_corrompue() {
        let mut w = World::new();
        w.apply_map_chunk(&map_chunk_body(0, 0)).unwrap();
        // Corrompre la section 1 du chunk (0,0) : Data Array Length = 999 au
        // lieu de 256 (injection directe : skip_paletted refuserait le paquet).
        {
            let chunk = w.chunks.get_mut(&(0, 0)).unwrap();
            let mut bad = vec![0x04u8];
            crate::protocol::write_varint(2, &mut bad);
            crate::protocol::write_varint(0, &mut bad);
            crate::protocol::write_varint(1, &mut bad);
            crate::protocol::write_varint(999, &mut bad);
            bad.extend_from_slice(&[0u8; 8]);
            chunk.raw_sections[1] = bad;
        }
        assert_eq!(w.block_state(0, MIN_Y + 16, 0), None);
        let d1 = w.lazy_stats().decodes;
        assert_eq!(d1, 1, "une seule tentative de décodage");
        // Les accès suivants sont servis par le cache négatif : pas de re-décode.
        assert_eq!(w.block_state(0, MIN_Y + 17, 0), None);
        assert_eq!(w.block_state(0, MIN_Y + 18, 0), None);
        let st = w.lazy_stats();
        assert_eq!(st.decodes, d1, "section corrompue : pas de re-décodage");
        assert_eq!(
            st.cached_sections, 1,
            "le marqueur d'échec occupe une entrée du cache"
        );
        // La section 0, elle, reste parfaitement lisible.
        assert_eq!(
            w.block_state(0, MIN_Y, 0),
            Some(blocks_gen::block_state_by_name("stone").unwrap())
        );
    }
}
