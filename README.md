<p align="center">
  <img src="./assets/banner.svg" alt="sailor" width="420" />
</p>

<p align="center">
  Fast, central-store Node.js package manager written in Rust.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/rust-2024-orange?logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/version-0.0.1-blue" alt="Version 0.0.1" />
  <a href="https://github.com/jaanque/sailor"><img src="https://img.shields.io/badge/github-jaanque%2Fsailor-181717?logo=github" alt="GitHub" /></a>
</p>

## Install

```bash
cargo install --path .
```

Or build the optimized release binary directly:

```bash
cargo build --release
./target/release/sailor --help
```

## Usage

```bash
sailor init                       # Create package.json and .gitignore (ignores node_modules/)
sailor add <pkg[@ver]...>         # Install packages (-D for devDependencies, -O for optionalDependencies)
sailor install                    # Install dependencies from sailor.lock / package.json (alias: i)
sailor update [pkg...]            # Update packages to latest matching versions (alias: upgrade)
sailor remove <pkg...>            # Remove packages and prune orphan dependencies (aliases: rm, uninstall)
sailor run <script> [args...]     # Run a package.json script (with pre/post hooks)
sailor exec <cmd> [args...]       # Execute a binary from node_modules/.bin (alias: x)
sailor list                       # Show dependency tree (alias: ls, supports --depth and --json)
sailor outdated                   # Check for outdated direct dependencies (supports --json)
sailor info <pkg[@ver]>           # Show registry metadata for a package (alias: view)
sailor why <pkg>                  # Show why a package is installed
```

### Common Flags

- `-D, --save-dev` / `-O, --save-optional` — Save added packages to `devDependencies` or `optionalDependencies`
- `--production` / `--omit=dev` — Skip `devDependencies` during install
- `--frozen-lockfile` — Fail if `sailor.lock` is missing or out of sync with `package.json`
- `--offline` — Resolve and install strictly from the local cache
- `--ignore-scripts` — Skip `preinstall`, `install`, and `postinstall` lifecycle scripts
- `--registry <url>` — Override the registry URL
- `-q, --quiet` / `-v, --verbose` — Control output verbosity (`NO_COLOR` disables ANSI colors)

## How It Works

### 1. Central Store & Symlinks (`~/.cache/sailor/store/`)
Unlike `npm`, which copies unpacked package files into every project's `node_modules/`, `sailor` downloads and unpacks each package **once** into a content-addressed global store (`~/.cache/sailor/store/<sha256>/`, configurable via `SAILOR_CACHE_DIR`).
- Every project's `node_modules/<pkg>` is a **directory symlink** pointing to that shared store entry, so 1,000 projects using the same package share a single copy on disk.
- If a package must host a nested `node_modules/` folder due to a version conflict, only that parent package is materialized (via `clonefile` on macOS APFS, hardlinks, or copy fallback) so the shared store remains immutable.
- `sailor run` and `sailor exec` set `NODE_PRESERVE_SYMLINKS=1` so Node.js resolves transitive imports from the project's `node_modules/`.

### 2. Streaming I/O & Low Memory Footprint
- **Tarballs:** HTTP downloads stream directly to disk in a fixed **32 KB buffer** while computing SRI (`sha512`/`sha384`/`sha256`) or `shasum` (`sha1`) digests on the fly, then unpack via `BufReader` without buffering entire `.tgz` archives in RAM.
- **Concurrency:** Manifest prefetching and store population run across an 8-worker dynamic queue (`AtomicUsize` work-stealing), grouped by `node_modules/` nesting depth.

### 3. Dependency Resolution & Compact Lockfile (`sailor.lock`)
- Full SemVer 2.0 range matching (`^`, `~`, `-`, `||`, comparisons, partial versions, prereleases) and `npm:` package aliases.
- Supports `dependencies`, `devDependencies`, `optionalDependencies` (with `os`/`cpu` platform filtering), and `peerDependencies` warnings.
- Writes a compact, deterministic `sailor.lock` (valid JSON with **1 line per package**, short keys, omitted default registry URLs / `node_modules/` prefixes / redundant `shasum`, and streaming `BufReader`/`BufWriter` I/O); subsequent installs skip registry lookups when `sailor.lock` already satisfies `package.json`.
- `sailor remove` prunes unreachable transitive dependencies and cleans broken symlinks in `node_modules/.bin/`.

### 4. Registry Config & Security
- Reads project and user `.npmrc` files (`registry`, `@scope:registry`, `//host/:_authToken` with `${ENV_VAR}` expansion) as well as `NPM_TOKEN` and `npm_config_registry`.
- Enforces HTTPS tarball URLs, blocks private/loopback/metadata IPs (SSRF protection), verifies tarball integrity before unpacking, guards against tar path-traversal/zip-bombs, and prevents `.bin/` symlink hijacking.
