---
title: Make a release
description: Publish a new version with prebuilt binaries and an updated Homebrew formula.
page_type: guide
weight: 45
---

# Make a release

Publishing a GitHub release starts the `release` workflow. It builds the binaries, attaches them to the release and updates the formula in `garthdw/homebrew-tap`. It also starts the `docs` workflow, which publishes the docs site from the release's tag.

## Prerequisites

- The `release` environment of the repository has the secret `HOMEBREW_TAP_GITHUB_TOKEN`, a token that can write to the tap.
- The environment has a required reviewer, so nothing reaches the release or the tap without approval.

## Publish a version

1. Set `version` in the root `Cargo.toml`, and run `cargo build` to update `Cargo.lock`.
2. Merge that change into `main`.
3. Create a GitHub release with the tag `v<version>`. The workflow stops if the tag and `Cargo.toml` differ.
4. After the workflow builds the binaries, it waits. Open its run on GitHub, choose **Review deployments**, and approve `release`. Until then, the release has no binaries.
5. When the workflow finishes, run `brew install garthdw/tap/semdiff` and `semdiff --version`.

## Try the packaging first

`goreleaser release --snapshot --clean` builds the archives and the formula into `dist/` without publishing anything. It expects two things that the workflow prepares:

- the binaries under `prebuilt/semdiff-<target>/`
- `THIRD-PARTY-LICENSES`, which `scripts/third-party-licenses` writes

To build a binary as the workflow does, install zig and `cargo-zigbuild`, add the target with `rustup target add`, and run:

```sh
CFLAGS=-UNDEBUG cargo zigbuild --release --locked --bin=semdiff --target=x86_64-unknown-linux-musl
```

Zig defines `NDEBUG` in optimised builds, and the parser for Just doesn't compile with it. The steps are in `.github/workflows/build.yml`. CI also runs them, for one Linux target, when a dependency or a workflow changes.

Each archive contains the licences of the code in the binary. A dependency with a new licence stops the script until you add that licence to `accepted` in `about.toml`.
