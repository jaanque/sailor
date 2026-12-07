<p align="center">
  <img src="./assets/banner.svg" alt="sailor" width="420" />
</p>

<p align="center">
  <strong>Un gestor de paquetes ultramínimo para Node.js escrito en Rust.</strong><br />
  Rápido, síncrono, sin runtime async y con lo justo para instalar paquetes reales de npm en <code>node_modules/</code>.
</p>

---

## ¿Qué es `sailor`?

`sailor` es una alternativa minimalista a `npm` pensada para entender y ejecutar lo esencial de un gestor de paquetes JavaScript en unas pocas centenas de líneas de Rust:

- **Resolución contra npm real:** consulta `https://registry.npmjs.org` y resuelve dependencias transitivas mediante BFS.
- **Parser `semver` propio:** sin crates externos de semver; soporta `^`, `~`, `>=`, `<=`, `>`, `<`, `=`, `||`, `*`, `1.x` y tags como `latest`.
- **Instalación estándar:** descomprime los tarballs `.tgz` directamente en `node_modules/` y enlaza los ejecutables en `node_modules/.bin/`.
- **Ligero y directo:** usa `ureq` + `flate2` + `tar` + `serde_json`, sin Tokio ni runtimes pesados.

---

## Instalación

Necesitas tener [Rust](https://www.rust-lang.org/tools/install) (`cargo`) instalado:

```bash
git clone <url-del-repositorio>
cd pkg
cargo install --path .
```

> Asegúrate de tener `~/.cargo/bin` en tu `PATH` para poder invocar `sailor` desde cualquier directorio.

---

## Comandos

| Comando | Alias | Descripción |
| :--- | :--- | :--- |
| `sailor init` | — | Crea un `package.json` básico para el directorio actual |
| `sailor add <pkg[@ver]...>` | `install`, `i` | Instala uno o más paquetes en `node_modules/` y los guarda en `dependencies` |
| `sailor install` | `i` | Instala todas las dependencias declaradas en `package.json` |
| `sailor run <script>` | — | Ejecuta un script de `package.json` con `node_modules/.bin` en el `PATH` |
| `sailor list` | `ls` | Muestra los paquetes instalados en `node_modules/` y su versión |
| `sailor remove <pkg...>` | `rm`, `uninstall` | Elimina paquetes de `package.json` y borra su carpeta en `node_modules/` |

---

## Ejemplo rápido

```bash
# 1. Crea un proyecto nuevo
mkdir mi-app && cd mi-app
sailor init

# 2. Instala paquetes reales desde npm (incluyendo scoped y rangos semver)
sailor add is-odd
sailor add express@^5.0.0

# 3. Comprueba qué se instaló
sailor list

# 4. Ejecuta scripts o desinstala
sailor run test
sailor remove is-odd
```

---

## Cómo funciona por dentro

1. **Lectura del spec:** separa nombre y rango (`@scope/pkg@^1.2.0` → `@scope/pkg`, `^1.2.0`).
2. **Resolución:** descarga el manifiesto desde `registry.npmjs.org` y elige la versión estable más alta que cumpla el rango.
3. **Cola BFS:** recorre dependencias transitivas evitando duplicados y ciclos.
4. **Extracción y binarios:** descarga el `.tgz`, quita el prefijo `package/` protegiendo contra *path traversal*, escribe en `node_modules/` y crea enlaces en `node_modules/.bin/` con permisos `+x`.

---

## Estructura del código

```text
├── assets/
│   └── banner.svg      # Logo/banner vectorial
├── src/
│   ├── main.rs         # CLI y comandos (init, add, install, run, list, remove)
│   ├── package.rs      # Lectura/escritura de package.json preservando campos extra
│   ├── registry.rs     # Cliente npm, resolución BFS, extracción .tgz y .bin
│   └── semver.rs       # Parser y comparador semver propio + tests unitarios
└── Cargo.toml
```

---

## Tests

```bash
cargo test
```

---

## Limitaciones conocidas

`sailor` prioriza la simplicidad frente a la compatibilidad total con `npm`:

- **Sin lockfile:** no genera ni lee `package-lock.json`.
- **`node_modules` plano:** si dos paquetes piden versiones incompatibles de una misma dependencia, prevalece la primera instalada.
- **Solo `dependencies`:** no instala `devDependencies`, `peerDependencies` ni `optionalDependencies`.
- **Sin lifecycle scripts:** no ejecuta `preinstall` ni `postinstall`.
- **Semver básico:** cubre los rangos habituales, pero no sintaxis menos comunes como rangos con guion (`1.0.0 - 2.0.0`).
