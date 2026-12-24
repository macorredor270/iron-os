<p align="center">
  <img src="assets/logo/iron-logo.png" alt="IRON" width="520">
</p>

<p align="center">
  <b>IRON OS</b> — un sistema operativo escrito desde cero en Rust: cargador de arranque, kernel, entorno de rescate y navegador propios.
</p>

<p align="center">
  <a href="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml"><img src="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licencia-GPL--3.0-blue" alt="Licencia GPL-3.0"></a>
  <img src="https://img.shields.io/badge/arq-x86--64%20%7C%20x86--32%20%7C%20AArch64-informational" alt="Arquitecturas">
</p>

<p align="center"><a href="README.md">English</a> · <b>Español</b> · <a href="https://macorredor270.github.io/iron-os/">Web de progreso</a></p>

---

> **En desarrollo temprano.** IRON OS arranca en QEMU en x86-64, x86-32 y AArch64, ejecuta programas de Linux (en x86-64 también Node.js 26 y npm, aportando el binario) y tiene shell, escritorio gráfico y navegador propio. Todavía no ejecuta Docker ni se ha validado en equipos reales. No lo uses en producción.

<p align="center">
  <img src="docs/screenshots/desktop/x86_64-desktop-and-terminal.png" alt="Escritorio de IRON OS con una terminal y el navegador" width="720">
</p>

## Qué es

IRON OS **no es una distribución de Linux**. Todo lo que forma el sistema —el cargador de arranque BIOS, el kernel (**IRON Core**), el entorno de rescate (**IRON Guardian**), los drivers, la shell y el navegador— está escrito en este repositorio, usando solo `core` y `alloc` de Rust.

Hacia los programas ofrece una **interfaz compatible con Linux**: implementa una parte creciente de las llamadas al sistema de Linux y del formato ELF, de modo que programas hechos para Linux funcionan sin cambios. Ese es el camino hacia los objetivos grandes: **SSH, Node.js, Claude Code y Docker** en servidores; después Raspberry Pi y escritorio.

## Qué funciona hoy

**Sistema**
- Cargador BIOS propio → kernel; en x86 también arranca con GRUB/Multiboot2, en ARM con Device Tree.
- Gestión de memoria con paginación, planificador expropiativo y un espacio de direcciones por proceso. Un programa que falla solo se mata a sí mismo.
- Procesos: `fork`, `vfork`, `execve`, `wait4` (con uso de CPU, memoria y page faults), grupos de procesos, sesiones, señales con `siginfo`/`ucontext` y stacks alternativos, tuberías, `poll`/`epoll`, `eventfd`, `timerfd` y futex privados.
- 99 comandos propios con nombre en español y de Linux (`ayuda` los lista), `curl` (`traer`), cliente SSH (`conectar`) e instalador de paquetes firmados (`instalar`) propios; lo instalado se conserva tras reiniciar en un disco ext2 montado (x86-64).
- En x86-64 ejecuta sin modificar `bash`, `zsh`, `fish`, `curl` y OpenSSH de Linux; `bash` también en x86-32 y AArch64.
- Terminal: edición de línea UTF-8 con las opciones extendidas de `termios` (transformaciones de entrada/salida, control de eco, `VLNEXT` e `IXON`), control de trabajos (`Ctrl-Z`, `bg`, `fg`, `Ctrl-C`) y pseudoterminales (`/dev/ptmx`). La shell ejecuta scripts con `if`/`elif`/`else`, `while`/`until`, `for`, `case`, `break` y `continue`.
- Archivos: sistema de archivos virtual, initramfs y montajes vivos de ext2/ext4 sobre VirtIO, AHCI o NVMe que sobreviven a reinicios (descriptores de 64 bits, checksums de metadatos, directorios indexados y replay jbd2 en ext4).
- Red: driver VirtIO y pila IPv4 propios con interrupciones (PIC/GIC), TCP cliente y servidor (`bind`/`listen`/`accept4`), UDP, loopback 127.0.0.1 e IPv6 (loopback y global con NDP/SLAAC), DHCP, DNS, `sendmsg`/`recvmsg`, generador aleatorio ChaCha20 y reloj de tiempo real.
- Ejecuta programas glibc estáticos sin modificar (probado en x86-32).

**IRON Guardian** — entorno de rescate con contraseña que arranca antes que el sistema. Comprueba el kernel con SHA-256, guarda una copia protegida y puede restaurarla. El propio kernel se niega a escribir en la zona del disco de Guardian. Guarda y restaura instantáneas del sistema y de las particiones de datos (primera etapa: unos 4 MiB de datos).

**Gráficos** — framebuffer (`/dev/fb0`), ratón (`/dev/input/mice`) y un escritorio propio, `iron-desktop`, con ventanas, terminales que ejecutan `/bin/sh` y el navegador.

**IRON Browser** — motor de navegador propio: HTML, CSS (hojas externas, layout de bloque y en línea, tablas, flexbox, floats, posicionamiento, `inline-block` y esquinas redondeadas), tipografías de cada página (TTF, OTF, WOFF y la mayoría de WOFF2) y una propia suavizada (IRON Sans), controles de formulario reales, imágenes PNG, JPEG, GIF, SVG y WebP, TLS 1.3 y 1.2, HTTP y DNS. Abre webs HTTPS reales dentro de IRON OS y en Linux. Su motor JavaScript propio, `iron-js`, ejecuta los scripts de las páginas: eventos del DOM, timers, promesas, `fetch`/`XMLHttpRequest` (GET, POST, PUT, PATCH y DELETE) y módulos ES con imports enlazados. También tiene WebAssembly con SIMD, WebGL 1 por software y vídeo VP9 (aún sin sonido).

