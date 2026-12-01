//! Inventaire du joueur (fenêtre 0) : slots, set_slot, clics.
//! Layout vanilla fenêtre 0 : 0 résultat craft, 1-4 grille 2x2, 5-8 armure,
//! 9-35 stockage, 36-44 hotbar, 45 main secondaire.

use crate::nbt;
use crate::protocol::Body;

pub const HOTBAR_FIRST: usize = 36;
pub const HOTBAR_LAST: usize = 44;
pub const OFFHAND: usize = 45;
pub const STORAGE_FIRST: usize = 9;
/// Nombre de slots joueur dans une fenêtre de conteneur (27 stockage + 9 hotbar).
/// En 1.21.1, l'offhand n'existe que dans la fenêtre 0 : les fenêtres de conteneur
/// (table de craft = 46 slots, coffre = 63, fourneau = 39…) n'ont que 36 slots joueur.
const PLAYER_SECTION: usize = 36;

#[derive(Debug, Clone, PartialEq)]
pub struct ItemStack {
    pub id: i32,
    pub count: i32,
}

#[derive(Debug, Default)]
pub struct Inventory {
    pub slots: Vec<Option<ItemStack>>,
    pub state_id: i32,
    pub carried: Option<ItemStack>,
    /// Dernière fenêtre non-joueur lue (id, nombre de slots) — pour mapper set_slot.
    last_container: Option<(u8, usize)>,
}

/// Erreur de décodage : l'inventaire reste utilisable partiellement.
#[derive(Debug)]
pub enum InventoryError {
    SlotWithComponents(usize),
}

impl Inventory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Paquet `window_items` (0x13) : remplace l'inventaire.
    pub fn apply_window_items(&mut self, body: &[u8]) -> Result<(), InventoryError> {
        let mut b = Body(body);
        let window_id = b.u8();
        self.state_id = b.varint();
        let n = b.varint().max(0) as usize;
        let mut external: Vec<Option<ItemStack>> = Vec::with_capacity(n);
        for i in 0..n {
            match read_slot(&mut b) {
                Some(s) => external.push(s),
                None => return Err(InventoryError::SlotWithComponents(i)),
            }
        }
        self.carried = read_slot(&mut b).flatten();
        if window_id == 0 {
            self.slots = external;
        } else {
            self.last_container = Some((window_id, n));
            self.merge_container_slots(&external, n);
        }
        Ok(())
    }

    /// Paquet `set_slot` (0x15) : remplace un slot.
    pub fn apply_set_slot(&mut self, body: &[u8]) -> Result<(), InventoryError> {
        let mut b = Body(body);
        let window_id = b.u8();
        self.state_id = b.varint();
        let slot = b.i16() as i32;
        let item = read_slot(&mut b).flatten();
        if slot == -1 {
            self.carried = item;
            return Ok(());
        }
        if slot < 0 {
            return Ok(());
        }
        let internal = if window_id == 0 {
            Some(slot as usize)
        } else if window_id == 0xff {
            // window -1 : indexation "inventaire brut" vanilla (0-8 hotbar, 9-35 stockage,
            // 36-39 armure avec 36=bottes … 39=casque, 40 offhand) → interne fenêtre 0
            // (hotbar 36-44, stockage 9-35, armure 5=casque … 8=bottes, 45 offhand).
            match slot {
                0..=8 => Some(HOTBAR_FIRST + slot as usize),
                9..=35 => Some(slot as usize),
                36..=39 => Some(8 - (slot as usize - 36)),
                40 => Some(OFFHAND),
                _ => None,
            }
        } else {
            let n = match self.last_container {
                Some((w, n)) if w == window_id => n,
                _ => return Ok(()),
            };
            container_to_internal(slot as usize, n)
        };
        if let Some(idx) = internal {
            if idx >= self.slots.len() {
                self.slots.resize(idx + 1, None);
            }
            self.slots[idx] = item;
        }
        Ok(())
    }

    /// Copie la section joueur d'une fenêtre de conteneur (ex: table de craft 3x3)
    /// vers les slots internes. Les slots du conteneur lui-même sont ignorés.
    fn merge_container_slots(&mut self, external: &[Option<ItemStack>], n: usize) {
        for (e, item) in external.iter().enumerate() {
            if let Some(internal) = container_to_internal(e, n) {
                if internal >= self.slots.len() {
                    self.slots.resize(internal + 1, None);
                }
                self.slots[internal] = item.clone();
            }
        }
    }

    pub fn held(&self, hotbar_index: usize) -> Option<&ItemStack> {
        self.slots
            .get(HOTBAR_FIRST + hotbar_index)
            .and_then(|s| s.as_ref())
    }

    /// Slot interne contenant l'item donné (hotbar en priorité, puis stockage).
    pub fn find(&self, item_id: i32) -> Option<usize> {
        let hotbar = (HOTBAR_FIRST..=HOTBAR_LAST).filter(|&i| i < self.slots.len());
        let storage = (STORAGE_FIRST..HOTBAR_FIRST).filter(|&i| i < self.slots.len());
        let hotbar_set = HOTBAR_FIRST..=HOTBAR_LAST;
        let storage_set = STORAGE_FIRST..HOTBAR_FIRST;
        let rest = (0..self.slots.len())
            .filter(|&i| !hotbar_set.contains(&i) && !storage_set.contains(&i));
        hotbar
            .chain(storage)
            .chain(rest)
            .find(|&i| self.slots[i].as_ref().map(|s| s.id) == Some(item_id))
    }

    pub fn count(&self, item_id: i32) -> i32 {
        self.slots
            .iter()
            .filter_map(|s| s.as_ref())
            .filter(|s| s.id == item_id)
            .map(|s| s.count)
            .sum()
    }

    /// Nombre de slots de la dernière fenêtre de conteneur connue pour `window_id`
    /// (sert à convertir les index internes fenêtre 0 en index externes).
    pub(crate) fn container_len(&self, window_id: u8) -> Option<usize> {
        match self.last_container {
            Some((w, n)) if w == window_id => Some(n),
            _ => None,
        }
    }
}

