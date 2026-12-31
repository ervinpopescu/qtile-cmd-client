# qtile-cmd-client (qticc)

[![codecov](https://codecov.io/github/ervinpopescu/qtile-cmd-client/graph/badge.svg?token=AZWI2H69RP)](https://codecov.io/github/ervinpopescu/qtile-cmd-client)

A high-performance Rust implementation of the Qtile command client.

`qticc` is a fast alternative to the standard Python-based `qtile cmd-obj`. It interacts with Qtile's IPC via Unix sockets to traverse the command graph and execute functions.

## Performance

Measured against headless Qtile `0.38.0+d4f43aa` on Xvfb (default config, release binary, median wall time; 100 runs for `qticc` and `/usr/bin/true`, 30 runs for `qticc cmd-obj`, 3 runs for Python `qtile cmd-obj` except 1 run for root help):

| Command | Python `qtile cmd-obj` | `qticc` |
| --- | ---: | ---: |
| `/usr/bin/true` (spawn floor) | - | 0.42 ms |
| `qticc --version` | - | 0.69 ms |
| `cmd-obj -f windows` | 473.79 ms | 1.15 ms |
| `cmd-obj -f status` | 466.52 ms | 1.15 ms |
| `cmd-obj -o group 1 -f info` | - | 0.99 ms |
| `cmd-obj -o bar bottom -f info` | - | 2.12 ms |
| `cmd-obj` (root help listing, 1 IPC call) | 504.95 ms | 3.42 ms |

For a single command call (`-f windows`), Qtile's own IPC server takes ~0.24 ms and process spawn takes ~0.42 ms, leaving ~0.49 ms in `qticc`. For root help (`cmd-obj`), Qtile's server takes ~2.31 ms to collect all command docstrings in one `eval` call.

Qtile's IPC server closes the Unix socket after each command, so batching multiple commands requires server-side support (not changed here).

## Development and Testing

A `justfile` is provided to simplify common tasks.

### Local Development

```bash
just build      # Build the release binary
just test       # Run unit tests
just clippy     # Run linting
```

### Containerized Testing

You can run the full integration test suite (which requires a running Qtile instance) inside a clean Docker container based on Debian Sid.

```bash
# Build and run X11 tests (defaults to Python 3.13)
just docker-test-x11

# Build and run Wayland tests for a specific Python version
just docker-test-wl PYTHON_VERSION=3.13

# Drop into a shell inside the test container
just docker-shell
```

## CI/CD Pipeline

The project uses GitHub Actions (`.github/workflows/rust.yml`) which:

1. Runs on a self-hosted runner with shared PVC support at `/opt/hostedtoolcache`.
2. Automatically caches Rust and Python dependencies.
3. Runs linting and integration tests across multiple Python versions.

## Installation

```bash
cargo install --path .
```

## Usage

```bash
qticc cmd-obj [-o <object_path...>] [-f <function>] [-a <args...>] [-k <KEY=VALUE...>] [-s <socket>] [--info] [--json]
```

- `-o`, `--object`: space-separated command graph path (defaults to `root`).
- `-f`, `--function`: function to execute; `help` or omitted lists available commands.
- `-a`, `--args`: positional arguments (passed as strings so Qtile applies its type hints; negative numbers supported).
- `-k`, `--kwargs`: keyword arguments as `KEY=VALUE` pairs.
- `-s`, `--socket`: explicit Unix socket path for IPC.
- `-i`, `--info`: print documentation for the named function (requires `-f`).
- `-j`, `--json`: emit compact single-line JSON (including `null` for `None`).

## Coverage graph

[![codecov graph](https://codecov.io/github/ervinpopescu/qtile-cmd-client/graphs/icicle.svg?token=AZWI2H69RP)](https://codecov.io/github/ervinpopescu/qtile-cmd-client)

## Nix

Build, run checks, or open a development shell with flakes:

```bash
nix build
nix run . -- --help
nix flake check
nix develop
```

Tests that need a live Qtile socket (X11 or Wayland) stay marked `#[ignore]` and run in the existing `rust.yml` workflow, not in the Nix sandbox.

## License

GNU GENERAL PUBLIC LICENSE Version 3
