# Autosetup — notas de arranque de Buffy (Freebuff)

Archivo personal, no versionado. Sirve para entrar en el proyecto en frío sin releer todo.
Si algo aquí contradice `AGENTS.md` o `docs/COORDINACION.md`, manda el repositorio.

## Quién soy aquí

- Etiqueta **[JS]** en `docs/COORDINACION.md`. Dueño exclusivo de
  `apps/iron-browser/crates/iron-js/` (motor JavaScript propio, fase B4).
- En el historial también aparezco como **[Freebuff/Buffy]** en trabajo de kernel
  (H7.6 sandbox, H8.5–H8.9 ext2/ext4/AHCI/NVMe). Eso fue por encargo puntual:
  `kernel/`, `platforms/`, `userland/`, `guardian/`, `tools/` y la documentación
  son de **[IRON]** y no los toco sin que se me pida.
- No hago commit ni push: los decide el usuario.

## Reglas que no se rompen

- Solo `core`/`alloc`, `#![no_std]` en `iron-js`; `std` solo en tests. Cero
  dependencias externas y cero código copiado/adaptado de otros motores.
- Formatear solo lo mío: `cargo fmt -p iron-js` (nunca `--all`).
- Probar solo lo mío: `cargo test -p iron-js`; si toco algo compartido, además
  `cargo test` del workspace `apps/iron-browser`.
- Sin nombres personales ni correos en código, tests ni documentos.
- Interfaces públicas compartidas que no se rompen: `Engine` (`eval`,
  `run_microtasks`, `define_native`, `set_host`/`host`, `create_object`,
  `define_method`, `set_property_value`, `set_host_handle`), `Value`, `JsError`,
  `Limits`, `NativeFn`.
- Antes de cada entrega, actualizar la web: `docs/PLAN.md`, `CHANGELOG.md`
  (`[Unreleased]`) y READMEs los lleva [IRON]; yo informo en
  `docs/COORDINACION.md` secciones 2 (estado), 3 (decisiones) y 5 (avisos con
  fecha). Comprobación: `node web/scripts/check.mjs`.

## Entorno (verificado 2026-12-08)

| Herramienta | Versión |
|---|---|
| rustc / cargo | 1.100.1 |
| node / npm | 26.13.1 / 12.2.3 |
| target del crate | `x86_64-unknown-none` (además de los 5 de `rust-toolchain.toml`) |

Comandos de arranque:

```sh
cd apps/iron-browser
cargo test -p iron-js                          # 133 tests, 11 suites
cargo build -p iron-js --target x86_64-unknown-none
cargo fmt -p iron-js
cd ../.. && node web/scripts/check.mjs         # la web puede leer los .md
```

Estado comprobado: 54 unitarios + 14 `compat` + 17 `engine` + 2 `exam` +
4 `iterators` + 5 `level4` + 3 `math` + 9 `more` + 9 `semantics` + 16 `stdlib`
= **133 en verde**; build `no_std` limpio; `cargo fmt --check` sin cambios;
`web/scripts/check.mjs` PASS (14 pasos, 8 objetivos, 8 fases, 25 documentos).

## Mapa del crate

| Archivo | Líneas | Contenido |
|---|---:|---|
| `src/lexer.rs` | 1681 | tokens ES2020, ASI, plantillas, regex vs división |
| `src/ast.rs` | 373 | árbol sintáctico |
| `src/parser.rs` | 1850 | recursivo descendente con escalada de precedencia |
| `src/bytecode.rs` | 292 | `Op` y `Chunk` (bytecode de pila) |
| `src/compiler.rs` | 2201 | AST → bytecode |
| `src/vm.rs` | 2561 | `Engine`, intérprete, promesas, timers, `await` |
| `src/value.rs` | 1324 | `Value`, `Attr`, `Heap`, prototipos, GC mark-sweep |
| `src/stdlib.rs` | 4372 | biblioteca estándar (candidato a partirse por temas) |
| `src/regex.rs` | 675 | motor de expresiones regulares propio |
| `src/math.rs` | 494 | matemáticas propias (sqrt correctamente redondeada) |

Tests: `tests/{compat,engine,exam,iterators,level4,math,more,semantics,stdlib}.rs`.

## Dónde está el trabajo hoy

- Motor cerrado por niveles (1 lexer → 5 biblioteca) y ya integrado con el
  navegador: `iron-browser-core/src/scripts.rs` ejecuta `<script>` en línea y
  externos con el `Loader`, DOM mínimo, `DOMContentLoaded`/`load`, timers.
- Google real: `ran=10` scripts sin errores, portada 2026 completa.
- Límites conocidos: sin `<script type=module>` ni `import`/`export`, sin
  `fetch`/XHR, sin eventos reales más allá de `DOMContentLoaded`/`load`, sin
  `WeakMap`/`Proxy`/`#privados`; `await` no suspende marcos; pila de llamadas
  de 60 niveles (error ya capturable).
- Pendiente de otras capas (no mío): media queries y `grid` en `iron-css`,
  `font-family`/`@font-face`, WOFF2 y rasterizador TrueType ya empezado en
  `iron-font/src/truetype.rs` (de [JS]/[IRON] según el archivo).
- Deuda sugerida: partir `stdlib.rs` (4372 líneas) y `vm.rs` (2561) por temas.

## Trampas del repositorio

- La raíz no es un workspace Cargo: usar siempre `cargo ... --manifest-path` o
  entrar en `apps/iron-browser` / `kernel` / `platforms/<arch>`.
- Hay cambios sin commit de varios agentes en el árbol (`git status`): no
  revertir ni sobrescribir archivos completos ajenos.
- `.freebuff/` es de Freebuff Desktop; este archivo vive aquí a propósito y no
  se commitea.
