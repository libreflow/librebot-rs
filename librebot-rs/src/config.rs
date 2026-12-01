//! Configuration : config.json à côté de l'exécutable, surcharges CLI.

use std::path::Path;

use crate::json::Json;

#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub reconnect_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 25565,
            username: "LibreBot".into(),
            reconnect_secs: 30,
        }
    }
}

/// Extrait un entier non négatif du champ `key` d'un objet JSON.
/// Retourne `None` si la clé est absente, n'est pas un nombre, ou est
/// fractionnaire/négative (au lieu d'échouer silencieusement sur un `find`
/// textuel qui pouvait confondre une clé avec une occurrence dans une valeur).
fn json_u64(j: &Json, key: &str) -> Option<u64> {
    let n = j.get(key)?.as_f64()?;
    if !n.is_finite() || n.fract() != 0.0 || n < 0.0 {
        return None;
    }
    u64::try_from(n as i64).ok()
}

impl Config {
    /// Charge `config.json` si présent (host, port, username, reconnectSecs),
    /// puis applique les surcharges `--host`, `--port`, `--username` (qui ont
    /// priorité sur le fichier). Le fichier est parsé avec le parseur JSON du
    /// crate (`json::Json`) : une clé recherchée n'est jamais confondue avec
    /// le même texte apparaissant dans une valeur string.
    pub fn load(
        path: &Path,
        host: Option<&str>,
        port: Option<u16>,
        username: Option<&str>,
    ) -> Self {
        let mut c = Config::default();
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(j) = Json::parse(&raw) {
                if let Some(v) = j.get("host").and_then(|v| v.as_str()) {
                    c.host = v.to_string();
                }
                if let Some(p) = json_u64(&j, "port").and_then(|p| u16::try_from(p).ok()) {
                    c.port = p;
                }
                if let Some(v) = j.get("username").and_then(|v| v.as_str()) {
                    c.username = v.to_string();
                }
                if let Some(r) = json_u64(&j, "reconnectSecs") {
                    c.reconnect_secs = r;
                }
            }
        }
        // Surtaxes CLI : prioritaires sur le fichier de configuration.
        if let Some(h) = host {
            c.host = h.into();
        }
        if let Some(p) = port {
            c.port = p;
        }
        if let Some(u) = username {
            c.username = u.into();
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Écrit `content` dans un fichier de config temporaire unique et
    /// retourne son chemin (le dossier parent est nettoyé par `cleanup`).
    /// Un compteur atomique garantit l'unicité : l'horloge Windows a une
    /// résolution d'environ 15 ms, deux appels dans la même tick auraient
    /// sinon le même nom de dossier (flaky en tests parallèles).
    fn temp_config(content: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "librebot-config-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        std::fs::write(&p, content).unwrap();
        (p, dir)
    }

    #[test]
    fn fichier_absent_donne_les_defaults() {
        let p = std::env::temp_dir().join(format!(
            "librebot-config-absent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let c = Config::load(&p, None, None, None);
        assert_eq!(c.host, "127.0.0.1");
        assert_eq!(c.port, 25565);
        assert_eq!(c.username, "LibreBot");
        assert_eq!(c.reconnect_secs, 30);
    }

    #[test]
    fn port_non_numerique_ignore() {
        let (p, dir) = temp_config(r#"{"port": "abc", "host": "example.org"}"#);
        let c = Config::load(&p, None, None, None);
        assert_eq!(c.port, 25565); // non numérique → défaut conservé
        assert_eq!(c.host, "example.org");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_hors_range_ignore() {
        let (p, dir) = temp_config(r#"{"port": 70000}"#); // > u16::MAX
        let c = Config::load(&p, None, None, None);
        assert_eq!(c.port, 25565);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cle_dans_valeur_string_non_confondue() {
        // "port" apparaît d'abord comme *valeur* de "username" : l'ancienne
        // extraction textuelle (find brut) s'y arrêtait et perdait le vrai
        // champ "port" ; le parseur JSON distingue clé et valeur.
        let (p, dir) = temp_config(r#"{"username": "port", "port": 1234}"#);
        let c = Config::load(&p, None, None, None);
        assert_eq!(c.username, "port");
        assert_eq!(c.port, 1234);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn valeurs_valides_chargees() {
        let (p, dir) = temp_config(
            r#"{"host": "h.example", "port": 25566, "username": "u", "reconnectSecs": 5}"#,
        );
        let c = Config::load(&p, None, None, None);
        assert_eq!(c.host, "h.example");
        assert_eq!(c.port, 25566);
        assert_eq!(c.username, "u");
        assert_eq!(c.reconnect_secs, 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn surcharge_cli_prioritaire() {
        let (p, dir) =
            temp_config(r#"{"host": "file.example", "port": 1234, "username": "FileBot"}"#);
        let c = Config::load(&p, Some("cli.example"), Some(9999), Some("CliBot"));
        assert_eq!(c.host, "cli.example");
        assert_eq!(c.port, 9999);
        assert_eq!(c.username, "CliBot");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_invalide_ignore_fichier() {
        // Fichier illisible comme JSON → defaults (pas de panique).
        let (p, dir) = temp_config("{ pas du json !!");
        let c = Config::load(&p, None, None, None);
        assert_eq!(c.port, 25565);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