/// Mappe un slot de fenêtre conteneur (fenêtre != 0) vers l'index interne joueur.
/// La section joueur est en fin de fenêtre, sur 36 slots SANS offhand :
/// les 9 derniers slots = hotbar (dernier slot de la fenêtre = HOTBAR_LAST),
/// les 27 précédents = stockage. Retourne None pour les slots du conteneur lui-même.
fn container_to_internal(external: usize, window_len: usize) -> Option<usize> {
    if window_len < PLAYER_SECTION {
        return None;
    }
    let from_end = window_len - 1 - external;
    match from_end {
        0..=8 => Some(HOTBAR_LAST - from_end),
        9..=35 => Some(STORAGE_FIRST + (35 - from_end)),
        _ => None,
    }
}

/// Inverse de `container_to_internal` : index interne joueur (fenêtre 0) → slot
/// externe d'une fenêtre de conteneur de `window_len` slots. Retourne None hors
/// section joueur (grille de craft, résultat, armure, offhand…).
pub fn internal_to_container(internal: usize, window_len: usize) -> Option<usize> {
    if window_len < PLAYER_SECTION {
        return None;
    }
    let from_end = match internal {
        HOTBAR_FIRST..=HOTBAR_LAST => HOTBAR_LAST - internal,
        STORAGE_FIRST..HOTBAR_FIRST => 35 - (internal - STORAGE_FIRST),
        _ => return None,
    };
    Some(window_len - 1 - from_end)
}

/// Décode un slot (protocole 767 / 1.21.1) :
/// itemCount varint ; si > 0 : itemId varint, composants ajoutés, composants retirés.
pub fn read_slot(b: &mut Body) -> Option<Option<ItemStack>> {
    let count = b.varint();
    if count == 0 {
        return Some(None);
    }
    let id = b.varint();
    let added = b.varint().max(0) as usize;
    let removed = b.varint().max(0) as usize;
    for _ in 0..added {
        if !skip_component(b) {
            return None;
        }
    }
    for _ in 0..removed {
        b.varint();
    }
    Some(Some(ItemStack { id, count }))
}

