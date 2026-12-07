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

> **Estado: en desarrollo temprano.** Arranca en QEMU para x86 y ARM, ejecuta programas estáticos, dispone de señales básicas y una shell de usuario, y tiene persistencia VirtIO/ext2 y protección de la zona de disco de Guardian probadas. ELF dinámico, hilos con memoria compartida, red, Node.js y sandbox por programa siguen incompletos. No lo uses en producción.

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
   - **IRON Guardian**, entorno de recuperación de arranque. El driver VirtIO impide escrituras del kernel en su región protegida y hay una prueba de integridad en QEMU.
4. **Ligero.** La CPU duerme cuando no hay trabajo, y un programa que falla muere solo.
5. **Del PC del año 2000 al servidor actual:** x86 de 32 bits (SSE2), x86-64 y AArch64 avanzan a la vez.
6. **Nada sin prueba.** Cada bloque tiene pruebas unitarias, de integración y QEMU proporcionadas a su alcance. La suite global se reserva para hitos grandes.

## Qué funciona hoy

| Área | Estado |
|---|---|
| Arranque | MBR BIOS propio → kernel en la imagen nativa; el disco completo de recuperación arranca MBR → IRON Guardian → kernel. GRUB/Multiboot2 es opcional en x86; ARM recibe Device Tree. |
| IRON Guardian | Rescate con contraseña (PBKDF2-HMAC-SHA256); SHA-256 comprueba el kernel activo frente a una copia conocida y `restore` puede repararlo. El driver VirtIO bloquea escrituras del kernel en su región protegida y hay una prueba de integridad en QEMU. Arranca desde USB. |
| Memoria | Mapa E820/Multiboot2/DTB, frame allocator, paginación, mapa directo, heap propio. |
| Interrupciones | APIC (x86), GICv2 (ARM), reloj a 100 Hz; los fallos de un programa sólo matan a ese programa. |
| Multitarea | Planificador preemptivo; esperas por eventos sin gastar CPU. |
| Procesos | Espacios de direcciones por proceso, ELF estáticos, `fork`/`vfork`/`execve`/`wait4`, grupos/sesiones, señales básicas, handlers, Ctrl-C al grupo en primer plano, tuberías y `poll`/`ppoll`. Hilos POSIX con memoria compartida y ELF dinámico siguen incompletos. |
| Consola | Puerto serie, VGA y teclado por interrupciones; editor UTF-8, `termios` raw/canónico, lecturas no bloqueantes y señales básicas. PTY y job control completo pendientes. |
| Archivos | VFS/initramfs, utilidades propias, VirtIO, caché write-back y sync ext2 con borrados, renombrados, truncado y symlinks persistentes. Montaje en vivo, CSPRNG y drivers avanzados pendientes. |
| Texto y cripto | UTF-8/UTF-16 completos; SHA-256, HMAC y PBKDF2 propios con vectores oficiales. |
| Base H9 | Futex privado WAIT/WAKE, `eventfd2`, `epoll` level/edge/one-shot, `mmap` privado de archivos, arranque inicial `PT_INTERP` y `CLOCK_MONOTONIC`; pruebas QEMU x86-64/i386. Aún no ejecuta glibc ni Node.js. |
| IRON Browser (B1) | Motor propio en Rust en `apps/iron-browser/`: parser HTML, DOM, cascada CSS, layout block/inline, display list, rasterizador por software y salida PNG/PPM, con barra monocroma y el logo de IRON. El mismo pipeline funciona como CLI en Linux y como `/bin/iron-browser`, proceso de usuario en IRON OS (en QEMU x86-64/x86-32 la salida es idéntica a la de Linux; AArch64 sólo compila). Escribiendo `iron-browser` en IRON OS se abre un navegador interactivo en modo texto (enlaces, historial, archivos, formularios). En Linux ya abre webs reales y busca con TLS 1.3 y HTTP propios; en IRON OS falta la red del kernel (H10). Aún sin ventana gráfica ni JavaScript. |

**Pruebas:** el repositorio incluye pruebas unitarias, de integración y escenarios QEMU para arranque, procesos, señales, terminal, persistencia y protección de Guardian. Este host ejecuta escenarios de usuario/procesos x86-64 y x86-32; la cobertura de runtime AArch64 requiere `qemu-system-aarch64`. La suite global se reserva para validar hitos grandes.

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
| `apps/iron-browser/` | IRON Browser: workspace Rust separado (motor `no_std`, CLI de Linux y ejecutable de IRON OS) |
| `scripts/` | Construcción, pruebas y grabación en USB |
| `docs/` | [Cómo está hecho](docs/SISTEMA.md), [plan por hitos](docs/PLAN.md) e [identidad de marca](docs/MARCA.md) |

## Hoja de ruta

1. **H7 — Procesos y terminal:** procesos, señales básicas, pipes, `termios` y primera shell funcionan. Faltan PTY, job control completo, ELF dinámico y sandbox.
2. **H8 + G2 — Disco y Guardian:** persistencia VirtIO/ext2 y protección de la región Guardian probadas en QEMU. Quedan operaciones avanzadas del filesystem.
3. **H9 — Node.js y desarrollo web:** ABI Linux, pthreads, cargador glibc, V8/Node, npm, TypeScript, Vite, Astro, React, Express y Next.js. El objetivo es crear, compilar y servir webs reales desde IRON OS.
4. **H10 — Red:** VirtIO-net, TCP/IP, sockets, DHCP, DNS y TLS. Se desarrolla en paralelo con H9 y habilita npm e instalaciones online.
5. **H12/H11 — Claude Code y SSH:** primero el entorno de desarrollo; después OpenSSH cliente/servidor.
6. **H13–H16 — Docker, servidores/VPS, Raspberry Pi y escritorio.**
7. **Extra — IRON Browser:** motor de navegador propio desde cero en Rust; proyecto independiente que no bloquea los hitos del sistema operativo.

El detalle y las pruebas de aceptación están en [`docs/PLAN.md`](docs/PLAN.md).

## Licencia y marca

- **Código:** [GPL-3.0](LICENSE). Puedes usarlo, estudiarlo, modificarlo y compartirlo. Si distribuyes una versión modificada, debe seguir siendo GPL-3.0, con su código y con los avisos de autoría originales.
- **Marca:** «IRON», «IRON OS» y el logo **no** están cubiertos por la licencia del código. Una versión modificada debe usar otro nombre y otro logo. Ver [`TRADEMARK.md`](TRADEMARK.md).
- **Contribuir:** ver [`CONTRIBUTING.md`](CONTRIBUTING.md), [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) y [`SECURITY.md`](SECURITY.md).
