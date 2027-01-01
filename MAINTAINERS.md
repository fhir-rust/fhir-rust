# Maintainers and access continuity

This file is the roster and the honest answer to the question an enterprise
procurement review asks about any software that touches patient data: *what
happens if the person who can ship a fix is unavailable?*

It is deliberately not aspirational. Everything below describes the project as
it is on the day you read it in git history, not a structure the project hopes
to grow into.

## Roster

| Person | Contact | Role | Since |
| --- | --- | --- | --- |
| Joel Parker Henderson | [joel@joelparkerhenderson.com](mailto:joel@joelparkerhenderson.com) · [ORCID 0009-0000-4681-282X](https://orcid.org/0009-0000-4681-282X) | Maintainer (sole) | 2026-08-01 |

**The bus factor of this project is one.** Of the 678 commits from 2026-08-01
to 2026-12-30, 664 are the maintainer's; 13 are Dependabot's dependency updates
and one is another contributor's (`git log --format=%an`). One person can accept
a pull request, one person can publish a crate, and one person decides what a
specification silence means. No second maintainer exists and no legal entity is
a party to the project.

Everything else in this file follows from that sentence, and no wording
elsewhere in the repository should be read as softening it.

## Publishing identities and where they live

These are the credentials and configured identities that can put bytes in front
of a user. Naming them is the point: an inventory nobody has written down is an
inventory nobody can hand over.

| Identity | What it publishes | Held by | Recovery if the holder is unavailable |
| --- | --- | --- | --- |
| The GitHub organisation `fhir-rust` and the repositories in it | the source, issues, settings, releases, the website, the apt repository and the Homebrew tap | the maintainer's account, as the organisation's owner | GitHub's organisation-recovery process, which is between GitHub and the owner. Being org-owned rather than user-owned means a second owner *could* be added without moving the repository — that is the cheapest continuity improvement available to this project, and it has not been taken |
| The crates.io account owning all the published crates | every published version of every crate | the maintainer | the crates.io owner list is the recovery surface, and it holds one account. Crate ownership must move before anyone else can publish, whatever repository access they have |
| The crates.io registry token | every publish — a laptop step by decision, see the note below | the maintainer's machine (`~/.cargo/credentials.toml`); **verified 2026-12-31: GitHub stores no registry token and no `crates-io` environment exists** — an earlier revision of this row claimed a repository secret that was never there | a long-lived token, not Trusted Publishing (see [`spec/trusted-publishing/index.md`](spec/trusted-publishing/index.md) for why not, checked against each forge's actual support rather than assumed). Revoke it in the crates.io account settings |
| The `GITHUB_TOKEN` minted per workflow run | the binaries, checksums and attestations on GitHub releases (`release.yml`, `fhir-cli-release.yml`, `fhir-axum-release.yml`), which Homebrew, winget, Chocolatey and apt packages are made from | GitHub, per run; nothing stored | nothing to revoke; disable the workflow to stop it publishing |
| The Chocolatey API key, `CHOCOLATEY_API_KEY` | the `fhir` package on `community.chocolatey.org`, pushed by `fhir-cli-choco.yml` when dispatched with `publish=true` | a repository secret in GitHub Actions (`gh secret list`, checked 2026-12-31: the only one) | reset the key in the Chocolatey account, then delete the secret: `gh secret delete CHOCOLATEY_API_KEY -R fhir-rust/fhir-rust` |
| The Scoop bucket token, `SCOOP_BUCKET_TOKEN` | would push the manifest to `fhir-rust/scoop-bucket` from `fhir-cli-scoop.yml` | nowhere: not set, and the bucket repository does not exist (checked 2026-12-31) | once created: revoke the token in the GitHub account that issued it, then delete the secret |
| The apt repository GPG signing key (`82BF 111F 4470 42D1 4B08  AF68 D272 4C1A 0E31 53FD`, Ed25519) | signs the `fhir-rust/apt` package index for `fhir` and `fhir-axum` via `scripts/release-apt.py`; public key served at `https://fhir-rust.github.io/apt/fhir.asc` | the maintainer's machine (`~/.gnupg`, passphrase-protected) | if lost, users must trust a replacement `fhir.asc` key; keep an offline encrypted backup |
| The Codefloe and GitLab push mirrors | copies of the source | the maintainer's accounts on each | not applicable to continuity: they are mirrors, and GitHub is canonical |

**Two honest notes on that table.**