/// Saute la charge utile d'un composant d'item (protocole 767/768).
/// Retourne false uniquement pour un type totalement inconnu (longueur indecidable).
fn skip_component(b: &mut Body) -> bool {
    let ctype = b.varint();
    match ctype {
        // composants NBT (compound/chat)
        0 | 5 | 6 | 9 | 13 | 20 | 22 | 23 | 27 | 31 | 33 | 34 | 35 | 36 | 37 | 38 | 39 | 42
        | 44 | 45 | 46 | 47 | 48 | 53 | 55 => nbt::parse(&mut b.0).is_some(),
        // varint
        1 | 2 | 3 | 8 | 16 | 26 | 28 | 40 | 41 | 50 => {
            b.varint();
            true
        }
        // bool
        4 | 14 | 15 | 17 | 18 | 19 | 21 => {
            b.bool();
            true
        }
        // i32
        24 | 25 => {
            b.i32();
            true
        }
        // liste de composants NBT (lore, can_place_on, can_break, attribute_modifiers, ...)
        7 | 10 | 11 | 12 | 32 | 49 | 51 | 54 => {
            let n = b.varint().max(0) as usize;
            (0..n).all(|_| nbt::parse(&mut b.0).is_some())
        }
        // liste de slots (charged_projectiles, bundle_contents, container)
        29 | 30 | 52 => {
            let n = b.varint().max(0) as usize;
            (0..n).all(|_| read_slot(b).is_some())
        }
        // liste de strings (recipes)
        43 => {
            let n = b.varint().max(0) as usize;
            (0..n).all(|_| {
                b.string();
                true
            })
        }
        _ => false,
    }
}

/// Saute un slot complet (utilisé pour ignorer les ingrédients des recettes).
/// Retourne false si le slot contient un composant non supporté.
pub fn skip_slot(b: &mut Body) -> bool {
    read_slot(b).is_some()
}

/// Écrit un slot dans un corps de paquet (count varint ; si > 0 : id, 0 composants ajoutes, 0 retires).
pub fn write_slot(out: &mut Vec<u8>, slot: Option<(i32, i32)>) {
    match slot {
        None => crate::protocol::write_varint(0, out),
        Some((id, count)) => {
            crate::protocol::write_varint(count, out);
            crate::protocol::write_varint(id, out);
            crate::protocol::write_varint(0, out);
            crate::protocol::write_varint(0, out);
        }
    }
}

