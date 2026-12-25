# Contributing

## Set up

You need:

- **Rust**, through [rustup](https://rustup.rs). `rust-toolchain.toml` pins the version, and rustup installs it on the first `cargo` command.
- **A C compiler**, for the tree-sitter grammars and the copy of libgit2 that the tests use: the Xcode command line tools on macOS, or `build-essential` or similar on Linux.
- **git**.

Some tasks need more:

- [poorgit](docs/poorgit.md) and tmux, to check rendering and staging in a real session.
- Vale, Hugo, Go and Node, to check the docs: `brew install vale hugo go node`.

Build semdiff and see it work on an example:

```sh
scripts/example cart
```

## Find your way

| Path | Holds |
| --- | --- |
| `crates/semdiff-render` | The text of a report, and of the diffs that git and other programs hand over |
| `crates/semdiff-impact` | The graph of consumers and its caches |
| `crates/semdiff-core` | The report, git, and staging what the plan says |
| `crates/semdiff-staging` | Pairing, the token diff and the plan that staging follows |
| `crates/semdiff-lang-<name>` | One plugin for each language |
| `crates/semdiff-lang-api` | What a plugin implements and is written with |
| `crates/semdiff-languages` | The languages of a build |
| `crates/semdiff` | The command line and its config file |
| `crates/semdiff-test-support` | Temporary repositories for the tests |
| `tests/fixtures/` | Examples of changes, which the tests run on |
| `docs/` | The docs, which `docs-site/` builds into a site |
| `plugins/claude-code/` | The [Claude Code plugin](plugins/claude-code/README.md) |
| `scripts/` | Tools for trying changes and checking the docs |

Read [Architecture](docs/architecture.md) first. The [contributor docs](docs/contributing/_index.md) cover [testing](docs/contributing/testing.md), [adding a language](docs/contributing/adding-a-language.md) and the [rendering rules](docs/contributing/rendering.md).

## Make a change

- **Write the test first.** For a bug, start with a test that fails, usually a [fixture](docs/contributing/testing.md#add-a-fixture).
- **Agree on changes to the output.** The [rendering rules](docs/contributing/rendering.md) define it. Open an issue before you change a symbol, a colour or a rule.
- **Keep examples generic.** Don't copy code from other projects into fixtures or docs.
- **Update the docs** in the same change when it makes a page wrong or incomplete.
- **Follow the code style** in [AGENTS.md](AGENTS.md), which applies to people and coding agents alike.

## Check it

```sh
cargo fmt --check
cargo clippy --workspace --all-targets
cargo test --workspace
scripts/docs            # if you changed the docs
just test-plugin        # if you changed the Claude Code plugin
```

With [just](https://just.systems) installed, `just check` runs the first three. `just` lists the other recipes.

For a change to rendering or staging, also [try it in poorgit](docs/contributing/testing.md#try-a-change-in-poorgit).

## Send it

- Branch from `main`, with one change per pull request.
- If a refactor makes the change clearer, put it in a commit of its own first.
- Keep the subject of a commit under 51 characters. When it needs a body, write a list of reasons, with lines under 73 characters.
- For a change to what semdiff shows, add screenshots from before and after. `scripts/screenshot` makes them.

Contributions are licensed as described in the [README](README.md#licence).
