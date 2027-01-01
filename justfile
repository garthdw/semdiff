set positional-arguments

# List the recipes
default:
    @just --list --unsorted

# Run what CI runs on the code
check:
    cargo fmt --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked

# Format the code
fmt:
    cargo fmt

# Run the tests, such as `just test -p semdiff-render --test staging`
test *args:
    cargo test "$@"

# Show a fixture's diff, such as `just example cart --json`
example *args:
    scripts/example "$@"

# Open a fixture in poorgit
poorgit fixture="cart":
    scripts/example --poorgit "$1"

# Lint the docs, check their links and build the site
docs:
    scripts/docs

# Preview the docs at http://localhost:1313
docs-serve:
    scripts/docs serve

# Redraw the screenshots in docs/media
docs-images:
    scripts/docs-images

# Write config.toml's schema, which the docs site publishes, from the config types
docs-schema:
    UPDATE_DOCS=1 cargo test -p semdiff documents_the_config_schema

# Test the scripts
test-scripts:
    uv run scripts/ansi2svg_test.py
    uv run scripts/fuzz_test.py
    uv run scripts/reduce_test.py

# Check the Claude Code plugin and run its tests
test-plugin:
    claude plugin validate --strict .
    claude plugin validate --strict plugins/claude-code
    claude plugin test plugins/claude-code
    scripts/check-plugin-version

# Build with optimisations and symbols, for samply
profile:
    cargo build --profile profiling

# Install semdiff from this checkout
install:
    cargo install --path crates/semdiff --locked

# Install it without the slow link of a release build; the binary is larger
install-fast:
    cargo install --path crates/semdiff --locked --profile profiling
