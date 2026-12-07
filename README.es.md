<p align="center">
  <img src="assets/logo/iron-logo.png" alt="IRON" width="560">
</p>

<p align="center">
  <b>IRON OS</b> — un sistema operativo seguro, ultraeficaz y rápido, escrito desde cero en Rust.<br>
  <i>A secure, ultra-efficient and fast operating system, written from scratch in Rust.</i>
</p>

<p align="center">
  <a href="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml"><img src="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licencia-GPL--3.0-blue" alt="Licencia GPL-3.0"></a>
  <img src="https://img.shields.io/badge/arquitecturas-x86--64%20%7C%20x86--32%20%7C%20AArch64-informational" alt="Arquitecturas">
</p>

<p align="center"><a href="README.md">English</a> · <b>Español</b> · <a href="https://macorredor270.github.io/iron-os/">Progreso</a></p>

---

> **Estado: en desarrollo temprano.** Arranca en QEMU para los targets x86 y ARM, aísla procesos de usuario y ejecuta programas estáticos sencillos de Linux. El sistema de archivos vive en memoria; almacenamiento persistente, red, señales, cargador dinámico y sandbox por programa siguen pendientes. No lo uses en producción.

<p align="center">
  <img src="assets/screenshots/iron-os-boot.png" alt="IRON OS arrancando con IRON Guardian" width="720">
</p>

## Qué es

IRON OS **no es una distribución de Linux**: el bootloader, el kernel (IRON Core), el entorno de rescate (IRON Guardian) y los drivers están escritos en este repositorio.

Pero **habla parte del idioma de Linux**: implementa un subconjunto creciente de syscalls y del contrato ELF. Ya ejecuta programas estáticos de usuario, y el repositorio incluye una prueba de compatibilidad con un programa C sin modificar y glibc estática cuando la libc del toolchain usa la base de instrucciones admitida por IRON. Todavía no es una capa de compatibilidad general para cualquier binario Linux. Ese es el camino hacia los objetivos grandes: **SSH, Node.js, Claude Code y Docker**.

Está pensado primero para **servidores y desarrollo**, después para Raspberry Pi y, al final, para escritorio.

## Filosofía

1. **Todo propio.** Sin código de terceros dentro del sistema; sólo el propio lenguaje Rust (`core`/`alloc`).
2. **Compatible con Linux por fuera, propio por dentro.** Se imita el contrato con los programas, no el código.
3. **Seguridad por capas:**
   - espacios de direcciones separados y frontera entre usuario y kernel;
   - sandbox por programa (previsto, todavía no implementado);
   - kernel/root privilegiado;
   - **IRON Guardian**, entorno de recuperación de arranque. La protección de su zona de disco frente al propio kernel sigue pendiente.
4. **Ligero.** La CPU duerme cuando no hay trabajo, y un programa que falla muere solo.
5. **Del PC del año 2000 al servidor actual:** x86 de 32 bits (SSE2), x86-64 y AArch64 avanzan a la vez.
6. **Nada sin prueba.** Cada pieza arranca de verdad en QEMU en las tres arquitecturas antes de darse por hecha.

## Qué funciona hoy

| Área | Estado |
|---|---|
| Arranque | MBR BIOS propio → kernel en la imagen nativa; el disco completo de recuperación arranca MBR → IRON Guardian → kernel. GRUB/Multiboot2 es opcional en x86; ARM recibe Device Tree. |
| IRON Guardian | Rescate con contraseña (PBKDF2-HMAC-SHA256); SHA-256 comprueba el kernel activo frente a una copia conocida y `restore` puede repararlo. La zona de disco todavía no está protegida frente a escrituras del kernel en ejecución. Arranca desde USB. |
| Memoria | Mapa E820/Multiboot2/DTB, frame allocator, paginación, mapa directo, heap propio. |
| Interrupciones | APIC (x86), GICv2 (ARM), reloj a 100 Hz; los fallos de un programa sólo matan a ese programa. |
| Multitarea | Planificador preemptivo; esperas por eventos sin gastar CPU. |
| Procesos | Espacios de direcciones por proceso, ELF estáticos, `fork`/`vfork`/`execve`/`wait4`, recolección de zombies, grupos/sesiones (`setpgid`, `getpgid`, `getpgrp`, `getsid`, `setsid`), scripts shebang, tuberías y `poll`/`ppoll` reales. Señales, hilos con memoria compartida y ELF dinámico aún no están implementados. |
| Consola | Puerto serie, VGA y teclado por interrupciones; editor canónico UTF-8 y `termios` básico para alternar consola raw/canónica (`VMIN=1`, `VTIME=0`). Todavía no hay ptys ni entrega de señales. |
| Archivos | Árbol en memoria con reglas de rutas Linux, initramfs (cpio) común y por arquitectura, llamadas de archivos y utilidades propias (`iron-rt` e `ironbox` en `/bin`). Las lecturas de `/dev/random` y `/dev/urandom` están desactivadas hasta disponer de un CSPRNG. |
| Texto y cripto | UTF-8/UTF-16 completos; SHA-256, HMAC y PBKDF2 propios con vectores oficiales. |

