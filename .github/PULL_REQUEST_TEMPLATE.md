# Pull Request

## Quoi ?
Décris le changement en une phrase (lien vers l'issue si existante).

## Pourquoi ?
Quel bug résout-il / quelle feature ajoute-t-il ?

## Type
- [ ] fix (bug)
- [ ] feat (fonctionnalité)
- [ ] refactor (pas de changement de comportement)
- [ ] test / chore / docs
- [ ] perf

## Tests
- [ ] `cargo fmt --all -- --check` passe (ou `cargo fmt --all` fait)
- [ ] `cargo clippy --all-targets -- -D warnings` passe
- [ ] `cargo test --all-targets` passe (les nouveaux tests aussi)
- [ ] **Tout bug fixé a un test de régression nommé** `regression_*` (règle d'or : pas de fix sans test)
- [ ] Si comportement réseau/protocole : test mock ajouté dans `librebot-rs/tests/`
- [ ] Si invariant fairplay (reach, LOS, cooldown) : test ajouté dans `src/fairplay.rs` ou `tests/proptest_invariants.rs`

## Fairplay / anti-cheat
- [ ] Aucune action hors reach vanilla (4.5 dig/place, 3.0 attaque)
- [ ] Ligne de vue respectée, cooldowns respectés (voir `src/fairplay.rs`)

## Risques
Qu'est-ce qui pourrait casser ? Comment le vérifier ? (ex. : `bash scripts/e2e.sh 45`)
