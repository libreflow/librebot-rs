//! Session client : handshake, login offline, configuration, boucle de jeu.
//! IDs de paquets du protocole 1.21.1 (source : minecraft-data).

use crate::entities::Entities;
use crate::inventory::{window_click_body, Inventory};
use crate::memory::Memory;
use crate::nbt;
use crate::path::find_path;
use crate::protocol::Conn;
use crate::protocol::ReadOutcome::{Eof, Packet};
use crate::protocol::{offline_uuid, write_string, Body, MC_VERSION, PROTOCOL_VERSION};
use crate::world::World;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::TcpStream;

pub(crate) mod ids {
    pub mod login_c {
        pub const DISCONNECT: i32 = 0x00;
        pub const SUCCESS: i32 = 0x02;
        pub const COMPRESS: i32 = 0x03;
    }
    pub mod login_s {
        pub const START: i32 = 0x00;
        pub const ACKNOWLEDGED: i32 = 0x03;
    }
    pub mod config_c {
        pub const DISCONNECT: i32 = 0x02;
        pub const FINISH: i32 = 0x03;
        pub const KEEP_ALIVE: i32 = 0x04;
        pub const PING: i32 = 0x05;
        pub const SELECT_KNOWN_PACKS: i32 = 0x0e;
    }
    pub mod config_s {
        pub const SETTINGS: i32 = 0x00;
        pub const FINISH: i32 = 0x03;
        pub const KEEP_ALIVE: i32 = 0x04;
        pub const PONG: i32 = 0x05;
        pub const SELECT_KNOWN_PACKS: i32 = 0x07;
    }
    #[allow(dead_code)]
    pub mod play_c {
        // IDs protocole 767 (Minecraft 1.21.1) — source : minecraft-data
        pub const WINDOW_ITEMS: i32 = 0x13;
        pub const BLOCK_CHANGE: i32 = 0x09;
        pub const SET_SLOT: i32 = 0x15;
        pub const HELD_ITEM_SLOT_C: i32 = 0x53;
        pub const UNLOAD_CHUNK: i32 = 0x21;
        pub const KICK_DISCONNECT: i32 = 0x1d;
        pub const MAP_CHUNK: i32 = 0x27;
        pub const KEEP_ALIVE: i32 = 0x26;
        pub const LOGIN: i32 = 0x2b;
        pub const POSITION: i32 = 0x40;
        pub const SYSTEM_CHAT: i32 = 0x6c;
        pub const PLAYER_CHAT: i32 = 0x39;
        pub const PLAYER_INFO: i32 = 0x3e;
        pub const SET_HEALTH: i32 = 0x5d;
        pub const EXPERIENCE: i32 = 0x5c;
        pub const GAME_EVENT: i32 = 0x22;
        pub const RESPAWN: i32 = 0x47;
        pub const PLAYER_COMBAT_KILL: i32 = 0x3c;
        pub const PLAYER_COMBAT_END: i32 = 0x3a;
        pub const DECLARE_RECIPES: i32 = 0x77;
        pub const OPEN_WINDOW: i32 = 0x33;
        pub const CLOSE_WINDOW: i32 = 0x12;
        pub const CHUNK_BATCH_START: i32 = 0x0d;
        pub const CHUNK_BATCH_FINISHED: i32 = 0x0c;
        pub const MULTI_BLOCK_CHANGE: i32 = 0x49;
        pub const SET_DEFAULT_SPAWN: i32 = 0x56;
        pub const UPDATE_VIEW_POSITION: i32 = 0x54;
        pub const UPDATE_VIEW_DISTANCE: i32 = 0x55;
        pub const SET_TIME: i32 = 0x64;
        pub const SET_ENTITY_DATA: i32 = 0x58;
        pub const SPAWN_ENTITY: i32 = 0x01;
        pub const REMOVE_ENTITIES: i32 = 0x42;
        pub const ENTITY_MOVE: i32 = 0x2e;
        pub const ENTITY_MOVE_ROT: i32 = 0x2f;
        pub const ENTITY_TELEPORT: i32 = 0x70;
    }
    #[allow(dead_code)]
    pub mod play_s {
        // IDs serverbound 767 — source : minecraft-data
        pub const TELEPORT_CONFIRM: i32 = 0x00;
        pub const CLIENT_COMMAND: i32 = 0x09;
        pub const USE_ENTITY: i32 = 0x16;
        pub const CHAT_MESSAGE: i32 = 0x06;
        pub const CHUNK_BATCH_RECEIVED: i32 = 0x08;
        pub const WINDOW_CLICK: i32 = 0x0e;
        pub const CONTAINER_CLOSE: i32 = 0x0f;
        pub const FLYING: i32 = 0x1d;
        pub const POSITION_LOOK: i32 = 0x1b;
        pub const POSITION: i32 = 0x1a;
        pub const CRAFT_RECIPE: i32 = 0x22;
        pub const BLOCK_DIG: i32 = 0x24;
        pub const HELD_ITEM_SLOT: i32 = 0x2f;
        pub const BLOCK_PLACE: i32 = 0x38;
        pub const USE_ITEM: i32 = 0x39;
        pub const SWING: i32 = 0x36;
        pub const KEEP_ALIVE: i32 = 0x18;
    }
}

pub const GRAVITY: f64 = 32.0;
pub const TERMINAL_VELOCITY: f64 = -78.4;
pub const WALK_SPEED: f64 = 4.3;
/// Apogée ≈ 1,25 bloc : de quoi franchir un muret d'un bloc (sans drag vanilla).
pub const JUMP_VELOCITY: f64 = 8.95;

#[derive(Debug)]
pub enum Event {
    Connected,
    Spawned,
    Disconnected(String),
    Chat(String),
    Died,
    /// Aucun paquet produisant un Event dans cet appel (rafale traitée en
    /// interne, plafond 32 paquets) — la boucle appelante peut yield.
    Idle,
}

