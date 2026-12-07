# sailor

Un gestor de paquetes ultramínimo para Node.js escrito en Rust, pensado como una alternativa ligera y básica a `npm`.

## Características

- Inicialización de `package.json`.
- Resolución e instalación de paquetes y dependencias transitivas desde `https://registry.npmjs.org` hacia `node_modules/`.
- Enlace de binarios en `node_modules/.bin/`.
- Ejecución de scripts definidos en `package.json`.
- Parser y resolutor `semver` propio (`^`, `~`, `>=`, `<=`, `>`, `<`, `=`, `||`, `*`, `1.x`, `latest`).

## Instalación

Requiere tener instalado [Rust](https://www.rust-lang.org/tools/install) (`cargo`).

```bash
git clone <url-del-repositorio>
cd pkg
cargo install --path .
```

Asegúrate de tener `~/.cargo/bin` en tu `PATH`.

## Uso

```bash
# Crear un package.json básico en el directorio actual
sailor init

# Instalar uno o varios paquetes (y guardarlos en dependencies)
sailor add is-odd
sailor add express@^5.0.0

# Instalar las dependencias listadas en package.json
sailor install   # alias: sailor i

# Ejecutar un script de package.json (con node_modules/.bin en PATH)
sailor run test

# Listar paquetes instalados en node_modules
sailor list      # alias: sailor ls

# Eliminar paquetes de package.json y node_modules
sailor remove is-odd   # alias: sailor rm, sailor uninstall
```

## Estructura del proyecto

- `src/main.rs` — CLI y subcomandos (`init`, `add`, `install`, `run`, `list`, `remove`).
- `src/package.rs` — Lectura y escritura de `package.json`.
- `src/registry.rs` — Cliente HTTP para el registro de npm, resolución BFS de dependencias, extracción `.tgz` y enlaces `.bin`.
- `src/semver.rs` — Parser y comparador de rangos semver.

## Limitaciones

Al ser una implementación ultramínima:

- **Sin lockfile:** no genera ni lee `package-lock.json`.
- **`node_modules` plano:** si dos paquetes requieren versiones incompatibles de la misma dependencia, prevalece la primera instalada.
- **Solo `dependencies`:** no instala `devDependencies`, `peerDependencies` ni `optionalDependencies`.
- **Sin scripts de ciclo de vida:** no ejecuta `preinstall` ni `postinstall`.
- **Semver simplificado:** no soporta rangos con guion (por ejemplo, `1.0.0 - 2.0.0`).
