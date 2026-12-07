<p align="center">
  <img src="./assets/banner.svg" alt="sailor" width="420" />
</p>

<p align="center">
  Ultra-minimal Node.js package manager written in Rust.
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

## Usage

```bash
sailor init                       # Create a minimal package.json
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

## Features

- **Lockfile & Cache:** Deterministic `sailor.lock` (`--frozen-lockfile`), local disk cache (`--offline`), and concurrent downloads.
- **Full Dependency Graph:** Supports `dependencies`, `devDependencies` (`--production` / `--omit=dev`), `optionalDependencies` (`os`/`cpu` checks), `peerDependencies` warnings, `npm:` aliases, and nested `node_modules/` on version conflicts.
- **Registry & Auth:** Reads `.npmrc` (`registry`, `@scope:registry`, `_authToken` with `${ENV_VAR}`), `NPM_TOKEN`, and `--registry`.
- **Security:** HTTPS enforcement, SSRF checks, SRI (`sha512`/`sha384`/`sha256`) & `shasum` verification, atomic path-traversal-safe extraction, and `.bin/` hijack protection.
