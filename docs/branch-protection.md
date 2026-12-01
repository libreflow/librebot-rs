# Protéger la branche `main`

Objectif : personne ne push directement sur `main` ; seuls les merges via PR avec CI verte sont possibles.

## Via l'interface GitHub (recommandé)

`Settings → Branches → Add branch protection rule` sur `libreflow/librebot-rs` :

- **Branch name pattern** : `main`
- ☑ Require a pull request before merging
  - ☑ Require approvals : **1**
  - ☑ Dismiss stale pull request approvals when new commits are pushed
- ☑ Require status checks to pass before merging
  - ☑ Require branches to be up to date before merging
  - Checks requises (les jobs de `.github/workflows/ci.yml`) :
    `rustfmt`, `clippy (-D warnings)`, `tests (unitaires + integration mock)`, `cargo audit (vulnerabilites)`, `cargo deny (licences / duplications)`, `couverture (llvm-cov, seuil 60% bloquant)`
  - + jobs E2E de `.github/workflows/e2e.yml` (`E2E flat (60 s)`, `E2E monde normal seed 42 (120 s…)`)
- ☑ Require conversation resolution before merging
- ☑ Do not allow bypassing the above settings (sinon l'admin peut forcer — à éviter)
- ☑ Restrict pushes that create files / force pushes / deletions : **block force pushes**, **block deletions**

## Via l'API (gh CLI)

```bash
gh api -X PUT repos/libreflow/librebot-rs/branches/main/protection \
  -f required_status_checks[strict]=true \
  -f required_status_checks[contexts][]=rustfmt \
  -f required_status_checks[contexts][]=clippy (-D warnings) \
  -f enforce_admins=true \
  -f allow_force_pushes=false \
  -f allow_deletions=false \
  -f required_pull_request_reviews[required_approving_review_count]=1 \
  -f required_pull_request_reviews[dismiss_stale_reviews]=true \
  -f required_conversation_resolution=true
```

## Vérification

Tenter `git push origin main` depuis un clone local doit être refusé :
`remote: error: GH006: Protected branch update failed for refs/heads/main.`