pub struct Bot {
    pub(crate) conn: Conn,
    pub username: String,
    pub world: World,
    pub entity_id: Option<i32>,
    pub dimension: Option<String>,
    /// Position des pieds (feet position) du bot.
    pub pos: Option<[f64; 3]>,
    pub yaw: f32,
    pub pitch: f32,
    vy: f64,
    pub inventory: Inventory,
    pub entities: Entities,
    pub on_ground: bool,
    /// Waypoints (x, z) au centre des blocs — chemin en cours.
    path: VecDeque<(f64, f64)>,
    /// Objectif (x, y, z) du chemin en cours — sert à re-pathfinder si bloqué.
    path_goal: Option<(i32, i32, i32)>,
    /// Départ du chemin en cours (pour l'apprentissage des chemins en mémoire).
    path_start: Option<(i32, i32, i32)>,
    /// Waypoints (x, y, z) du chemin en cours, mémorisés si le trajet réussit.
    path_waypoints: Vec<(i32, i32, i32)>,
    /// Compteur global de ticks (durées réelles de minage apprises en mémoire).
    pub tick_count: u64,
    /// Mémoire persistante + apprentissage (blocs mémorisés, chemins appris,
    /// efficacité des outils de minage) — persistée dans `memory.json`.
    pub memory: Memory,
    /// Dernière position connue et compteur d'immobilité (détection de blocage).
    last_pos: [f64; 3],
    stuck_ticks: u32,
    /// Minage en cours : (x, y, z, secondes restantes, séquence, nom du bloc).
    mining: Option<(i32, i32, i32, f64, i32, &'static str, u32)>,
    /// Slot de hotbar sélectionné (pour estimer l'outil en main).
    pub selected_hotbar: usize,
    pub(crate) sequence: i32,
    /// Recettes déclarées par le serveur (declare_recipes) : index = recipeId.
    pub recipes: Vec<String>,
    /// Fenêtre ouverte (table de craft) : windowId, ou None si inventaire seul.
    pub open_window_id: Option<u8>,
    /// Compteur de chunks dans le batch en cours.
    pub(crate) chunks_in_batch: i32,
    /// Blocs passés à l'air par le serveur (block_change confirmé) — preuve de casse.
    /// Borné (purge au-delà de MAX_AIR_CONFIRMED, vidage périodique dans tick).
    pub air_confirmed: HashSet<(i32, i32, i32)>,
    /// Ids de drops déjà tentés sans succès : exclus de `collect_drops` pour ne pas
    /// re-tenter indéfiniment le même drop inaccessible.
    pub(crate) failed_drops: HashSet<i32>,
    /// Vie courante (set_health 0x5d) ; 0 = mort.
    pub health: f32,
    /// true tant que l'écran de mort est affiché (respawn pas encore reçu).
    pub dead: bool,
    /// Dernière sauvegarde périodique de metrics.json (faite dans tick()).
    pub last_metrics_save: std::time::Instant,
}

impl Bot {
    pub async fn connect(host: &str, port: u16, username: &str) -> std::io::Result<Self> {
        let stream = TcpStream::connect((host, port)).await?;
        let mut conn = Conn::new(stream);

        let mut hs = Vec::new();
        crate::protocol::write_varint(PROTOCOL_VERSION, &mut hs);
        write_string(host, &mut hs);
        hs.extend_from_slice(&port.to_be_bytes());
        crate::protocol::write_varint(2, &mut hs);
        conn.send(0x00, &hs).await?;

        let mut ls = Vec::new();
        write_string(username, &mut ls);
        // Protocole 775 (26.1.1) : Login Start = Name (String) + UUID (16 bytes), sans boolean has_uuid
        ls.extend_from_slice(&offline_uuid(username));
        conn.send(ids::login_s::START, &ls).await?;

        loop {
            let pkt = conn.read_packet().await?;
            match pkt {
                Eof => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionAborted,
                        "connexion fermée pendant le login",
                    ))
                }
                Packet(ids::login_c::COMPRESS, body) => {
                    let threshold = Body(&body).varint();
                    conn.set_compression(threshold);
                }
                Packet(ids::login_c::DISCONNECT, body) => {
                    let reason = chat_reason(&body);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionAborted,
                        format!("refusé par le serveur : {}", reason),
                    ));
                }
                Packet(ids::login_c::SUCCESS, body) => {
                    let mut b = Body(&body);
                    let _uuid = b.take(16); // UUID = 16 octets bruts
                    let name = b.string();
                    conn.send(ids::login_s::ACKNOWLEDGED, &[]).await?;
                    let mut bot = Bot {
                        conn,
                        username: name,
                        world: World::new(),
                        entity_id: None,
                        dimension: None,
                        pos: None,
                        yaw: 0.0,
                        pitch: 0.0,
                        vy: 0.0,
                        inventory: Inventory::new(),
                        entities: Entities::new(),
                        on_ground: false,
                        path: VecDeque::new(),
                        path_goal: None,
                        path_start: None,
                        path_waypoints: Vec::new(),
                        tick_count: 0,
                        memory: Memory::load_from_file(),
                        last_pos: [0.0; 3],
                        stuck_ticks: 0,
                        mining: None,
                        selected_hotbar: 0,
                        sequence: 0,
                        recipes: Vec::new(),
                        open_window_id: None,
                        chunks_in_batch: 0,
                        air_confirmed: HashSet::new(),
                        health: 20.0,
                        dead: false,
                        failed_drops: HashSet::new(),
                        last_metrics_save: fresh_save_instant(Instant::now()),
                    };
                    bot.configuration().await?;
                    return Ok(bot);
                }
                Packet(_, _) => {}
            }
        }
    }

    async fn configuration(&mut self) -> std::io::Result<()> {
        loop {
            match self.conn.read_packet().await? {
                Eof => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionAborted,
                        "connexion fermée pendant la configuration",
                    ))
                }
                Packet(ids::config_c::KEEP_ALIVE, body) => {
                    let id = Body(&body).i64();
                    let mut out = Vec::new();
                    out.extend_from_slice(&id.to_be_bytes());
                    self.conn.send(ids::config_s::KEEP_ALIVE, &out).await?;
                }
                Packet(ids::config_c::PING, body) => {
                    let id = Body(&body).i32();
                    let mut out = Vec::new();
                    out.extend_from_slice(&id.to_be_bytes());
                    self.conn.send(ids::config_s::PONG, &out).await?;
                }
                Packet(ids::config_c::SELECT_KNOWN_PACKS, _) => {
                    let mut out = Vec::new();
                    crate::protocol::write_varint(1, &mut out);
                    write_string("minecraft", &mut out);
                    write_string("core", &mut out);
                    write_string(MC_VERSION, &mut out);
                    self.conn
                        .send(ids::config_s::SELECT_KNOWN_PACKS, &out)
                        .await?;
                    let mut settings = Vec::new();
                    write_string("fr_FR", &mut settings); // locale
                    settings.push(8); // viewDistance (i8)
                    crate::protocol::write_varint(0, &mut settings); // chatFlags
                    settings.push(1); // chatColors
                    settings.push(0x7f); // skinParts (u8)
                    crate::protocol::write_varint(1, &mut settings); // mainHand (1=right)
                    settings.push(0); // enableTextFiltering
                    settings.push(0); // enableServerListing
                                      // En 767: pas de particleStatus
                    self.conn.send(ids::config_s::SETTINGS, &settings).await?;
                }
                Packet(ids::config_c::FINISH, _) => {
                    self.conn.send(ids::config_s::FINISH, &[]).await?;
                    return Ok(());
                }
                Packet(ids::config_c::DISCONNECT, body) => {
                    let reason = chat_reason(&body);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionAborted,
                        format!("déconnecté (configuration) : {}", reason),
                    ));
                }
                Packet(_, _) => {}
            }
        }
    }

    pub async fn play_turn(&mut self) -> std::io::Result<Event> {
        // Plafond anti-freeze (régression 3005d38) : max 32 paquets par appel,
        // puis on rend la main (Event::Idle). Sans ça, une rafale de paquets
        // déjà bufferisés (spawn Aternos = centaines de chunks) est traitée
        // en boucle interne sans jamais yield → freeze sans aucun log.
        let mut n = 0u32;
        loop {
            if n >= 32 {
                return Ok(Event::Idle);
            }
            n += 1;
            let pkt = self.conn.read_packet().await?;
            if let Packet(_, _) = &pkt {
                crate::metrics::inc(&crate::metrics::PACKETS_IN);
            }
            let debug = debug_enabled();
            if debug {
                if let Packet(id, body) = &pkt {
                    eprintln!("[pkt] 0x{:02x} ({} o)", id, body.len());
                }
            }
            match pkt {
                Eof => return Ok(Event::Disconnected("connexion fermée".into())),
                Packet(ids::play_c::KEEP_ALIVE, body) => {
                    let id = Body(&body).i64();
                    let mut out = Vec::new();
                    out.extend_from_slice(&id.to_be_bytes());
                    self.conn.send(ids::play_s::KEEP_ALIVE, &out).await?;
                }
                Packet(ids::play_c::LOGIN, body) => {
                    self.apply_login(&body);
                    return Ok(Event::Connected);
                }
                // chunk_batch_start (0x0c en 775) : début d'un batch de chunks
                Packet(ids::play_c::CHUNK_BATCH_START, _) => {
                    self.chunks_in_batch = 0;
                }
                // chunk_batch_finished : répondre chunk_batch_received (float: desired chunks/tick en 767)
                Packet(ids::play_c::CHUNK_BATCH_FINISHED, _) => {
                    let out = 64.0f32.to_be_bytes().to_vec();
                    self.conn
                        .send(ids::play_s::CHUNK_BATCH_RECEIVED, &out)
                        .await
                        .ok();
                    self.chunks_in_batch = 0;
                }
                Packet(ids::play_c::MAP_CHUNK, body) => {
                    self.chunks_in_batch += 1;
                    match self.world.apply_map_chunk(&body) {
                        Ok(()) => {
                            if debug {
                                eprintln!(
                                    "[chunk] OK ({} octets, {} chunks total)",
                                    body.len(),
                                    self.world.chunk_count()
                                );
                            }
                        }
                        Err(e) => eprintln!(
                            "[chunk] ERREUR ({} octets): {} — hex: {:02x?}",
                            body.len(),
                            e,
                            &body[..body.len().min(60)]
                        ),
                    }
                }
                Packet(ids::play_c::UNLOAD_CHUNK, body) => {
                    self.world.apply_unload_chunk(&body);
                }
                // multi_block_change (0x49) : section (x,z,y) + records (stateId << 12 | index YZX)
                Packet(ids::play_c::MULTI_BLOCK_CHANGE, body) => {
                    let mut b = Body(&body);
                    let v = b.i64();
                    let cx = (v >> 42) as i32; // x : 22 bits signés (bits 42-63)
                    let cz = ((v << 22) >> 42) as i32; // z : bits 20-41
                    let sy = ((v << 44) >> 44) as i32; // y (section) : bits 0-19
                    let n = b.varint().max(0) as usize;
                    for _ in 0..n {
                        let rec = b.varint();
                        let state = (rec >> 12) as u32;
                        let idx = rec & 0xFFF;
                        let x = cx * 16 + (idx & 15);
                        let y = sy * 16 + (idx >> 8);
                        let z = cz * 16 + ((idx >> 4) & 15);
                        self.world.set_block_state(x, y, z, state);
                        if crate::blocks_gen::block_name(state) == "air" {
                            air_confirmed_insert(&mut self.air_confirmed, (x, y, z));
                        }
                    }
                }
                Packet(ids::play_c::BLOCK_CHANGE, body) => {
                    let mut b = Body(&body);
                    let (x, y, z) = b.position();
                    let state = b.varint() as u32;
                    self.world.set_block_state(x, y, z, state);
                    if crate::blocks_gen::block_name(state) == "air" {
                        air_confirmed_insert(&mut self.air_confirmed, (x, y, z));
                    }
                }
                Packet(ids::play_c::WINDOW_ITEMS, body) => {
                    if let Err(e) = self.inventory.apply_window_items(&body) {
                        eprintln!("inventaire partiellement illisible : {:?}", e);
                    }
                }
                Packet(ids::play_c::SET_SLOT, body) => {
                    if let Err(e) = self.inventory.apply_set_slot(&body) {
                        eprintln!("set_slot illisible : {:?}", e);
                    }
                }
                Packet(ids::play_c::HELD_ITEM_SLOT_C, _) => {}
                Packet(ids::play_c::POSITION, body) => {
                    let teleport_id = self.apply_position(&body);
                    if let Some(id) = teleport_id {
                        let mut out = Vec::new();
                        crate::protocol::write_varint(id, &mut out);
                        self.conn.send(ids::play_s::TELEPORT_CONFIRM, &out).await?;
                    }
                    // player_loaded : signale que le client est prêt
                    // pas de player_loaded en 767
                    // pas de chunk_batch_received initial non plus (le serveur envoie les chunks directement)
                    return Ok(Event::Spawned);
                }
                Packet(ids::play_c::SYSTEM_CHAT, body) => {
                    let mut rest: &[u8] = &body;
                    let comp = nbt::parse(&mut rest);
                    if let Some(comp) = comp {
                        let t = nbt::text(&comp);
                        if !t.is_empty() {
                            return Ok(Event::Chat(t));
                        }
                    }
                }
                Packet(ids::play_c::PLAYER_CHAT, body) => {
                    if let Some(text) = parse_player_chat(&body) {
                        return Ok(Event::Chat(text));
                    }
                }
                Packet(ids::play_c::KICK_DISCONNECT, body) => {
                    let reason = chat_reason(&body);
                    return Ok(Event::Disconnected(reason));
                }
                // set_health (0x5d) : float vie, varint faim, float saturation
                Packet(ids::play_c::SET_HEALTH, body) => {
                    let mut b = Body(&body);
                    let health = b.f32();
                    let _food = b.varint();
                    let _saturation = b.f32();
                    self.health = health;
                    if health <= 0.0 {
                        self.send_respawn().await?;
                        return Ok(Event::Died);
                    }
                }
                // player_combat_kill (0x3c) : écran de mort
                Packet(ids::play_c::PLAYER_COMBAT_KILL, _) => {
                    self.send_respawn().await?;
                    return Ok(Event::Died);
                }
                // respawn (0x47) : le serveur renvoie le joueur (nouvelle dimension/spawn)
                Packet(ids::play_c::RESPAWN, _) => {
                    self.dead = false;
                    self.health = 20.0;
                }
                // declare_recipes (0x77 en 767) : { count, [ name, type, data... ] }
                Packet(ids::play_c::DECLARE_RECIPES, body) => {
                    self.declare_recipes(&body);
                }
                // open_window (0x33 en 767) : windowId (varint), type (varint), titre (NBT)
                Packet(ids::play_c::OPEN_WINDOW, body) => {
                    let mut b = Body(&body);
                    let window_id = b.varint();
                    let _window_type = b.varint();
                    let _ = crate::nbt::parse(&mut b.0);
                    self.open_window_id = u8::try_from(window_id).ok();
                }
                // close_window (0x12 en 767)
                Packet(ids::play_c::CLOSE_WINDOW, body) => {
                    let mut b = Body(&body);
                    let _window_id = b.u8();
                    self.open_window_id = None;
                }
                Packet(ids::play_c::SPAWN_ENTITY, body) => self.entities.spawn(&body),
                Packet(ids::play_c::REMOVE_ENTITIES, body) => {
                    self.entities.remove(&body);
                }
                Packet(ids::play_c::ENTITY_MOVE, body) => self.entities.move_rel(&body, false),
                Packet(ids::play_c::ENTITY_MOVE_ROT, body) => self.entities.move_rel(&body, true),
                Packet(ids::play_c::ENTITY_TELEPORT, body) => self.entities.teleport(&body),
                Packet(_, _) => {}
            }
        }
    }

    /// declare_recipes (0x77) : compte, puis par recette { nom, type, données typées }.
    /// Seules les recettes entièrement décodables sont enregistrées (index = recipeId).
    fn declare_recipes(&mut self, body: &[u8]) {
        self.recipes = parse_declared_recipe_names(body);
        if debug_enabled() {
            eprintln!("[recipes] {} recettes déclarées", self.recipes.len());
        }
    }

    /// Paquet `login` (0x2b) : entityId, dimension, etc.
    fn apply_login(&mut self, body: &[u8]) {
        let mut b = Body(body);
        self.entity_id = Some(b.i32());
        let _hardcore = b.bool();
        let n_worlds = b.varint() as usize;
        for _ in 0..n_worlds {
            let _ = b.string();
        }
        let _max_players = b.varint();
        let _view = b.varint();
        let _sim = b.varint();
        let _reduced_debug = b.bool();
        let _respawn_screen = b.bool();
        let _limited_crafting = b.bool();
        // En 767, plus de world_id séparé : vient directement le SpawnInfo (worldState).
        if let Some(dim) = Self::parse_world(&mut b) {
            self.dimension = Some(dim);
        }
        let _secure_chat = b.bool();
    }

    /// Partie `SpawnInfo` du login : renvoie le nom de la dimension.
    fn parse_world(b: &mut Body) -> Option<String> {
        let _dimension_id = b.varint(); // SpawnInfo 767 : id de registre (varint) d'abord
        let dimension = b.string(); // puis le nom ("minecraft:overworld")
        b.take(8); // hashedSeed
        let _gamemode = b.u8();
        let _previous = b.u8();
        let _debug = b.bool();
        let _flat = b.bool();
        if b.bool() {
            let _ = b.string();
            b.take(8);
        }
        let _portal_cooldown = b.varint();
        Some(dimension)
    }

    /// Paquet `position` (0x40) : renvoie l'ID de téléport à confirmer.
    fn apply_position(&mut self, body: &[u8]) -> Option<i32> {
        let mut b = Body(body);
        let x = b.f64();
        let y = b.f64();
        let z = b.f64();
        let yaw = b.f32();
        let pitch = b.f32();
        let flags = b.u8();
        let teleport_id = b.varint();
        let cur = self.pos.unwrap_or([0.0, 0.0, 0.0]);
        self.pos = Some([
            if flags & 0x01 != 0 { cur[0] + x } else { x },
            if flags & 0x02 != 0 { cur[1] + y } else { y },
            if flags & 0x04 != 0 { cur[2] + z } else { z },
        ]);
        self.yaw = if flags & 0x08 != 0 {
            self.yaw + yaw
        } else {
            yaw
        };
        self.pitch = if flags & 0x10 != 0 {
            self.pitch + pitch
        } else {
            pitch
        };
        self.vy = 0.0;
        Some(teleport_id)
    }

    /// A* jusqu'à un bloc cible ; le chemin est suivi dans `tick`.
    /// **Lazy + mémoire** : si un chemin a déjà été appris pour ce
    /// (départ → objectif) et que ses waypoints sont toujours valides
    /// (walkable dans le monde chargé), on le réutilise sans relancer l'A*.
    pub async fn goto(&mut self, x: i32, y: i32, z: i32) -> Option<usize> {
        let p = self.pos?;
        let start = (
            p[0].floor() as i32,
            p[1].floor() as i32,
            p[2].floor() as i32,
        );
        let goal = (x, y, z);
        // 1) Chemin appris en mémoire (copié pour relâcher l'emprunt avant mutation).
        let learned = self
            .memory
            .learned_path(start, goal)
            .map(|pm| pm.waypoints.clone());
        if let Some(wps) = learned {
            // Le dernier waypoint est l'objectif lui-même (pas forcément walkable) :
            // on ne valide que les étapes intermédiaires.
            let valid = !wps.is_empty()
                && wps[..wps.len().saturating_sub(1)]
                    .iter()
                    .all(|&(wx, wy, wz)| crate::path::walkable(&self.world, wx, wy, wz));
            if valid {
                self.path = wps
                    .iter()
                    .map(|&(wx, _wy, wz)| (wx as f64 + 0.5, wz as f64 + 0.5))
                    .collect();
                self.path_goal = Some(goal);
                self.path_start = Some(start);
                self.path_waypoints = wps;
                return Some(self.path.len());
            }
            // Chemin appris devenu invalide (terrain changé / chunks déchargés).
            self.memory.record_path_failure(start, goal);
        }
        // 2) A* classique sur le monde chargé.
        match find_path(&self.world, start, goal, crate::path::MAX_EXPANSIONS) {
            Some(path) => {
                if path.is_empty() {
                    // start == goal : trajet de longueur 0, rien à suivre ni à apprendre.
                    self.path.clear();
                    self.path_goal = None;
                    self.path_start = None;
                    self.path_waypoints.clear();
                    return Some(0);
                }
                self.path = path
                    .iter()
                    .map(|&(px, _py, pz)| (px as f64 + 0.5, pz as f64 + 0.5))
                    .collect();
                self.path_waypoints = path;
                self.path_goal = Some(goal);
                self.path_start = Some(start);
                Some(self.path.len())
            }
            None => {
                // Pas de chemin : vider l'ancien chemin pour ne pas le suivre par erreur.
                self.path.clear();
                self.path_goal = None;
                self.path_start = None;
                self.path_waypoints.clear();
                None
            }
        }
    }

    pub fn path_len(&self) -> usize {
        self.path.len()
    }

    /// Drop d'item (entité `minecraft:item`) le plus proche, dans un rayon donné.
    pub fn nearest_drop(&self, radius: f64) -> Option<(i32, [f64; 3])> {
        self.pos.and_then(|p| self.entities.nearest_item(p, radius))
    }

    /// Drop le plus proche en excluant ceux déjà tentés sans succès (`failed_drops`).
    fn nearest_drop_excluding(&self, radius: f64) -> Option<(i32, [f64; 3])> {
        let p = self.pos?;
        nearest_drop_from(
            &self.entities.item_positions(),
            p,
            radius,
            &self.failed_drops,
        )
    }

    /// Ramasse les drops d'items à proximité : se rend sur chaque entité `item`
    /// et attend sa disparition (collect confirmé par le serveur via remove_entities).
    /// Retourne le nombre de drops ramassés.
    pub async fn collect_drops(&mut self, radius: f64) -> usize {
        let dbg = debug_enabled();
        // Attendre l'apparition des drops (le serveur les envoie après la casse du bloc)
        for _ in 0..40 {
            self.drain_packets().await;
            if self.entities.count_items() > 0 {
                break;
            }
            if self.tick(0.05).await.is_err() {
                break;
            }
        }
        if dbg {
            eprintln!(
                "[entities] {} entités suivies, {} drops item",
                self.entities.count(),
                self.entities.count_items()
            );
            if let Some(p) = self.pos {
                for (id, pos) in self.entities.item_positions() {
                    let d = ((pos[0] - p[0]).powi(2)
                        + (pos[1] - p[1]).powi(2)
                        + (pos[2] - p[2]).powi(2))
                    .sqrt();
                    eprintln!(
                        "[entities] item #{id} à {d:.1} blocs ({:.1}, {:.1}, {:.1})",
                        pos[0], pos[1], pos[2]
                    );
                }
            }
        }
        let mut got = 0;
        for _ in 0..10 {
            // On exclut les drops déjà tentés sans succès : sinon le drop le plus
            // proche inaccessible serait re-tenté à chaque itération.
            let Some((id, pos)) = self.nearest_drop_excluding(radius) else {
                break;
            };
            if dbg {
                eprintln!(
                    "[entities] drop #{id} en ({:.1}, {:.1}, {:.1})",
                    pos[0], pos[1], pos[2]
                );
            }
            let (tx, ty, tz) = (
                pos[0].floor() as i32,
                pos[1].floor() as i32,
                pos[2].floor() as i32,
            );
            if self.goto(tx, ty, tz).await.is_none() {
                // Drop inaccessible : on l'exclut pour ne pas le re-tenter indéfiniment.
                self.failed_drops.insert(id);
                continue; // on essaie le suivant
            }
            let mut picked = false;
            for _ in 0..100 {
                self.drain_packets().await;
                if !self.entities.contains(id) {
                    picked = true;
                    break;
                }
                if self.tick(0.05).await.is_err() {
                    break;
                }
            }
            if picked {
                got += 1;
            } else {
                self.failed_drops.insert(id);
                break;
            }
        }
        got
    }

    /// Commence à miner un bloc (durée basée sur la dureté, mains nues).
    pub async fn dig(&mut self, x: i32, y: i32, z: i32) -> Option<f64> {
        let state = self.world.block_state(x, y, z)?;
        let face: i8 = 0;
        let seq = self.sequence + 1;
        self.sequence = seq;
        let mut b = Vec::new();
        crate::protocol::write_varint(0, &mut b);
        crate::protocol::write_position(x, y, z, &mut b);
        b.push(face as u8);
        crate::protocol::write_varint(seq, &mut b);
        self.conn.send(ids::play_s::BLOCK_DIG, &b).await.ok()?;
        let held = self.inventory.held(self.selected_hotbar).map(|s| s.id);
        let name = crate::blocks_gen::block_name(state);
        // L'outil en main convient-il au bloc ? 1) meilleur outil appris en mémoire
        // pour ce bloc, 2) sinon classe d'outil par bloc (log→hache, terre→pelle,
        // pierre/minerai→pioche) — et non plus seulement "contient pickaxe".
        let tool_ok = held
            .map(|id| {
                let held_name = crate::items_gen::item_name(id);
                if let Some((best, _avg)) = self.memory.best_tool(name) {
                    held_name == best
                } else {
                    tool_class_ok(held_name, name)
                }
            })
            .unwrap_or(false);
        let total = crate::blocks_gen::break_time_secs_with(state, tool_ok);
        self.mining = Some((x, y, z, total, seq, name, 0));
        Some(total)
    }

    /// Pose le bloc de la main sur la face `face` (0=bas..5=haut) du bloc support.
    pub async fn place(&mut self, x: i32, y: i32, z: i32, face: i32) -> std::io::Result<()> {
        let (_dx, _dy, _dz) = match face {
            0 => (0, -1, 0),
            1 => (0, 1, 0),
            2 => (0, 0, -1),
            3 => (0, 0, 1),
            4 => (-1, 0, 0),
            5 => (1, 0, 0),
            _ => (0, 1, 0),
        };
        let seq = self.sequence + 1;
        self.sequence = seq;
        let mut b = Vec::new();
        crate::protocol::write_varint(0, &mut b);
        crate::protocol::write_position(x, y, z, &mut b);
        crate::protocol::write_varint(face, &mut b);
        b.extend_from_slice(&0.5f32.to_be_bytes());
        b.extend_from_slice(&0.5f32.to_be_bytes());
        b.extend_from_slice(&0.5f32.to_be_bytes());
        b.push(0);
        crate::protocol::write_varint(seq, &mut b);
        self.conn.send(ids::play_s::BLOCK_PLACE, &b).await
    }

    /// Sélectionne un slot de la hotbar (0-8) comme item en main.
    pub async fn select_hotbar(&mut self, hotbar_index: usize) -> std::io::Result<()> {
        let mut b = Vec::new();
        b.extend_from_slice(&(hotbar_index as i16).to_be_bytes());
        self.conn.send(ids::play_s::HELD_ITEM_SLOT, &b).await?;
        self.selected_hotbar = hotbar_index.min(8);
        Ok(())
    }

    /// Clic gauche (ramasser/poser un stack) sur un slot de la fenêtre 0.
    /// Retourne l'état d'inventaire utilisé.
    pub async fn click_slot(&mut self, slot: i16) -> std::io::Result<i32> {
        let carried = self.inventory.carried.clone().map(|s| (s.id, s.count));
        self.click_window_carried(0, slot, 0, 0, carried).await
    }

    /// Clic dans une fenêtre avec un item curseur explicite (suivi local du craft).
    pub async fn click_window_carried(
        &mut self,
        window_id: u8,
        slot: i16,
        button: i8,
        mode: i32,
        carried: Option<(i32, i32)>,
    ) -> std::io::Result<i32> {
        let state = self.inventory.state_id;
        let body = window_click_body(window_id, state, slot, button, mode, carried);
        self.conn.send(ids::play_s::WINDOW_CLICK, &body).await?;
        Ok(state)
    }

    /// Le minage en cours est-il terminé ?
    pub fn mining_done(&self) -> bool {
        self.mining.is_none()
    }

    /// Pas de simulation : avance du chemin, saut sur obstacle, gravité, contact au sol.
    /// Lit et traite tous les paquets en attente sans bloquer (drain).
    /// À appeler régulièrement pendant les actions longues pour garder le monde à jour.
    pub async fn drain_packets(&mut self) {
        // Lire jusqu'à 300 paquets ou timeout de 50ms sans données
        for _ in 0..300 {
            match tokio::time::timeout(std::time::Duration::from_millis(50), self.play_turn()).await
            {
                Ok(Ok(_)) => continue,
                Ok(Err(_)) => break,
                Err(_) => break, // timeout = plus rien en attente
            }
        }
    }

    pub async fn tick(&mut self, dt: f64) -> std::io::Result<()> {
        self.tick_count += 1;
        // Sauvegarde périodique des métriques + mémoire (toutes les 60 s) — dans
        // tick(), appelé aussi pendant les longues missions, pour ne rien perdre
        // en cas de crash/kill du process.
        if self.last_metrics_save.elapsed().as_secs() >= 60 {
            crate::metrics::save_to_file();
            self.memory.save_to_file();
            // Purge périodique des confirmations de casse (elles sont consommées
            // en quelques ticks ; évite une croissance sans fin du HashSet).
            self.air_confirmed.clear();
            if debug_enabled() {
                let ls = self.world.lazy_stats();
                eprintln!(
                    "[lazy] hits={} misses={} decodes={} evictions={} cache={} raw={} o | mem: {} blocs, {} chemins, {} minages",
                    ls.cache_hits, ls.cache_misses, ls.decodes, ls.evictions, ls.cached_sections, ls.raw_bytes,
                    self.memory.blocks.len(), self.memory.paths.len(), self.memory.mining_samples
                );
            }
            self.last_metrics_save = std::time::Instant::now();
        }
        let Some(p) = self.pos else { return Ok(()) };
        let mut pos = p;
        let mut moved = false;

        if let Some(&(tx, tz)) = self.path.front() {
            let dx = tx - pos[0];
            let dz = tz - pos[2];
            let dist = (dx * dx + dz * dz).sqrt();
            if dist < 0.25 {
                self.path.pop_front();
            } else {
                let step = (WALK_SPEED * dt).min(dist);
                let ux = dx / dist;
                let uz = dz / dist;
                let nx = pos[0] + ux * step;
                let nz = pos[2] + uz * step;
                let cx = nx.floor() as i32;
                let cz = nz.floor() as i32;
                let fy = (pos[1] + 0.01).floor() as i32;
                let blocked =
                    self.world.is_solid(cx, fy, cz) || self.world.is_solid(cx, fy + 1, cz);
                if !blocked {
                    pos[0] = nx;
                    pos[2] = nz;
                    // Convention Minecraft : yaw 0 = +Z, forward = (-sin(yaw), cos(yaw)).
                    self.yaw = (-dx).atan2(dz) as f32;
                    moved = true;
                } else if self.on_ground {
                    self.vy = JUMP_VELOCITY;
                    self.on_ground = false;
                    self.stuck_ticks = 0; // un saut en cours n'est pas un blocage
                }
            }
        }

        // Chemin arrivé à terme (plus aucun waypoint) : apprendre le trajet en mémoire.
        // Un trajet de longueur 0 (start == goal, chemin vide) n'apprend rien.
        if self.path.is_empty() {
            if let (Some(s), Some(g)) = (self.path_start.take(), self.path_goal.take()) {
                if s != g {
                    let wps = std::mem::take(&mut self.path_waypoints);
                    self.memory.record_path(s, g, &wps);
                }
            }
        }

        if self.on_ground {
            let support = (pos[1] - 0.001).floor() as i32;
            let (fx, fz) = (pos[0].floor() as i32, pos[2].floor() as i32);
            if !(support >= crate::world::MIN_Y && self.world.is_solid(fx, support, fz)) {
                self.on_ground = false;
            }
        }

        if !self.on_ground {
            self.vy = (self.vy - GRAVITY * dt).max(TERMINAL_VELOCITY);
            let raw_y = pos[1] + self.vy * dt;
            let mut final_y = raw_y.max(crate::world::MIN_Y as f64);
            let (fx, fz) = (pos[0].floor() as i32, pos[2].floor() as i32);
            if self.vy < 0.0 {
                // Balayer TOUS les blocs traversés entre l'ancien et le nouveau y :
                // a vitesse terminale (~3,9 blocs/tick) on peut traverser un bloc sinon.
                let y_top = (pos[1] - 0.001).floor() as i32;
                let y_bottom = (final_y - 0.001).floor() as i32;
                for by in y_bottom..=y_top {
                    if by >= crate::world::MIN_Y && self.world.is_solid(fx, by, fz) {
                        let top = by as f64 + 1.0;
                        if top <= pos[1] + 0.001 {
                            final_y = top;
                            if !self.on_ground {
                                self.on_ground = true;
                                println!(
                                    "atterri sur {} en ({:.2}, {}, {:.2})",
                                    self.world.block_name(fx, by, fz).unwrap_or("?"),
                                    pos[0],
                                    top,
                                    pos[2]
                                );
                            }
                            self.vy = 0.0;
                            break;
                        }
                    }
                }
            } else if self.vy > 0.0 {
                // Montee : collision avec le plafond (tete a pos[1] + 1.8).
                let head_old = (pos[1] + 1.8 - 0.001).floor() as i32;
                let head_new = (final_y + 1.8 - 0.001).floor() as i32;
                for by in head_old..=head_new {
                    if self.world.is_solid(fx, by, fz) {
                        final_y = by as f64 - 1.8;
                        self.vy = 0.0;
                        break;
                    }
                }
            }
            pos[1] = final_y;
            moved = true;
        }

        self.pos = Some(pos);
        // Détection de blocage : si un chemin est en cours mais qu'on n'avance plus,
        // re-calculer un chemin depuis la position courante vers l'objectif.
        if !self.path.is_empty() {
            let cur = pos;
            let d = ((cur[0] - self.last_pos[0]).powi(2)
                + (cur[1] - self.last_pos[1]).powi(2)
                + (cur[2] - self.last_pos[2]).powi(2))
            .sqrt();
            if d < 0.02 {
                self.stuck_ticks += 1;
            } else {
                self.stuck_ticks = 0;
            }
            if self.stuck_ticks > 40 {
                self.stuck_ticks = 0;
                let start = (
                    cur[0].floor() as i32,
                    cur[1].floor() as i32,
                    cur[2].floor() as i32,
                );
                let goal = self.path_goal;
                let new_path = goal
                    .and_then(|g| find_path(&self.world, start, g, crate::path::MAX_EXPANSIONS));
                match new_path {
                    Some(path) => {
                        self.path = path
                            .iter()
                            .map(|&(px, _py, pz)| (px as f64 + 0.5, pz as f64 + 0.5))
                            .collect();
                        self.path_waypoints = path;
                        self.path_start = Some(start);
                    }
                    None => {
                        self.path.clear();
                        self.path_goal = None;
                        self.path_start = None;
                        self.path_waypoints.clear();
                    }
                }
            }
            self.last_pos = cur;
        }
        if moved {
            self.send_position().await?;
        }
        // client_tick_end (0x0d en 775) : envoyé à chaque tick pour débloquer l'envoi des chunks
        // tick_end désactivé en 767
        if let Some((x, y, z, remaining, seq, name, attempts)) = self.mining {
            let remaining = remaining - dt;
            if remaining <= 0.0 {
                // Renvoyer FINISH_DIGGING jusqu'à confirmation serveur (block_change air),
                // avec un plafond pour ne pas spammer un bloc incassable.
                let mut b = Vec::new();
                crate::protocol::write_varint(2, &mut b);
                crate::protocol::write_position(x, y, z, &mut b);
                b.push(0u8);
                crate::protocol::write_varint(seq, &mut b);
                self.conn.send(ids::play_s::BLOCK_DIG, &b).await?;
                if self.air_confirmed.contains(&(x, y, z)) || attempts >= 100 {
                    self.mining = None;
                    self.world.set_block_state(x, y, z, 0);
                    if self.air_confirmed.contains(&(x, y, z)) {
                        println!("miné {} en ({}, {}, {})", name, x, y, z);
                    } else {
                        println!("minage abandonné (non confirmé) en ({}, {}, {})", x, y, z);
                    }
                } else {
                    self.mining = Some((x, y, z, 0.05, seq, name, attempts + 1));
                }
            } else {
                self.mining = Some((x, y, z, remaining, seq, name, attempts));
            }
        }
        Ok(())
    }

    pub async fn send_position(&mut self) -> std::io::Result<()> {
        let Some(p) = self.pos else { return Ok(()) };
        let mut b = Vec::with_capacity(41);
        b.extend_from_slice(&p[0].to_be_bytes());
        b.extend_from_slice(&p[1].to_be_bytes());
        b.extend_from_slice(&p[2].to_be_bytes());
        b.extend_from_slice(&self.yaw.to_be_bytes());
        b.extend_from_slice(&self.pitch.to_be_bytes());
        b.push(self.on_ground as u8);
        self.conn.send(ids::play_s::POSITION_LOOK, &b).await
    }

    /// Envoie `client_command` (0x09) action 0 = PERFORM_RESPAWN : demande le respawn
    /// apres la mort. Idempotent tant que le serveur n'a pas renvoyé `respawn` (0x47).
    pub async fn send_respawn(&mut self) -> std::io::Result<()> {
        if self.dead {
            return Ok(());
        }
        self.dead = true;
        self.health = 0.0;
        let mut out = Vec::new();
        crate::protocol::write_varint(0, &mut out);
        self.conn.send(ids::play_s::CLIENT_COMMAND, &out).await
    }

    pub async fn say(&mut self, message: &str) -> std::io::Result<()> {
        let mut b = Vec::new();
        write_string(message, &mut b);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO);
        b.extend_from_slice(&(now.as_millis() as i64).to_be_bytes()); // timestamp
        b.extend_from_slice(&0i64.to_be_bytes()); // salt
        b.push(0); // signature: None (option bool = false)
        crate::protocol::write_varint(0, &mut b); // offset
        b.extend_from_slice(&[0u8; 3]); // acknowledged (3 bytes)
        self.conn.send(ids::play_s::CHAT_MESSAGE, &b).await
    }
}

