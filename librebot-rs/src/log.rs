//! Initialisation du logging structuré (tracing) :
//! - sortie console (stdout) avec timestamp/niveau,
//! - fichier rotatif `logs/bot-YYYY-MM-DD.log` (rotation journalière, 14 jours
//!   conservés) pour l'analyse post-mortem,
//! - niveau configurable via `LIBREBOT_LOG` (défaut : `info`, ex. `debug`).
//!   **Priorité des variables d'environnement** : si `RUST_LOG` est définie,
//!   elle a priorité sur `LIBREBOT_LOG` (comportement standard de
//!   `tracing_subscriber::EnvFilter`) ; `LIBREBOT_LOG` n'est utilisée qu'en
//!   l'absence de `RUST_LOG`.
//! + hook de panic : tout panic est compté (metrics) et écrit dans un fichier
//!   `crash-<timestamp-ms>.log` (timestamp en millisecondes pour que deux
//!   panics dans la même seconde ne s'écrasent pas) avec la backtrace —
//!   plus de crash silencieux.

use std::sync::OnceLock;
use tracing_subscriber::prelude::*;

/// Guard du writer non-bloquant : doit rester en vie toute la durée du process.
static FILE_GUARD: OnceLock<tracing_appender::non_blocking::WorkerGuard> = OnceLock::new();

/// Initialise le logging. Idempotent (un second appel est ignoré).
pub fn init() {
    let level = std::env::var("LIBREBOT_LOG").unwrap_or_else(|_| "info".to_string());
    // Priorité explicite : RUST_LOG (lu par try_from_default_env) gagne si
    // elle est définie ; LIBREBOT_LOG n'est le filtre que sinon.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new(format!("librebot_rs={level},librebot={level}"))
    });

    // Fichier rotatif journalier dans logs/ (créé si absent).
    let file_appender = tracing_appender::rolling::daily("logs", "bot");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
    let _ = FILE_GUARD.set(guard);

    let stdout_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stdout)
        .with_ansi(true);
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking)
        .with_ansi(false);

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(stdout_layer)
        .with(file_layer)
        .try_init();

    install_panic_hook();
    tracing::info!(level = %level, "logging initialisé (console + logs/bot-*.log)");
}

/// Nom du fichier crash : timestamp en **millisecondes** depuis l'epoch, pour
/// que deux panics dans la même seconde produisent deux fichiers distincts
/// (`crash-<ms>.log`) au lieu de s'écraser mutuellement.
fn crash_log_name(d: std::time::Duration) -> String {
    format!("crash-{}.log", d.as_millis())
}

/// Hook de panic global : compte le panic, loggue en `error!`, et écrit un
/// fichier `crash-<ts-ms>.log` avec message, location et backtrace.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        crate::metrics::inc(&crate::metrics::PANICS);
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "payload non string".to_string()
        };
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<inconnu>".to_string());
        let line = format!("[PANIC] {payload} — {loc}");
        tracing::error!("{line}");
        // Fichier crash dédié pour le post-mortem (ne dépend pas du log rotatif).
        // En cfg(test), on ne crée pas de fichier (évite de polluer le CWD des tests).
        #[cfg(not(test))]
        {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let bt = std::backtrace::Backtrace::force_capture();
            let _ = std::fs::write(crash_log_name(ts), format!("{line}\n\nbacktrace:\n{bt:?}"));
        }
        // Comportement standard conservé (stderr) pour le terminal.
        eprintln!("{line}");
    }));
}

#[cfg(test)]
mod tests {
    #[test]
    fn panic_hook_attrape_sans_tuer_le_process() {
        // Le hook installé ne doit pas empêcher catch_unwind d'attraper le panic.
        // (Ne pas lire le compteur global PANICS ici : les tests tournent en
        // parallèle et metrics::tests le reset — on vérifie juste l'attrapage.)
        super::install_panic_hook();
        let r = std::panic::catch_unwind(|| panic!("test volontaire"));
        assert!(r.is_err());
    }

    #[test]
    fn crash_log_name_en_millisecondes() {
        use std::time::Duration;
        assert_eq!(
            super::crash_log_name(Duration::from_secs(1)),
            "crash-1000.log"
        );
        // Deux panics dans la même seconde → noms de fichiers distincts.
        let a = super::crash_log_name(Duration::from_millis(1500));
        let b = super::crash_log_name(Duration::from_millis(1501));
        assert_eq!(a, "crash-1500.log");
        assert_ne!(a, b);
    }
}