*Publishing crates is a documented laptop step — decided, not pending.* Release
binaries and the Chocolatey package are published from CI, as the table says.
The owner decided on 2026-08-26 that crates.io publishing stays a manual step on
the maintainer's machine rather than moving to CI or crates.io Trusted
Publishing, on the grounds that GitHub is not reliable enough to put the
publish path behind — a position the decision date itself illustrates: it
was taken hours after a GitHub Actions major outage swallowed push events
and stalled every hosted run. The six inert per-port `publish.yml`
workflows were deleted the same day, per this file's own earlier rule that
a workflow which looks like a control but is not one is worse than none.
The process is [`spec/publishing.md`](spec/publishing.md); the accepted
residual is that publication rests on one machine and one person, which is
the bus-factor note above restated.

*Signing started 2026-08-27.* Every commit and tag before that date carries no
signature (`git log --show-signature` on any of them returns `N`) — history is
not rewritten to add one, so that gap is permanent. From 2026-08-27, commits and
tags made on the maintainer's machine are signed with an SSH key
(`~/.ssh/id.d/jph-code-signing=8a085b90451ad01ba7646faae803accc=ssh-ed25519-with-passphrase`,
passphrase-protected, held on the maintainer's own hardware — not escrowed, the
same posture the crates.io Trusted Publisher table above would describe if one
existed here) via `gpg.format=ssh`, configured **locally to this repository**
(`git config --local`, not global), so signing does not silently start in a
project that never opted in. Not every later commit is signed that way: one
made on GitHub carries GitHub's own signature, and a few carry none.

Verification needs the signer's public key in a local allowed-signers file
(`git config gpg.ssh.allowedSignersFile`) — there is no PKI, so a clone that
has not been told which key to trust cannot verify a signature, only see that
one is present. The public key is committed in this repository, at
[`.github/jph-code-signing.pub`](.github/jph-code-signing.pub) — deliberately
in-tree rather than only on an external profile, so verifying a commit's
signature never depends on a service outside this repository staying
reachable or staying honest. To verify:

```sh
echo "joel@joelparkerhenderson.com $(cat .github/jph-code-signing.pub)" \
  >> ~/.ssh/allowed_signers
git -c gpg.ssh.allowedSignersFile=~/.ssh/allowed_signers log --show-signature -1
```

What this closes and what it does not: a signed commit from 2026-08-27 onward
proves the maintainer's signing key produced it, given the right public key.
It does not prove the *content* is correct — that is what the gates in
[`CONTRIBUTING.md`](CONTRIBUTING.md) are for — and it does nothing for the 147
commits that predate it, which remain exactly as verifiable as they were
before: not at all, except by trusting this file's claim that they are all one
author.

## If the maintainer is unavailable

There is no succession plan that a document can create. What exists instead:

- **Nothing already published disappears.** The crates on crates.io are
  immutable: a version can be yanked by its owner but never replaced or
  removed, and `docs.rs` builds persist. A deployment already pinned to a
  published version is unaffected by maintainer availability.
- **Nothing new ships.** No fix, no security patch, no publish. Because the
  project has no release cadence and no support commitment, this is a smaller
  change from the status quo than it would be for a mature project — which is
  itself a statement about the status quo.
- **The work is not lost.** The licence is a seven-way permissive/copyleft
  choice ([`LICENSE.md`](LICENSE.md)), the history is public, every gate is a
  committed script (`scripts/check-shared-core.sh`,
  `scripts/check-published-match.sh`, `scripts/check-doc-examples.sh`), and
  every design decision is in [`spec/`](spec/index.md) with its reasoning. A
  fork is a complete and legitimate continuation, and the project's position is
  that it should be taken rather than waited on.
- **A vulnerability report has a fallback.** [`SECURITY.md`](SECURITY.md)
  commits to acknowledgement within 7 days and an assessment within 30. If a
  private report receives no acknowledgement inside that window, the policy
  already tells you to publish, and disclosure becomes your call. That path does
  not depend on the maintainer being available.

If you depend on this software in a clinical setting and that position is not
acceptable to you — it reasonably may not be, and this project is pre-release —
the mitigation is on your side of the boundary: pin a version, keep a fork you
can build, and budget for maintaining it. That is a truthful answer, and it is
more useful than a continuity plan with nobody behind it.

## What the maintainer is accountable for

Under [`AI_STATEMENT.md`](AI_STATEMENT.md), agentic AI tooling writes a large
share of the bytes in this repository. That changes nothing here: the
maintainer is the author of and accountable for every merged change, whatever
produced it. A tool is not named as an author, a reviewer, or a signer.

## Adding a maintainer

The route is in [`GOVERNANCE.md`](GOVERNANCE.md): sustained contribution, then
an invitation. It is open, and it is deliberately unbureaucratic. When someone
takes it,
this file gains a row, [`CODEOWNERS`](CODEOWNERS) gains their handle on the
areas they own, and the table above gains a second holder wherever the identity
permits one — which, per the first row, includes the GitHub organisation.
Those three edits are the whole mechanism.
