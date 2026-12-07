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
sailor init                   # Create a minimal package.json
sailor add <pkg[@ver]...>     # Install packages into node_modules/
sailor install                # Install dependencies from package.json (alias: i)
sailor run <script>           # Run a package.json script
sailor list                   # List installed packages (alias: ls)
sailor remove <pkg...>        # Remove packages (aliases: rm, uninstall)
```

## Notes

- Resolves dependencies from `https://registry.npmjs.org` into a flat `node_modules/` and links binaries in `node_modules/.bin/`.
- Installs `dependencies` only (no lockfile, lifecycle scripts, or `devDependencies`/`peerDependencies`).
