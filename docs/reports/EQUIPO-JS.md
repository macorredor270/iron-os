# Equipo [JS] — motor JavaScript

## Regla vigente (usuario, 2026-12-30)

x86-64, x86-32 y AArch64 avanzan a la vez: cada commit compila en las tres y cada función
se prueba en las tres (QEMU) antes de empezar la siguiente. El JIT solo existe en x86-64:
en las otras dos el intérprete pasa las mismas pruebas mientras se porta.

## Cómo probar cada arquitectura

| | Pruebas de `iron-js` | Dentro de IRON OS (QEMU) |
|---|---|---|
| x86-64 | `cargo test -p iron-js` | `bash apps/iron-browser/crates/iron-js/tests/qemu.sh x86_64` |
| x86-32 | `cargo test -p iron-js --target i686-unknown-linux-gnu` | `... qemu.sh x86_32` |
| AArch64 | no hay `qemu-aarch64` de usuario; `cargo check -p iron-js --target aarch64-unknown-none` | `... qemu.sh aarch64` (única forma de ejecutarlo) |

`qemu.sh` ejecuta `tests/arch.js` como script de una página y falla si la propia página no
escribe el resultado.

## Hecho

- `s += x` en el nivel de script y `obj.texto += x` eran cuadráticos (el valor anterior
  seguía referenciado y se copiaba entero en cada vuelta).
- `obj.nombre op= v` ya no usa temporales (`Dup` + `SetField`).
- x86-32: 3 pruebas de array-likes fallaban desde antes (índices de 32 bits); ahora son `u64`.
- `tests/arch.js` + `tests/qemu.sh`: las mismas comprobaciones en el host y dentro de IRON OS.
- `tests/test262.rs`: 4 hilos como máximo y lista de fallos en `build/test262-fails.txt`.

## Medidas (x86-64, release, ms)

| Carga | Antes | Después |
|---|---|---|
| strings (100k `+=`) | 186 | 24 |
| `+=` 400k | 3049 | 112 |
| string-prop (`o.s +=`, nueva) | 184 | 26 |

Referencia inicial (mejor de 3): arranque 1,9; properties 37; calls 50; closures 44;
arrays 89; destructuring 65; json 13; regex 76; string-index 28; string-unicode 5,8;
split-replace 18; regex-long 194; classes 138; objects 90; methods 110; indexing 22;
typed 32; loop 19; loop-local 19; objeto pequeño 107 B. El resto no ha cambiado.

## Estado de pruebas

- x86-64 y x86-32: todas las de `iron-js` pasan. AArch64: compila.
- QEMU, `tests/qemu.sh`: PASS en x86-64, x86-32 y AArch64.
- QEMU, `tools/tests/test-iron-browser.sh` (tres arquitecturas): PASS.
- test262 (tc39/test262 3bdf15a6): 47854 / 49069; antes de los cambios, 47853. La única
  diferencia es un tiempo agotado menos; ninguna regresión.
- `clippy -D warnings`: falla por 12 avisos anteriores (`lexer.rs`, `math.rs`, `jit/`).

## Peticiones a otros equipos

- [KERNEL]/coordinador: añadir `tests/qemu.sh` a `tools/test-all.sh`.
- [IRON] `iron-browser-iron`: `--text` y `--dump-layout` no ejecutan los scripts. El cargador
  es progresivo, los scripts quedan para el segundo `tick` y esos modos no hacen ninguno.

## Siguiente paso

JIT en AArch64 y después en x86-32: el compilador compartido (`jit/compile.rs`) emite a
través de un ensamblador por arquitectura con la misma API que `jit/asm.rs`. Después:
`methods`, `classes` y `regex-long`.
