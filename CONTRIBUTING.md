# Contribuer à librebot-rs

## Workflow

1. Branche courte depuis `main` : `feat/...`, `fix/...`, `chore/...` (< 2-3 jours de travail).
2. `main` doit toujours rester verte (CI) et buildable.
3. Une PR = un changement cohérent, avec le [template de PR](.github/PULL_REQUEST_TEMPLATE.md) rempli.
4. Revue : 1 approbation requise. La CI (fmt, clippy `-D warnings`, tests, audit, deny) doit être verte.
5. Merge sur `main`, puis suppression de la branche.

## Commandes locales (identiques au pre-commit hook)

```bash
cd librebot-rs
cargo fmt --all                       # formater
cargo fmt --all -- --check            # vérifier
cargo clippy --all-targets -- -D warnings
cargo test --all-targets              # unitaires + intégration (mock TCP) + proptest
bash ../scripts/e2e.sh 45             # E2E contre un vrai serveur vanilla local (optionnel)
```

Le hook `scripts/pre-commit.sh` (installé dans `.git/hooks/pre-commit`) lance fmt + clippy + tests à chaque commit.

## Règles d'or

- **Pas de fix sans test de régression** nommé `regression_*`.
- **Jamais de panic sur un chemin réseau/parsing** : le parser (`protocol.rs`, `nbt.rs`) retourne `Result`/`Option` ; tout panic est compté et écrit dans `crash-*.log` (voir `src/log.rs`).
- **Fairplay** : reach vanilla 4.5 (dig/place) / 3.0 (attaque), LOS obligatoire, cooldowns — invariants testés par proptest (`tests/proptest_invariants.rs`).
- **Pas de secrets dans git** : `config.json`, `*.log`, `metrics.json`, `mc-server*/` sont ignorés.
- Commits conventionnels (`feat:`, `fix:`, `test:`, `chore:`, `refactor:`, `docs:`).

## Où documenter une décision structurante

Une ADR dans `docs/adr/` (voir le template `docs/adr/0000-template.md`). Le runbook opérationnel est dans `docs/runbook.md`.
