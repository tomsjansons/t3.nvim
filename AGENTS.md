# Agent notes

## Releases and commit messages

Every merge to `main` is released by `.github/workflows/release.yml`: it bumps the version, tags
`vX.Y.Z`, publishes a GitHub release and commits the new version (Cargo.toml, Cargo.lock,
`pkg/arch/PKGBUILD`, `pkg/arch/.SRCINFO`) back to `main`.

The bump is read from the commit messages since the last tag (merge commits included, so a PR
title counts too):

- `#major`: an incompatible change (CLI flags, config, the Neovim API, the daemon protocol).
- `#minor`: a new feature or user-visible behaviour.
- neither: a patch release (fixes, refactors, docs, tests).

So when you write a commit message or a PR title for a feature, put `#minor` at the end of its
subject line (`hub: read questions ahead #minor`); for a breaking change, `#major`. Leave both
out for fixes and internal work. Don't edit the version in `Cargo.toml` or `pkg/arch/` by hand.

## Before pushing

Pull requests run `.github/workflows/ci.yml`; keep them green: `cargo fmt --all`,
`stylua nvim tests` (StyLua 2.4.1), `cargo test --workspace`, `tests/nvim/run.sh`.