/// Corps d'un clic de fenêtre (container_click 767) avec l'item curseur réel du bot.
pub fn window_click_body(
    window_id: u8,
    state_id: i32,
    slot: i16,
    button: i8,
    mode: i32,
    carried: Option<(i32, i32)>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(window_id);
    crate::protocol::write_varint(state_id, &mut out);
    out.extend_from_slice(&slot.to_be_bytes());
    out.push(button as u8);
    crate::protocol::write_varint(mode, &mut out);
    crate::protocol::write_varint(0, &mut out); // changedSlots vide
    write_slot(&mut out, carried); // cursorItem
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::write_varint;

    fn slot_bytes(id: Option<(i32, i32)>) -> Vec<u8> {
        match id {
            None => {
                let mut b = Vec::new();
                write_varint(0, &mut b);
                b
            }
            Some((id, count)) => {
                let mut b = Vec::new();
                write_varint(count, &mut b);
                write_varint(id, &mut b);
                write_varint(0, &mut b); // composants ajoutés
                write_varint(0, &mut b); // composants retirés
                b
            }
        }
    }

    #[test]
    fn lecture_slots_767() {
        let mut body = Vec::new();
        body.push(0); // window id
        write_varint(0, &mut body); // state id
        write_varint(3, &mut body); // 3 slots
        body.extend_from_slice(&slot_bytes(None));
        body.extend_from_slice(&slot_bytes(Some((324, 32)))); // item 324 x32
        body.extend_from_slice(&slot_bytes(None));
        body.extend_from_slice(&slot_bytes(None)); // carried vide
        let mut inv = Inventory::new();
        inv.apply_window_items(&body).unwrap();
        assert_eq!(inv.slots.len(), 3);
        assert_eq!(inv.slots[1].as_ref().map(|s| s.count), Some(32));
        assert_eq!(inv.slots[1].as_ref().map(|s| s.id), Some(324));
    }

    #[test]
    fn find_hotbar_prioritaire() {
        let mut inv = Inventory::new();
        inv.slots.resize(46, None);
        inv.slots[10] = Some(ItemStack { id: 7, count: 1 }); // stockage
        inv.slots[40] = Some(ItemStack { id: 7, count: 1 }); // hotbar
        assert_eq!(inv.find(7), Some(40));
        assert_eq!(inv.held(4).map(|s| s.id), Some(7));
    }

    #[test]
    fn mapping_fenetre_conteneur() {
        // Table de craft 1.21.1 : 46 slots = 10 conteneur (0 résultat + grille 1-9)
        // + 36 joueur, SANS offhand (l'offhand n'existe que dans la fenêtre 0).
        for e in 10..=45 {
            let internal = container_to_internal(e, 46).unwrap();
            assert!(
                (STORAGE_FIRST..=HOTBAR_LAST).contains(&internal),
                "e={} -> {:?}",
                e,
                internal
            );
        }
        assert_eq!(container_to_internal(45, 46), Some(HOTBAR_LAST)); // dernier slot = fin hotbar
        assert_eq!(container_to_internal(37, 46), Some(HOTBAR_FIRST)); // début hotbar
        assert_eq!(container_to_internal(10, 46), Some(STORAGE_FIRST)); // 1er slot joueur = début stockage
        assert_eq!(container_to_internal(36, 46), Some(STORAGE_FIRST + 26)); // fin stockage
        assert_eq!(container_to_internal(9, 46), None); // slot de la grille de craft
        assert_eq!(container_to_internal(0, 46), None); // slot résultat
                                                        // Coffre 63 slots : 27 conteneur + 36 joueur (même section joueur en fin).
        assert_eq!(container_to_internal(62, 63), Some(HOTBAR_LAST));
        assert_eq!(container_to_internal(54, 63), Some(HOTBAR_FIRST));
        assert_eq!(container_to_internal(27, 63), Some(STORAGE_FIRST));
        assert_eq!(container_to_internal(26, 63), None);
    }

    #[test]
    fn mapping_interne_vers_conteneur_inverse() {
        // internal_to_container est l'inverse exact de container_to_internal (fenêtre 46).
        for e in 10..=45 {
            let internal = container_to_internal(e, 46).unwrap();
            assert_eq!(internal_to_container(internal, 46), Some(e));
        }
        assert_eq!(internal_to_container(HOTBAR_LAST, 46), Some(45));
        assert_eq!(internal_to_container(HOTBAR_FIRST, 46), Some(37));
        assert_eq!(internal_to_container(STORAGE_FIRST, 46), Some(10));
        // Hors section joueur : pas de conversion (grille, résultat, armure, offhand).
        assert_eq!(internal_to_container(OFFHAND, 46), None);
        assert_eq!(internal_to_container(0, 46), None);
        assert_eq!(internal_to_container(5, 46), None);
    }

    #[test]
    fn set_slot_0xff_armure_non_inversee() {
        // window -1 (0xff) : indexation brute vanilla 36=bottes … 39=casque, 40=offhand.
        // En interne fenêtre 0 : 5=casque … 8=bottes (l'armure est "tête d'abord").
        let mut inv = Inventory::new();
        inv.slots.resize(46, None);
        for (slot, id) in [
            (36i16, 100),
            (37, 101),
            (38, 102),
            (39, 103),
            (40, 104),
            (0, 105),
            (9, 106),
        ] {
            let mut body = Vec::new();
            body.push(0xff);
            write_varint(0, &mut body); // state id
            body.extend_from_slice(&slot.to_be_bytes());
            body.extend_from_slice(&slot_bytes(Some((id, 1))));
            inv.apply_set_slot(&body).unwrap();
        }
        assert_eq!(inv.slots[8].as_ref().map(|s| s.id), Some(100)); // 36 = bottes → interne 8
        assert_eq!(inv.slots[7].as_ref().map(|s| s.id), Some(101)); // 37 = jambières → 7
        assert_eq!(inv.slots[6].as_ref().map(|s| s.id), Some(102)); // 38 = plastron → 6
        assert_eq!(inv.slots[5].as_ref().map(|s| s.id), Some(103)); // 39 = casque → 5
        assert_eq!(inv.slots[OFFHAND].as_ref().map(|s| s.id), Some(104)); // 40 = offhand
        assert_eq!(inv.slots[HOTBAR_FIRST].as_ref().map(|s| s.id), Some(105)); // 0 = hotbar 0
        assert_eq!(inv.slots[9].as_ref().map(|s| s.id), Some(106)); // 9 = stockage, identique
    }

    #[test]
    fn container_len_apres_window_items() {
        // window_items sur une fenêtre 1 de 46 slots (table de craft) : mémorise (1, 46).
        let mut body = Vec::new();
        body.push(1); // window id
        write_varint(0, &mut body); // state id
        write_varint(46, &mut body); // 46 slots
        for _ in 0..46 {
            body.extend_from_slice(&slot_bytes(None));
        }
        body.extend_from_slice(&slot_bytes(None)); // carried
        let mut inv = Inventory::new();
        inv.apply_window_items(&body).unwrap();
        assert_eq!(inv.container_len(1), Some(46));
        assert_eq!(inv.container_len(2), None);
    }
}