fn debug_enabled() -> bool {
    static DBG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DBG.get_or_init(|| std::env::var_os("LIBREBOT_DEBUG").is_some())
}

/// Instant initial de `last_metrics_save` : 30 s dans le passé, SANS panique si
/// l'uptime du process est < 30 s (Instant::now() - 30s underflow → checked_sub).
fn fresh_save_instant(now: Instant) -> Instant {
    now.checked_sub(Duration::from_secs(30)).unwrap_or(now)
}

/// Plafond de `air_confirmed` : au-delà, on purge entièrement (les entrées sont
/// consommées en quelques ticks, garder les vieilles positions ne sert à rien).
const MAX_AIR_CONFIRMED: usize = 4096;

/// Insère une position confirmée à l'air, avec purge si le plafond est atteint.
fn air_confirmed_insert(set: &mut HashSet<(i32, i32, i32)>, pos: (i32, i32, i32)) {
    if set.len() >= MAX_AIR_CONFIRMED {
        set.clear();
    }
    set.insert(pos);
}

/// Drop d'item le plus proche de `from` dans `radius`, en excluant les ids déjà
/// tentés sans succès (`excluded`) — sinon on re-tente indéfiniment le même drop.
fn nearest_drop_from(
    candidates: &[(i32, [f64; 3])],
    from: [f64; 3],
    radius: f64,
    excluded: &HashSet<i32>,
) -> Option<(i32, [f64; 3])> {
    let dist2 = |p: [f64; 3]| {
        (p[0] - from[0]).powi(2) + (p[1] - from[1]).powi(2) + (p[2] - from[2]).powi(2)
    };
    candidates
        .iter()
        .filter(|(id, _)| !excluded.contains(id))
        .filter(|(_, p)| dist2(*p) <= radius * radius)
        .min_by(|(_, a), (_, b)| {
            dist2(*a)
                .partial_cmp(&dist2(*b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .copied()
}

/// Noms des recettes d'un paquet `declare_recipes` qu'on a pu décoder entièrement.
/// Une recette dont les données sont illisibles n'est PAS enregistrée (sinon les
/// index ne correspondraient plus aux recipeId du serveur) et on s'arrête là.
fn parse_declared_recipe_names(body: &[u8]) -> Vec<String> {
    let mut b = Body(body);
    let n = b.varint().max(0) as usize;
    let mut names = Vec::new();
    for _ in 0..n {
        let name = b.string();
        let rtype = b.varint();
        if skip_recipe_data(&mut b, rtype) {
            names.push(name);
        } else {
            eprintln!(
                "[recipes] type {} non supporté à {} — recette ignorée",
                rtype, name
            );
            break;
        }
    }
    names
}

/// Classe d'outil adaptée à un bloc (pour estimer le temps de casse dans `dig`) :
/// hache pour le bois, pelle pour la terre/sable, pioche pour la pierre/minerais.
/// Retourne true si l'outil tenu (`held_name`, ex: "iron_axe") convient au bloc.
/// Sans classe spécifique (verre, feuilles…), tout outil convient.
fn tool_class_ok(held_name: &str, block_name: &str) -> bool {
    let class: Option<&str> = if block_name.ends_with("_log")
        || block_name.ends_with("_wood")
        || block_name.ends_with("_stem")
        || block_name.ends_with("_hyphae")
        || matches!(
            block_name,
            "crafting_table"
                | "chest"
                | "trapped_chest"
                | "barrel"
                | "bookshelf"
                | "note_block"
                | "jukebox"
                | "smithing_table"
                | "fletching_table"
                | "cartography_table"
                | "loom"
                | "composter"
                | "ladder"
        ) {
        Some("axe")
    } else if matches!(
        block_name,
        "dirt"
            | "grass_block"
            | "sand"
            | "red_sand"
            | "gravel"
            | "clay"
            | "mud"
            | "muddy_mangrove_roots"
            | "soul_sand"
            | "soul_soil"
            | "snow"
            | "snow_block"
            | "mycelium"
            | "podzol"
            | "dirt_path"
            | "farmland"
    ) {
        Some("shovel")
    } else if block_name.contains("ore")
        || matches!(
            block_name,
            "stone"
                | "cobblestone"
                | "deepslate"
                | "andesite"
                | "diorite"
                | "granite"
                | "tuff"
                | "bedrock"
                | "obsidian"
                | "crying_obsidian"
                | "netherrack"
                | "basalt"
                | "blackstone"
                | "end_stone"
                | "end_stone_bricks"
                | "quartz_block"
                | "purpur_block"
                | "stone_bricks"
                | "deepslate_bricks"
                | "nether_bricks"
                | "bricks"
                | "furnace"
                | "blast_furnace"
                | "smoker"
                | "anvil"
        )
        || block_name.ends_with("_bricks")
    {
        Some("pickaxe")
    } else {
        None
    };
    match class {
        // Comparaison par partie ("iron_axe" contient "axe") : "pickaxe" ne contient
        // PAS "axe" comme partie, donc une pioche ne convient pas pour du bois.
        Some(c) => held_name.split('_').any(|part| part == c),
        None => true,
    }
}

/// Saute les données d'une recette declare_recipes selon son type (protocole 767).
/// Retourne false si le type (ou un ingrédient) est indécodable.
fn skip_recipe_data(b: &mut Body, rtype: i32) -> bool {
    match rtype {
        0 => {
            // crafting_shaped : group, category, w, h, w*h ingrédients, résultat, showNotification
            let _group = b.string();
            let _category = b.varint();
            let w = b.varint().max(0) as usize;
            let h = b.varint().max(0) as usize;
            (0..w.saturating_mul(h)).all(|_| skip_ingredient(b)) && skip_slot(b) && {
                let _show_notification = b.bool();
                true
            }
        }
        1 => {
            // crafting_shapeless : group, category, n ingrédients, résultat
            let _group = b.string();
            let _category = b.varint();
            let n = b.varint().max(0) as usize;
            (0..n).all(|_| skip_ingredient(b)) && skip_slot(b)
        }
        2..=15 | 23 => {
            // recettes spéciales (teinture, réparation...) : catégorie seule
            let _category = b.varint();
            true
        }
        16..=19 => {
            // smelting/blasting/smoking/campfire : group, cat, ingrédient, résultat, xp, temps
            let _group = b.string();
            let _category = b.varint();
            skip_ingredient(b) && skip_slot(b) && {
                let _exp = b.f32();
                let _time = b.varint();
                true
            }
        }
        20 => {
            // stonecutting : group, ingrédient, résultat
            let _group = b.string();
            skip_ingredient(b) && skip_slot(b)
        }
        21 | 22 => {
            // smithing_transform / smithing_trim : template, base, addition (+ résultat si transform)
            skip_ingredient(b)
                && skip_ingredient(b)
                && skip_ingredient(b)
                && (rtype != 21 || skip_slot(b))
        }
        _ => false,
    }
}

fn skip_ingredient(b: &mut Body) -> bool {
    let n = b.varint().max(0) as usize;
    (0..n).all(|_| skip_slot(b))
}

fn skip_slot(b: &mut Body) -> bool {
    crate::inventory::skip_slot(b)
}

/// Paquet `player_chat` (0x39) : "<pseudo> message" (best effort).
/// Suppose le chat type référencé par ID (registre synchronisé en configuration).
fn parse_player_chat(body: &[u8]) -> Option<String> {
    let mut b = Body(body);
    let _sender_uuid = b.take(16);
    let _index = b.varint();
    if b.bool() {
        b.take(256);
    }
    let message = b.string();
    let _timestamp = b.i64();
    let _salt = b.i64();
    let previous = b.varint().max(0) as usize;
    for _ in 0..previous {
        let _id = b.varint();
        if b.bool() {
            b.take(256);
        }
    }
    if b.bool() {
        nbt::parse(&mut b.0);
    }
    let filter_type = b.varint();
    if filter_type == 2 {
        let n = b.varint() as usize;
        b.take(n * 8);
    }
    let _chat_type_id = b.varint();
    let sender = nbt::parse(&mut b.0)
        .map(|n| nbt::text(&n))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "?".into());
    if b.bool() {
        nbt::parse(&mut b.0);
    }
    Some(format!("<{}> {}", sender, message))
}

fn chat_reason(body: &[u8]) -> String {
    // Composant de chat = NBT en 767 : essayer NBT d'abord, puis string brute
    let mut buf: &[u8] = body;
    if let Some(n) = nbt::parse(&mut buf) {
        let t = nbt::text(&n);
        if !t.is_empty() {
            return t;
        }
    }
    let mut b = Body(body);
    let as_string = b.string();
    if !as_string.is_empty() && as_string.len() < 1000 {
        return as_string;
    }
    // Dernier recours : hex dump
    format!("<raison illisible: {} octets>", body.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{write_string, write_varint};

    #[test]
    fn fresh_save_instant_sans_panic() {
        // L'uptime du process de test peut être < 30 s : checked_sub doit rendre
        // `now` au lieu de paniquer (l'ancien `now - 30s` underflow).
        let now = Instant::now();
        let v = fresh_save_instant(now);
        assert!(v <= now);
        match now.checked_duration_since(v) {
            Some(d) => assert!(d == Duration::ZERO || d == Duration::from_secs(30)),
            None => panic!("fresh_save_instant ne doit pas dépasser now"),
        }
    }

    #[test]
    fn air_confirmed_taille_bornee() {
        let mut s = HashSet::new();
        for i in 0..(MAX_AIR_CONFIRMED as i32 + 500) {
            air_confirmed_insert(&mut s, (i, 0, 0));
        }
        assert!(s.len() <= MAX_AIR_CONFIRMED, "purge au plafond atteinte");
        // Après la purge, les dernières entrées sont bien présentes.
        assert!(s.contains(&(MAX_AIR_CONFIRMED as i32 + 499, 0, 0)));
    }

    #[test]
    fn nearest_drop_exclut_les_echecs() {
        let from = [0.0, 0.0, 0.0];
        let candidates: Vec<(i32, [f64; 3])> = vec![
            (1, [1.0, 0.0, 0.0]),
            (2, [5.0, 0.0, 0.0]),
            (3, [50.0, 0.0, 0.0]), // hors rayon
        ];
        let mut excluded = HashSet::new();
        // Le plus proche (id 1) est disponible.
        assert_eq!(
            nearest_drop_from(&candidates, from, 8.0, &excluded),
            Some((1, [1.0, 0.0, 0.0]))
        );
        // id 1 tenté sans succès → on passe au suivant (id 2), pas de re-tentative.
        excluded.insert(1);
        assert_eq!(
            nearest_drop_from(&candidates, from, 8.0, &excluded),
            Some((2, [5.0, 0.0, 0.0]))
        );
        // Tous les drops dans le rayon exclus → None (id 3 est hors rayon).
        excluded.insert(2);
        assert_eq!(nearest_drop_from(&candidates, from, 8.0, &excluded), None);
        // Rayon plus grand : id 3 redevient candidat.
        assert_eq!(
            nearest_drop_from(&candidates, from, 60.0, &excluded),
            Some((3, [50.0, 0.0, 0.0]))
        );
    }

    #[test]
    fn declare_recipes_ne_garde_que_les_decodables() {
        let mut body = Vec::new();
        write_varint(3, &mut body); // 3 recettes déclarées
                                    // Recette 1 : crafting_shaped (type 0) valide, 1x1.
        write_string("minecraft:test_a", &mut body);
        write_varint(0, &mut body); // crafting_shaped
        write_string("", &mut body); // group
        write_varint(0, &mut body); // category
        write_varint(1, &mut body); // width
        write_varint(1, &mut body); // height
        write_varint(0, &mut body); // 1 ingrédient, liste vide (count 0)
        write_varint(0, &mut body); // résultat : slot vide
        body.push(0); // showNotification = false
                      // Recette 2 : type inconnu (99) → données illisibles → PAS enregistrée.
        write_string("minecraft:test_b", &mut body);
        write_varint(99, &mut body);
        // Recette 3 : jamais atteinte (break après l'échec).
        write_string("minecraft:test_c", &mut body);
        write_varint(1, &mut body);
        let names = parse_declared_recipe_names(&body);
        assert_eq!(names, vec!["minecraft:test_a".to_string()]);
        // Paquet vide / count 0 → liste vide.
        let mut empty = Vec::new();
        write_varint(0, &mut empty);
        assert!(parse_declared_recipe_names(&empty).is_empty());
    }

    #[test]
    fn tool_class_ok_par_bloc() {
        // Bois → hache (et "pickaxe" ne doit PAS compter comme "axe").
        assert!(tool_class_ok("iron_axe", "oak_log"));
        assert!(tool_class_ok("wooden_axe", "spruce_wood"));
        assert!(!tool_class_ok("iron_pickaxe", "oak_log"));
        assert!(!tool_class_ok("hand", "oak_log"));
        // Terre/sable → pelle.
        assert!(tool_class_ok("wooden_shovel", "dirt"));
        assert!(tool_class_ok("iron_shovel", "gravel"));
        assert!(!tool_class_ok("wooden_shovel", "stone"));
        // Pierre/minerais → pioche.
        assert!(tool_class_ok("stone_pickaxe", "iron_ore"));
        assert!(tool_class_ok("wooden_pickaxe", "cobblestone"));
        assert!(tool_class_ok("diamond_pickaxe", "deepslate_diamond_ore"));
        assert!(!tool_class_ok("hand", "stone"));
        assert!(!tool_class_ok("iron_axe", "obsidian"));
        // Pas de classe spécifique → tout outil convient.
        assert!(tool_class_ok("hand", "glass"));
        assert!(tool_class_ok("stick", "oak_leaves"));
    }
}
