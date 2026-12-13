# semdiff

A diff viewer for git that shows which functions, classes and keys changed, instead of which lines.

![A semdiff of a shopping cart: each changed function has its own heading, with only the changed words in colour](docs/media/cart.png)

- **Read less.** Renamed, moved and reformatted code takes one line each, so what remains is the real change.
- **See the exact change.** semdiff highlights the words that changed, and shows a line once when most of it stayed the same.
- **Stage by meaning.** In [poorgit](https://github.com/garthdw/poorgit), stage a whole function or a single statement with one key.
- **Know what you affect.** Each changed function shows how many other functions and tests use it.

semdiff supports TypeScript, JavaScript, Rust, Go, Python, Lua, JSON, YAML, TOML and Markdown. Other files get a line diff with the changed words marked.

## Install

```sh
brew install garthdw/tap/semdiff
```

Or build it with Cargo:

```sh
cargo install --git https://github.com/garthdw/semdiff --locked semdiff
```

[Installation](docs/installation.md) also covers prebuilt binaries.

## Use

```sh
semdiff                   # unstaged changes
semdiff --staged          # staged changes
semdiff main...feature    # what a branch changed
semdiff -- src/           # only some files
```

To stage changes from the diff, [set up poorgit](docs/poorgit.md). To see changes beside the chat in Claude Code, [add the plugin](docs/claude-code.md). To get semdiff's output from `git diff` and `git show`, [add two aliases](docs/installation.md#use-semdiff-from-git).

## Documentation

- [Reading a diff](docs/reading-a-diff.md): what each symbol and colour means.
- [Staging](docs/staging.md): entities, change units and warnings.
- [Consumers](docs/consumers.md): who uses the code you changed.
- [Configuration](docs/configuration.md), [command line](docs/command-line.md) and [JSON output](docs/json.md).
- [Languages](docs/languages.md): what semdiff recognises in each.
- [Architecture](docs/architecture.md): how it works inside.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Acknowledgements

[sem](https://github.com/Ataraxy-Labs/sem) by Ataraxy Labs inspired semdiff: it showed how much clearer a change is as functions and classes than as lines. Parts of semdiff's impact analysis are adapted from its code.

## Licence

Licensed under either the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option.
