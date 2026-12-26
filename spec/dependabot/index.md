# Dependabot

Enable GitHub Dependabot dependabot_security_updates at the repo level. 

Enable GitHub Dependabot .github/dependabot.yml for scheduled update PRs.

## Status in this repository

Both items are done. `.github/dependabot.yml` exists and registers one
`cargo` entry per Cargo workspace (`/fhir`, `/fhir-store`, `/fhir-axum`, and
each of the six database ports), a `github-actions` entry at the root, and a
`docker` entry at the root watching `Containerfile` base digests alongside
`scripts/update-container-digests.sh` (`spec/containerization-with-podman/`) —
because this is a nine-workspace monorepo (see `AGENTS.md`) and Dependabot
scopes `cargo` to a single directory's own lockfile, one entry per workspace
is required for full coverage. Alerts and automated security fixes
(`dependabot_security_updates`) are enabled as a repository setting.
Scheduled version-update PRs run weekly (Mondays) at GitHub's default cap of
5 open PRs per directory — raised from an initial `open-pull-requests-limit:
0` after the first hour with default limits opened 47 PRs, many major
version bumps each triggering a port's full live-database CI, which does not
suit a repository that upgrades deliberately under an MSRV floor
(`rust-msrv-n-minus-2`). The `dtolnay/rust-toolchain` action is excluded
from automated bumps: it is pinned to a commit of its `master` branch, which
moves by hand, as does the MSRV job's `toolchain:` input alongside a
recomputed MSRV.

Every `uses:` in the workflows names a full commit SHA, with the release it
was taken from in a comment (pinned 2026-12-05).
`scripts/check-actions-pinned.sh`, run by `gates.yml`, refuses any other form.
