//! Compteurs runtime globaux (panics, reconnexions, erreurs protocole…).
//! Persistés dans `bot_state.json` via `state::save` pour cumuler entre les
//! sessions et détecter une dégradation (ex. : panics qui augmentent).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub static PANICS: AtomicU64 = AtomicU64::new(0);
pub static RECONNECTS: AtomicU64 = AtomicU64::new(0);
pub static PROTOCOL_ERRORS: AtomicU64 = AtomicU64::new(0);
pub static SESSIONS: AtomicU64 = AtomicU64::new(0);
pub static PACKETS_IN: AtomicU64 = AtomicU64::new(0);
pub static PACKETS_OUT: AtomicU64 = AtomicU64::new(0);
pub static WATCHDOG_TRIGGERS: AtomicU64 = AtomicU64::new(0);

pub fn inc(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// Snapshot sérialisable des compteurs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Metrics {
    pub panics: u64,
    pub reconnects: u64,
    pub protocol_errors: u64,
    pub sessions: u64,
    pub packets_in: u64,
    pub packets_out: u64,
    pub watchdog_triggers: u64,
}

pub fn snapshot() -> Metrics {
    Metrics {
        panics: PANICS.load(Ordering::Relaxed),
        reconnects: RECONNECTS.load(Ordering::Relaxed),
        protocol_errors: PROTOCOL_ERRORS.load(Ordering::Relaxed),
        sessions: SESSIONS.load(Ordering::Relaxed),
        packets_in: PACKETS_IN.load(Ordering::Relaxed),
        packets_out: PACKETS_OUT.load(Ordering::Relaxed),
        watchdog_triggers: WATCHDOG_TRIGGERS.load(Ordering::Relaxed),
    }
}

/// Restaure les compteurs depuis une sauvegarde (cumul inter-sessions).
pub fn restore(m: Metrics) {
    PANICS.store(m.panics, Ordering::Relaxed);
    RECONNECTS.store(m.reconnects, Ordering::Relaxed);
    PROTOCOL_ERRORS.store(m.protocol_errors, Ordering::Relaxed);
    SESSIONS.store(m.sessions, Ordering::Relaxed);
    PACKETS_IN.store(m.packets_in, Ordering::Relaxed);
    PACKETS_OUT.store(m.packets_out, Ordering::Relaxed);
    WATCHDOG_TRIGGERS.store(m.watchdog_triggers, Ordering::Relaxed);
}

/// Sérialise un snapshot en JSON compact (fonction pure, testable sans I/O).
fn render(m: &Metrics) -> String {
    format!(
        "{{\"panics\": {}, \"reconnects\": {}, \"protocol_errors\": {}, \"sessions\": {}, \"packets_in\": {}, \"packets_out\": {}, \"watchdog_triggers\": {}}}\n",
        m.panics, m.reconnects, m.protocol_errors, m.sessions, m.packets_in, m.packets_out,
        m.watchdog_triggers
    )
}

/// Persiste les métriques dans `metrics.json` (CWD, cumul inter-sessions) :
/// appelé périodiquement (dans `Bot::tick`) et à la déconnexion.
/// Wrapper CWD de [`save_to_path`] — préfère `save_to_path` dans les tests
/// (changer le CWD d'un process en parallèle rend les tests flaky).
pub fn save_to_file() {
    let _ = save_to_path(Path::new("metrics.json"));
}

/// Écrit le snapshot courant dans `path` (chemin explicite, testable sans
/// toucher au CWD du process).
pub fn save_to_path(path: &Path) -> std::io::Result<()> {
    std::fs::write(path, render(&snapshot()))
}

/// Recharge les métriques depuis `metrics.json` (CWD) si le fichier existe.
/// Wrapper CWD de [`load_from_path`].
pub fn load_from_file() {
    if let Ok(m) = load_from_path(Path::new("metrics.json")) {
        restore(m);
    }
}

/// Lit et parse un snapshot depuis `path`. `Err` si le fichier est absent
/// ou illisible.
pub fn load_from_path(path: &Path) -> std::io::Result<Metrics> {
    let raw = std::fs::read_to_string(path)?;
    let get = |key: &str| -> u64 {
        let pat = format!("\"{key}\":");
        raw.find(&pat)
            .and_then(|i| {
                raw[i + pat.len()..]
                    .trim_start()
                    .split([',', '}'])
                    .next()?
                    .trim()
                    .parse()
                    .ok()
            })
            .unwrap_or(0)
    };
    Ok(Metrics {
        panics: get("panics"),
        reconnects: get("reconnects"),
        protocol_errors: get("protocol_errors"),
        sessions: get("sessions"),
        packets_in: get("packets_in"),
        packets_out: get("packets_out"),
        watchdog_triggers: get("watchdog_triggers"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_restore_roundtrip() {
        let m = Metrics {
            panics: 3,
            reconnects: 7,
            protocol_errors: 2,
            sessions: 5,
            packets_in: 1000,
            packets_out: 900,
            watchdog_triggers: 1,
        };
        restore(m);
        assert_eq!(snapshot(), m);
        restore(Metrics::default());
    }

    #[test]
    fn save_load_via_path_roundtrip() {
        // Plus de set_current_dir (flaky en parallèle) : on passe un &Path
        // explicite dans un dossier temporaire unique.
        let dir = std::env::temp_dir().join(format!(
            "librebot-metrics-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("metrics.json");
        let m = Metrics {
            panics: 1,
            reconnects: 2,
            protocol_errors: 3,
            sessions: 4,
            packets_in: 5000,
            packets_out: 4000,
            watchdog_triggers: 6,
        };
        // Roundtrip pur : render (sérialisation) → fichier → load_from_path.
        std::fs::write(&path, render(&m)).unwrap();
        let loaded = load_from_path(&path).unwrap();
        assert_eq!(loaded, m);
        // save_to_path écrit bien un fichier relisable par load_from_path.
        save_to_path(&path).unwrap();
        assert!(load_from_path(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_from_path_fichier_absent_err() {
        let p = std::env::temp_dir().join(format!(
            "librebot-metrics-absent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(load_from_path(&p).is_err());
    }
}
