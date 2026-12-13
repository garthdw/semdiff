---
title: Installation
description: Install semdiff with Homebrew, a prebuilt binary or Cargo, and use it from git.
page_type: guide
weight: 10
---

# Installation

semdiff is one binary that holds everything it needs, including the parser for each language. It runs on macOS and Linux.

## Install with Homebrew

```sh
brew install garthdw/tap/semdiff
```

This installs a prebuilt binary on Apple silicon and on Linux, for x86-64 and ARM.

## Install a prebuilt binary

1. Download the archive for your system from the [latest release](https://github.com/garthdw/semdiff/releases/latest).
2. Unpack it, and move `semdiff` to a folder on your `PATH`.

## Install with Cargo

Building from source needs a recent stable Rust toolchain and a C compiler. Cargo also builds for systems without a prebuilt binary, such as Intel Macs.

```sh
cargo install --git https://github.com/garthdw/semdiff --locked semdiff
```

To leave out the parsers of languages you don't use, name the ones you want. [Languages](languages.md#cargo-features) lists the features.

```sh
cargo install --git https://github.com/garthdw/semdiff --locked semdiff \
  --no-default-features --features lang-rust,lang-go
```

## Check the installation

Run `semdiff --version`. Then change a file in a git repository and run `semdiff` there.

## Use semdiff from git

`semdiff` covers the everyday comparisons by itself, as [Command line](command-line.md) describes. To get its output from git's own commands too, add an alias for each:

```sh
git config --global alias.sdiff '!git -c diff.external="semdiff --color=always" diff'
git config --global alias.sshow '!git -c diff.external="semdiff --color=always" show --ext-diff'
```

`git sdiff` and `git sshow` then take the same arguments as `git diff` and `git show`. An alias is safer than setting `diff.external` for every command, because scripts that save the output of `git diff` as a patch keep working.
