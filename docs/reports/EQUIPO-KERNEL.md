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
- Estado compartido por grupo de hilos (directorio, `umask`, manejadores de señales, `brk`, cursor de `mmap`), sin asignaciones nuevas por syscall. Prueba: `THREAD-SHARED-STATE-OK` (iron-check) en las tres + prueba unitaria. 214 unitarias PASS.

## H12: estado
- `npm install @anthropic-ai/claude-code` funciona dentro de IRON OS (2.1.358). npm 12 no ejecuta `postinstall`: la prueba llama a `install.cjs`.
- Antes de eso, `claude --version` daba `ENOEXEC` (marcador sin binario). Una segunda ejecución acabó con `npm install` en SIGSEGV en la zona del heap (encaja con el defecto de `brk` ya corregido; sin confirmar).

## Fallos / no ejecutado
- `[FAIL] User mode self-test ... leaked bytes 4096` en el arranque con módulos de GRUB de la prueba de Node (no en `test-user.sh`). Sin investigar.
- ARMv7: no compilado (su script pide aprobación). No ejecutado: `tools/test-all.sh` completo.

## Peticiones a otros equipos / coordinador
- Ninguna por ahora.

## Siguiente paso
`IRON_TEST_PUBLIC=1 IRON_H9_STEPS=claude ./tools/tests/test-h9-node.sh`, y después los puntos de la tabla, uno a uno en las tres.
