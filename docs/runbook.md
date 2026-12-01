# Runbook librebot-rs

## Démarrage

```bash
cd librebot-rs
cargo build --release
cp config.example.json config.json   # host/port/username/reconnectSecs
cargo run --release                   # ou: target/release/librebot --host H --port P
```

Niveau de log : `LIBREBOT_LOG=debug cargo run --release` (défaut `info`).

## Fichiers produits (jamais commités)

| Fichier | Rôle |
|---|---|
| `logs/bot-YYYY-MM-DD` | log structuré rotatif (14 jours), niveaux tracing |
| `crash-<ts>.log` | un par panic : message + location + backtrace |
| `metrics.json` | compteurs runtime persistés (cumul inter-sessions) |
| `config.json` | config locale (credentials éventuels) — ignorée par git |

## Diagnostic d'un incident

1. **Le bot freeze** : si aucun paquet réseau depuis 30 s → `[watchdog-réseau]` dans
   `logs/bot-*.log`, reconnexion forcée. Si la boucle interne ne progresse plus :
   `play_turn` a un plafond de 32 paquets/appel (`Event::Idle`, test
   `regression_freeze_spawn_rafale_100_paquets`).
2. **Le process crash** : un fichier `crash-<ts>.log` existe → lire message + backtrace ;
   le compteur `panics` dans `metrics.json` confirme. Repro : test de régression
   `regression_*` à ajouter avant le fix.
3. **Déconnexions en boucle** : `reconnects` augmente dans `metrics.json` → voir
   `WARN ... connexion impossible`.
4. **Erreurs protocole** : `protocol_errors` + `ERROR ... erreur de protocole`.

## Métriques (`metrics.json`)

`panics`, `reconnects`, `protocol_errors`, `sessions`, `packets_in`, `packets_out`,
`watchdog_triggers` — cumul inter-sessions. **Alarme** : `panics > 0` sur une session = incident.

## Tests

```bash
cd librebot-rs
cargo test --all-targets        # unitaires + intégration mock TCP + proptest (63+ tests)
bash ../scripts/e2e.sh 45       # E2E vrai serveur vanilla 1.21.1 flat (assertions auto)
cargo +nightly fuzz run fuzz_parse_frame -- -max_total_time=60   # dans librebot-rs/fuzz/
```

## Rollback

`main` est toujours déployable : revert du commit de merge (`git revert -m 1 <merge>`),
la CI revalide. Pas de migration de données : `metrics.json` est rétrocompatible
(champs inconnus ignorés, parsers jamais de panic — voir proptests `state.rs`).
