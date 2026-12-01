# librebot-rs

Bot Minecraft Java Edition en **Rust pur** — client protocole natif, sans Node, sans mineflayer, zéro token — avec **mission survie autonome** (bois → pierre → fer) lancée automatiquement à la connexion.

→ Voir [`librebot-rs/`](librebot-rs/) pour le code source, la documentation et les instructions de démarrage.

```bash
cd librebot-rs
cargo build --release
cp config.example.json config.json
cargo run --release
```

## Qualité & CI

Chaîne qualité bloquante : `cargo fmt --check`, `clippy -D warnings`, `cargo test --all-targets`
(46 tests : unitaires, intégration mock TCP, proptest, régressions nommées), `cargo audit`,
`cargo deny`, couverture llvm-cov (seuil bloquant 60 %), E2E contre un vrai serveur vanilla local
(`scripts/e2e.sh`), fuzz nightly du parser (`librebot-rs/fuzz/`).
Robustesse runtime : logs structurés rotatifs (`logs/`), panic hook → `crash-*.log`, watchdog
réseau (reconnexion si serveur muet > 30 s), métriques persistées (`metrics.json`).

→ [CONTRIBUTING.md](CONTRIBUTING.md) · [docs/runbook.md](docs/runbook.md) · [ADRs](docs/adr/)
