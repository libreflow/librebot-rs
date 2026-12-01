# ADR-0001 : fondations qualité (CI, tests de propriétés, robustesse runtime)

- **Statut** : accepté
- **Date** : 2026-12-01

## Contexte
Le projet grandit (~16 kLOC, client protocole natif). Les bugs étaient corrigés au cas par cas
avec un test unitaire, sans barrière automatique : un refactor cassant pouvait merger sans que
rien ne bloque. Pas de CI, des logs/artefacts commités, aucun watchdog réseau.

## Décision
Mise en place d'une chaîne qualité bloquante + d'une robustesse runtime :

1. **CI bloquante** (`.github/workflows/ci.yml`) : `cargo fmt --check`, `clippy --all-targets -D warnings`,
   `cargo test --all-targets`, `cargo audit`, `cargo deny`, couverture llvm-cov (rapport).
2. **Fuzz nightly** (`.github/workflows/fuzz.yml` + `librebot-rs/fuzz/`) sur le parser de trames,
   le parser NBT et le lecteur `Body`.
3. **Tests de propriétés** (proptest) sur les invariants : round-trip varint/position/string,
   NBT jamais de panic, reach ≤ 4.5, visée humanisée bornée, chemin A* valide.
4. **E2E automatisé** (`scripts/e2e.sh`, `.github/workflows/e2e.yml`) : serveur vanilla 1.21.1 flat
   local + bot N secondes + assertions (connexion, 0 panic, métriques persistées).
5. **Robustesse runtime** : logging structuré `tracing` (console + `logs/bot-YYYY-MM-DD` rotatif),
   panic hook → `crash-*.log` + compteur, watchdog réseau (reconnexion si aucun paquet > 30 s),
   métriques persistées dans `metrics.json` (cumul inter-sessions), sauvegarde périodique dans
   `Bot::tick` (couvre les longues missions).
6. **Gouvernance** : pre-commit hook, PR template avec checklist (fix = test `regression_*`),
   commits conventionnels, ADR, runbook.

## Alternatives considérées
- Ne rien faire en CI et garder des revues manuelles : rejeté (le freeze au spawn était récurrent).
- Remplacer tout le logging par `tracing` d'un coup : rejeté (diff énorme) — migration progressive,
  les logs de cycle de vie du binaire sont déjà en `tracing`.

## Conséquences
- Positives : 0 warning clippy bloquant, 63+ tests (unitaires + proptest + intégration mock),
  E2E réel validé (15 664 paquets, 0 panic), tout crash laisse une trace exploitable.
- Dette connue : migrer les `println!` restants de `mission.rs`/`bot.rs` vers `tracing` ;
  FSM explicite pour les phases de mission (aujourd'hui séquence d'appels dans le binaire).

## Tests associés
`cargo test --all-targets`, `bash scripts/e2e.sh 45`, fuzz nightly en CI.
