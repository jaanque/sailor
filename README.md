<p align="center">
  <img src="./assets/banner.svg" alt="sailor" width="420" />
</p>

<p align="center">
  Ultra-minimal Node.js package manager written in Rust.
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