Todo esto lo comprueban tests unitarios y escenarios en QEMU en las tres arquitecturas (`tools/test-all.sh`).

## Pruébalo

Necesitas Rust (la versión está fijada en `rust-toolchain.toml`), NASM, LLVM (`llvm-objcopy`, `ld.lld`), Python 3 y QEMU.

```sh
# x86-64 con el cargador de arranque propio
./tools/build.sh
./tools/run-qemu.sh

# Disco completo: MBR -> IRON Guardian -> kernel de 64 o 32 bits según la CPU
./guardian/build.sh
qemu-system-x86_64 -m 512M -drive file=build/iron-disk.img,format=raw -serial stdio

# AArch64
./platforms/aarch64/build.sh
qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 512M \
    -kernel build/aarch64/iron-aarch64.elf -serial stdio -display none

# El navegador en Linux
cd apps/iron-browser && cargo run --release -p iron-browser-linux -- --window https://es.wikipedia.org

# Todos los tests (tarda un rato)
./tools/test-all.sh
```

Dentro de IRON OS, escribe `help`. `sh` abre IRON Shell, `iron-browser` abre el navegador en modo texto e `iron-browser --window` el gráfico. Arrancando QEMU con `-fw_cfg name=opt/iron/desktop,string=1` se abre el escritorio.

En un PC real: `sudo ./tools/install-usb.sh /dev/sdX` (**borra ese disco**), arráncalo en modo Legacy/CSM y pulsa `G` durante el arranque para entrar en IRON Guardian.

## Organización del repositorio

```text
iron-os/
├── kernel/          IRON Core: el kernel común a todas las arquitecturas
├── platforms/       Lo que cada arquitectura necesita para arrancarlo
│   ├── x86_64/      cargador BIOS (boot/), kernel x86-64, config. de GRUB
│   ├── x86_32/      x86 de 32 bits (PCs con SSE2, de los 2000 en adelante)
│   ├── aarch64/     ARM de 64 bits (QEMU virt; Raspberry Pi más adelante)
│   └── armv7/       ARM de 32 bits, congelada: solo arranque
├── guardian/        IRON Guardian, el entorno de rescate
├── userland/        Todo lo que corre en espacio de usuario
│   ├── iron-rt/     runtime mínimo de Rust para programas (sin libc)
│   ├── iron-box/    IRON Shell y las utilidades de /bin
│   ├── iron-nettools/ curl, cliente SSH e instalador de paquetes propios
│   ├── asm-tests/   programas de prueba en ensamblador por arquitectura
│   └── rootfs/      archivos que se copian al initramfs (/etc, /usr/share)
├── apps/
│   └── iron-browser/  IRON Browser: motor, JavaScript y escritorio
├── tests/           entradas de prueba que no son código Rust
├── tools/           compilación, tests en QEMU e instalador USB
├── docs/            plan, diseño y normas del proyecto
├── assets/          logo e imágenes
└── web/             web de progreso (se genera a partir de estos documentos)
```

## Documentación

- [`docs/PLAN.md`](docs/PLAN.md) — hitos, estado y pruebas de aceptación.
- [`docs/SISTEMA.md`](docs/SISTEMA.md) — cómo está construido el sistema.
- [`docs/IRON-BROWSER.md`](docs/IRON-BROWSER.md) — diseño y límites del navegador.
- [`CHANGELOG.md`](CHANGELOG.md) — qué ha cambiado.

## Hoja de ruta

1. **H9 — Node.js:** hilos, glibc dinámico, V8/Node, npm y frameworks. Almacenamiento (H8) está completo: ext2/ext4 sobre VirtIO, AHCI y NVMe, con particiones, montajes vivos y recuperación tras un corte.
2. **H9 — Node.js y desarrollo web:** hilos, programas glibc dinámicos, V8/Node, npm y frameworks.
3. **H10 — Red:** sockets de servidor, loopback, IPv6 (NDP/SLAAC) e interrupciones de red.
4. **H11/H12 — SSH y Claude Code.**
5. **H13–H16 — Docker, servidores reales, Raspberry Pi y escritorio.**
6. **IRON Browser:** ejecutar el JavaScript de las páginas y, después, la web moderna.

## Licencia y marca

- **Código:** [GPL-3.0](LICENSE). Las versiones modificadas que distribuyas deben seguir siendo GPL-3.0, con su código fuente y los avisos originales.
- **Marca:** "IRON", "IRON OS" y el logo no están cubiertos por la licencia del código; las versiones modificadas deben usar otro nombre y otro logo. Ver [`docs/TRADEMARK.md`](docs/TRADEMARK.md).
- **Contribuir:** [`docs/CONTRIBUTING.md`](docs/CONTRIBUTING.md), [`docs/CODE_OF_CONDUCT.md`](docs/CODE_OF_CONDUCT.md) y [`docs/SECURITY.md`](docs/SECURITY.md).
