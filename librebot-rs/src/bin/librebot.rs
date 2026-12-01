//! librebot-rs : bot Minecraft Java Edition (client protocole natif Rust).

use librebot_rs::bot::{Bot, Event};
use librebot_rs::config::Config;
use librebot_rs::protocol::PROTOCOL_VERSION;
use std::path::PathBuf;
use tokio::sync::mpsc;
use tracing::{error, info, warn};

#[tokio::main]
async fn main() {
    // Logging structuré (console + logs/bot-*.log rotatifs) + hook de panic :
    // installé AVANT tout le reste pour capter même un panic au démarrage.
    librebot_rs::log::init();
    librebot_rs::metrics::load_from_file();
    info!("librebot-rs démarre (protocole {PROTOCOL_VERSION})");

    let mut host = None;
    let mut port = None;
    let mut username = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--host" => host = args.next(),
            "--port" => port = args.next().and_then(|v| v.parse().ok()),
            "--username" => username = args.next(),
            _ => {}
        }
    }
    // config.json lu à côté de l'exécutable (et non relatif au CWD) : le bot
    // trouve sa configuration quel que soit le répertoire de lancement.
    let cfg_path = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("config.json")))
        .unwrap_or_else(|| PathBuf::from("config.json"));
    let cfg = Config::load(&cfg_path, host.as_deref(), port, username.as_deref());

    info!(
        "cible {}:{} en tant que {}",
        cfg.host, cfg.port, cfg.username
    );

    // Backoff exponentiel : délai doublé à chaque échec (cap 5 min), remis à
    // zéro si la session précédente a tenu au moins 1 min (serveur sain).
    let mut backoff = cfg.reconnect_secs.max(1);
    loop {
        let session_start = std::time::Instant::now();
        match Bot::connect(&cfg.host, cfg.port, &cfg.username).await {
            Ok(bot) => {
                librebot_rs::metrics::inc(&librebot_rs::metrics::SESSIONS);
                info!("session démarrée");
                session(bot).await;
                librebot_rs::metrics::save_to_file();
                warn!("session terminée, reconnexion…");
            }
            Err(e) => {
                librebot_rs::metrics::inc(&librebot_rs::metrics::RECONNECTS);
                warn!("connexion impossible : {e}");
            }
        }
        if session_start.elapsed().as_secs() >= 60 {
            backoff = cfg.reconnect_secs.max(1);
        }
        info!("reconnexion dans {} s (Ctrl-C pour arrêter)", backoff);
        tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
        backoff = backoff.saturating_mul(2).min(300);
    }
}

async fn session(bot: Bot) {
    let (tx, mut rx) = mpsc::channel::<String>(16);
    std::thread::spawn(move || {
        use std::io::BufRead;
        let stdin = std::io::stdin();
        let reader = std::io::BufReader::new(stdin.lock());
        for line in reader.lines() {
            match line {
                Ok(l) if !l.trim().is_empty() => {
                    if tx.blocking_send(l.trim().to_string()).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
    });

    let mut bot = bot;
    info!(
        "mémoire chargée: {} blocs mémorisés, {} chemins appris, {} échantillons de minage",
        bot.memory.blocks.len(),
        bot.memory.paths.len(),
        bot.memory.mining_samples
    );
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(50));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Watchdog réseau : instant du dernier paquet reçu. Si le serveur reste
    // muet > 30 s (TCP ouvert mais plus rien), on force la reconnexion.
    let mut last_packet = std::time::Instant::now();
    let mut hb: u64 = 0;
    loop {
        tokio::select! {
            ev = bot.play_turn() => {
                // tout paquet (ou erreur) réseau = preuve de vie du serveur
                last_packet = std::time::Instant::now();
                match ev {
                Ok(Event::Connected) => {
                    info!("[{}] dans le monde {} (entité {:?})", bot.username, bot.dimension.as_deref().unwrap_or("?"), bot.entity_id);
                    // Lancer la mission survie automatiquement
                    info!("--- Démarrage de la mission survie ---");
                    let r1 = bot.phase_wood().await;
                    info!("Phase bois: {}", if r1 { "OK" } else { "ÉCHEC" });
                    if r1 {
                        let r2 = bot.phase_stone().await;
                        info!("Phase pierre: {}", if r2 { "OK" } else { "ÉCHEC" });
                        if r2 {
                            let r3 = bot.phase_iron().await;
                            info!("Phase fer: {}", if r3 { "OK" } else { "ÉCHEC" });
                        }
                    }
                    info!("--- Mission terminée, bot en attente de commandes ---");
                }
                Ok(Event::Spawned) => {
                    if let Some(p) = bot.pos {
                        info!("apparition en ({:.2}, {:.2}, {:.2})", p[0], p[1], p[2]);
                    }
                }
                Ok(Event::Chat(t)) => info!("{t}"),
                Ok(Event::Died) => warn!("mort détectée (vie={:.1}) — respawn demandé au serveur", bot.health),
                Ok(Event::Idle) => {} // rafale de paquets traitée en interne, rien de spécial
                Ok(Event::Disconnected(r)) => { warn!("déconnecté : {r}"); librebot_rs::metrics::save_to_file(); break; }
                Err(e) => {
                    librebot_rs::metrics::inc(&librebot_rs::metrics::PROTOCOL_ERRORS);
                    error!("erreur de protocole : {e}");
                    break;
                }
            }
            },
            Some(msg) = rx.recv() => {
                if let Some(rest) = msg.strip_prefix("goto ") {
                    let coords: Vec<i32> = rest.split_whitespace().filter_map(|w| w.parse().ok()).collect();
                    if coords.len() == 3 {
                        match bot.goto(coords[0], coords[1], coords[2]).await {
                            Some(n) => info!("chemin de {n} étapes vers ({}, {}, {})", coords[0], coords[1], coords[2]),
                            None => warn!("aucun chemin trouvé vers ({}, {}, {})", coords[0], coords[1], coords[2]),
                        }
                    } else {
                        warn!("usage : goto <x> <y> <z>");
                    }
                } else if let Err(e) = bot.say(&msg).await {
                    error!("envoi impossible : {e}");
                    break;
                }
            }
            _ = tick.tick() => {
                hb += 1;
                // Watchdog réseau : aucun paquet depuis 30 s → reconnexion forcée.
                if hb.is_multiple_of(100) && last_packet.elapsed().as_secs() >= 30 {
                    librebot_rs::metrics::inc(&librebot_rs::metrics::WATCHDOG_TRIGGERS);
                    error!("[watchdog-réseau] aucun paquet depuis {} s → reconnexion forcée", last_packet.elapsed().as_secs());
                    librebot_rs::metrics::save_to_file();
                    break;
                }
                if let Err(e) = bot.tick(0.05).await {
                    error!("erreur de physique : {e}");
                    break;
                }
            }
        }
    }
    // Fin de session (déconnexion, erreur, watchdog) : persister la mémoire
    // apprise (blocs, chemins, outils de minage) dans memory.json.
    bot.memory.save_to_file();
}
