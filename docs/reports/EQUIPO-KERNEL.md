# Equipo KERNEL — H9 y H12

**Regla (2026-12-30, usuario):** x86-64, x86-32 y AArch64 avanzan a la vez. Cada commit compila en las tres y cada función terminada se prueba en QEMU en las tres antes de empezar la siguiente.

## Línea base (2026-12-30, antes de cambiar nada)
- `tools/tests/test-user.sh`: 7/7 PASS (x86-64, x86-32, AArch64 EL1 y EL2, glibc estático).
- `tools/tests/test-h9-node.sh` (x86-64): PASS, Node v26.15.0, `node-real.js` 18/18. Node moderno solo existe aquí para x86-64 (no hay i386; no hay binario AArch64 local).

## Lista real de «lo que falta para H9» (PLAN.md contrastado con el código)
| Punto | Estado |
|-------|--------|
| `CLONE_FS`, `CLONE_SIGHAND`, `brk`/`mmap` entre hilos | **Hecho** (antes cada hilo tenía copia propia) |
| Máscara temporal en `epoll_pwait` | Hecha (`process::temporary_mask`); falta prueba en QEMU |
| epoll anidado | Falta (`ELOOP`) |
| `struct epoll_event` en AArch64 | Defecto: se usan 12 bytes, allí son 16 |
| `signalfd4` | Falta |
| `FUTEX_WAKE_OP`, futex PI, `robust_list` | Faltan |
| `MAP_SHARED` anónimo tras `fork` | Se trata como privado (defecto) |
| `MAP_SHARED` de fichero, copy-on-write | Faltan |
| W^X para V8 | `mprotect` funciona; V8 pasa con JIT |

## Hecho
- Estado compartido por grupo de hilos (directorio, `umask`, manejadores de señales, `brk`, cursor de `mmap`), sin asignaciones nuevas por syscall. Prueba: `THREAD-SHARED-STATE-OK` (iron-check) en las tres + prueba unitaria.
- `link`/`linkat` (enlaces duros, con la protección de `protected_hardlinks`; antes `ENOSYS`, lo pide `install.cjs` de Claude Code). Prueba: `HARD-LINK-OK` en las tres + unitaria. 215 unitarias y `test-user.sh` 7/7 PASS.
- Ficheros de hasta 1 GiB (antes 256 MiB: el binario de Claude Code, ~326 MB, quedaba truncado y daba `ENOEXEC`). De paso: en 32 bits un tamaño o desplazamiento >4 GiB se truncaba; `truncate` y `exec` sin memoria ya no provocan pánico (`ENOSPC`/`ENOMEM`; la vía sin memoria no tiene prueba). En x86-32 el heap del kernel (~224 MiB) sigue limitando antes que `FILE_MAX`. 216 unitarias PASS.
- Espacio de usuario desde `0x200000` en x86-64 y x86-32 (AArch64 ya lo permitía): `lld` enlaza ahí los binarios x86-64 estáticos, Claude Code entre ellos (daba `ENOMEM`). El kernel debe acabar por debajo: lo comprueban `platforms/x86_64/linker.ld` y `platforms/x86_32/build.sh`. Prueba: `LOW-ADDRESS-OK` en las tres; `test-user.sh` 7/7 PASS.

## H12: estado
- **`claude --version` (2.1.358) y `claude --help` funcionan dentro de IRON OS (x86-64)**, desde el paquete publicado y sin iniciar sesión (`IRON_TEST_PUBLIC=1 IRON_H9_STEPS=claude`: PASS). npm 12 no ejecuta `postinstall`: la prueba llama a `install.cjs`.
- x86-32 y AArch64: sin probar Claude/Node (no hay Node para i386 ni binario AArch64 local); las funciones del kernel que usa sí se prueban con iron-check.
- Faltan: git, ripgrep, PTY y control de trabajos con programas reales.

## Fallos / no ejecutado
- `[FAIL] User mode self-test ... leaked bytes 4096` en el arranque con módulos de GRUB de la prueba de Node (no en `test-user.sh`). Sin investigar.
- ARMv7: no compilado (su script pide aprobación).

## Peticiones a otros equipos / coordinador
- **[JS]:** `cargo clippy` en `platforms/x86_32` falla por 2 errores de lint en `iron-js` (p. ej. `if_same_then_else`); no es cambio de este equipo. `cargo test` en `platforms/x86_32` y `aarch64` no puede funcionar (binarios sin `std`).
- **`tools/build.sh`** (no es de este equipo): su límite de 4 MiB para el kernel ya es 2 MiB; lo garantiza el `linker.ld`, pero conviene actualizar el comentario y el número.

## Siguiente paso
git, ripgrep, PTY y control de trabajos (H12); después los puntos de la tabla de H9, uno a uno en las tres.