**Pruebas:** 108 tests unitarios en `iron-core`, 2 en `iron-box` y 48 escenarios de arranque/terminal en QEMU incluidos en la suite del repositorio. Este host puede ejecutar los escenarios de procesos en x86-64 y x86-32; las pruebas ARM necesitan un emulador QEMU de ARM. Los escenarios cubren RAM de 64 MiB a 6 GiB, arranque USB sin puerto serie, fallos provocados, programas Linux y un kernel dañado a propósito.

## Probarlo

Requisitos: Rust (la versión fijada en `rust-toolchain.toml`), NASM, LLVM (`llvm-objcopy`, `ld.lld`), Python 3 y QEMU.

```sh
# x86-64 con su bootloader propio
./scripts/build.sh
./scripts/run-qemu.sh

# Disco completo: MBR -> IRON Guardian -> kernel de 64 o 32 bits según la CPU
./guardian/build.sh
qemu-system-x86_64 -m 512M -drive file=build/iron-disk.img,format=raw -serial stdio

# AArch64
./platforms/aarch64/build.sh
qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 512M \
    -kernel build/aarch64/iron-aarch64.elf -serial stdio -display none

# Todas las pruebas
./scripts/test-all.sh
```

En un PC real: `sudo ./scripts/install-usb.sh /dev/sdX` (**borra ese disco**) y arranca en modo Legacy/CSM. Pulsa `G` durante el arranque para entrar en IRON Guardian.

## Estructura

| Carpeta | Contenido |
|---|---|
| `crates/iron-core/` | IRON Core común a todas las arquitecturas: memoria, planificador, procesos, ABI de Linux, TTY, texto y cripto |
| `crates/iron-rt/`, `crates/iron-box/` | Runtime mínimo `#![no_std]` en Rust y utilidades multiorden `/bin/ironbox` |
| `src/`, `boot/` | Capa x86-64 y bootloader BIOS |
| `platforms/x86_32/`, `platforms/aarch64/` | Capas x86 de 32 bits y ARM de 64 bits |
| `platforms/armv7/` | ARM de 32 bits (congelado: sólo arranca) |
| `guardian/` | IRON Guardian |
| `user/` | Programas de prueba de usuario |
| `scripts/` | Construcción, pruebas y grabación en USB |
| `docs/` | [Cómo está hecho](docs/SISTEMA.md), [plan por hitos](docs/PLAN.md) e [identidad de marca](docs/MARCA.md) |

## Hoja de ruta

1. **Archivos:** VFS ✅, llamadas de archivos ✅, initramfs ✅, programas propios en Rust en `/bin` ✅ (H6 ✅).
2. **Procesos e IRON Shell:** tuberías ✅; `fork`/`vfork`/`execve`/`wait4` y grupos/sesiones básicos probados en x86-64/x86-32; `termios` raw/canónico de consola (incluida lectura no bloqueante) también pasa pruebas unitarias y de serie real en ambos. Señales, ptys, IRON Shell, ELF dinámico y sandbox siguen pendientes en H7.
3. **Disco:** almacenamiento persistente, drivers de bloques y protección de escritura de la zona Guardian aplicada por el kernel (H8/G2).
4. **Varias CPUs e hilos** (H9).
5. **Red → Claude Code → SSH → Docker** (H10, H12, H11, H13).
6. **UEFI y servidores reales → Raspberry Pi → escritorio** (H14–H16).

Detalle completo en [`docs/PLAN.md`](docs/PLAN.md).

## Licencia y marca

- **Código:** [GPL-3.0](LICENSE). Puedes usarlo, estudiarlo, modificarlo y compartirlo. Si distribuyes una versión modificada, debe seguir siendo GPL-3.0, con su código y con los avisos de autoría originales.
- **Marca:** «IRON», «IRON OS» y el logo **no** están cubiertos por la licencia del código. Una versión modificada debe usar otro nombre y otro logo. Ver [`TRADEMARK.md`](TRADEMARK.md).
- **Contribuir:** ver [`CONTRIBUTING.md`](CONTRIBUTING.md), [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) y [`SECURITY.md`](SECURITY.md).
