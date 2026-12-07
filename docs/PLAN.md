# IRON OS — plan maestro

Objetivos finales, por orden de llegada:

1. ✅ **Texto Unicode normal**: UTF-8 y UTF-16 correctos en todo el sistema.
2. **Node.js** ejecutándose sin modificar.
3. **Claude Code** funcionando dentro de IRON OS.
4. **SSH** funcionando (cliente y servidor).
5. **Docker** (contenedores Linux) funcionando.
6. **Hardware real:** servidores y VPS → Raspberry Pi → escritorio.

Claude Code va antes que SSH: en cuanto hay red, Node.js y Claude Code ya pueden funcionar, y SSH no los bloquea.

## Orden de trabajo

Cada paso se cierra con pruebas en QEMU en x86-64, x86-32 y AArch64. Las horas son estimaciones de trabajo con agente (incluyen esperar a la suite) y se corrigen al cerrar cada paso.

| # | Hito | Qué aporta | Horas | Estado |
|---|---|---|---|---|
| 0 | Base — H0 a H5, T, G1 y H6.1–H6.3 | arranque, memoria, interrupciones, scheduler, modo usuario, consola, Guardian, archivos | ≈34 hechas | ✅ |
| 1 | H6 — Archivos | VFS, llamadas de archivos, initramfs y programas propios en `/bin` (`iron-rt` e `ironbox`) | ≈5 hechas | ✅ |
| 2 | H7 — Procesos y terminal | procesos, grupos/sesiones, señales, pty, cargador dinámico, IRON Shell, sandbox | ≈9–14 restantes | 🔄 falta validar H7.2/H7.3.1/H7.4.1 en AArch64 y completar H7.3.2/H7.4.2–H7.6 |
| 3 | H8 — Disco | virtio-blk, caché y ext2: los datos sobreviven al reinicio | 8–12 | ⏳ |
| 4 | G2 — Guardian intocable | zona protegida del disco que el sistema no puede escribir | 2–3 | ⏳ |
| 5 | H9 — Runtime de Node.js | hilos, `futex`, `epoll`, JIT, varias CPUs → `node` arranca | 20–40 | ⏳ |
| 6 | H10 — Red | virtio-net, TCP/IP, DHCP, DNS y sockets → `fetch` HTTPS desde Node | 15–30 | ⏳ |
| 7 | **H12 — Claude Code** | `git`, `rg`, `bash` y la sesión completa | 10–20 | ⏳ |
| 8 | H11 — SSH | cliente y servidor OpenSSH | 5–10 | ⏳ |
| 9 | G3 — Instantáneas | copias del sistema restaurables desde el Guardian | 5–10 | ⏳ |
| 10 | H13 — Docker | namespaces, cgroups, overlayfs | 30–60 | ⏳ |
| 11 | H14 — Servidores y VPS | UEFI, ACPI, drivers de servidor, Oracle Cloud | 15–25 | ⏳ |
| 12 | H15 — Raspberry Pi 4 y 5 | arranque y SSH en Pi físicas | 15–30 | ⏳ |
| 13 | H16 — Escritorio | consola gráfica, USB, ratón y audio | 40–80 | ⏳ |

## Decisiones de base

- **El kernel es 100 % propio.** Los programas que corren encima (Node.js, OpenSSH, Git, Docker, Claude Code…) son de terceros y se ejecutan sin modificar, como en cualquier sistema operativo. Eso no afecta a la licencia de IRON OS.
- **Compatibilidad con el ABI de Linux.** Para ejecutar Node, OpenSSH o Docker sin portarlos, el kernel implementa las syscalls de Linux, el formato ELF y la semántica de procesos, ficheros, sockets y terminales de Linux. Es el mismo enfoque que gVisor o el *linuxulator* de FreeBSD.
- **Tres arquitecturas activas: x86-64, x86-32 y AArch64.** Avanzan juntas en cada hito:
  - Todo lo que pueda ser común va en `crates/iron-core`: memoria, scheduler, VFS, red, syscalls, texto y terminal. Así cada mejora llega a las tres a la vez.
  - Cada arquitectura sólo implementa su capa propia: tablas de páginas, excepciones e interrupciones, timer, cambio de contexto, entrada de syscalls y arranque.
  - **Un hito no se cierra hasta que `scripts/test-all.sh` pasa en las tres.**
- **ARMv7 congelada: sólo arranque.** Se mantiene lo que ya tiene (arranque en QEMU `virt`, MMU identity, terminal serie y UTF-8) y la suite comprueba en cada cambio que sigue compilando y arrancando. No recibe funciones nuevas ni ABI de Linux. Se puede reactivar si algún día interesa la industria o los routers (i.MX6 y similares).
- **Orden de trabajo dentro de cada hito: x86-64 → AArch64 → x86-32.** x86-64 es la arquitectura de referencia: cada pieza se diseña y depura primero allí y después se porta a las demás antes de cerrar el hito.
- **ABI de Linux en las tres activas.** Cada una usa el ABI de Linux de su arquitectura: x86-64 `syscall`, AArch64 `svc #0` e i386 `int 0x80`/`sysenter`, con sus propias tablas de números.
- **Lo que depende de terceros no está en nuestra mano.** Que un programa exista para una arquitectura lo decide su proyecto, no IRON OS:

  | Programa | x86-64 | AArch64 | x86-32 |
  |---|---|---|---|
  | busybox, shell, Git, OpenSSH | sí | sí | sí |
  | Node.js | oficial | oficial | sin builds oficiales: compilar desde fuente |
  | Claude Code | sí | sí | no publicado |
  | Docker | oficial | oficial | no publicado |

  El kernel ofrecerá lo mismo en las tres; los objetivos H9–H13 se prueban en cada arquitectura en la que exista el programa.
- **Rust estable y `core`/`alloc`.** No hay crates externos.
- **Cada hito acaba con un test automático en QEMU.** Nada se marca hecho sin prueba.
- **Hardware objetivo:** PCs de 2000 en adelante (x86-32 con SSE2, x86-64) y ARM de 64 bits (servidores, VPS y Raspberry Pi 4/5). ARMv7 sólo como target congelado. Sin targets de 16 bits.

## Uso objetivo: desarrollo y servidores

IRON OS se orienta primero a **desarrollo y servidores sin pantalla**, no a uso doméstico. En la práctica:

- **La consola es el puerto serie, la pantalla de texto con teclado (consola local de servidor) y, más adelante, SSH.** No hay escritorio gráfico ni ratón hasta la fase doméstica.
- **El hardware prioritario son las máquinas virtuales y los servidores:** QEMU/KVM, VPS en la nube y servidores x86-64 y AArch64. Los drivers primero son los virtio (red, disco, consola) y después NVMe/AHCI y NICs de servidor.
- **Funciones de servidor por delante:** red estable, SSH, almacenamiento fiable, procesos en segundo plano, logs, relojes precisos y contenedores.
- **Raspberry Pi y escritorio, después** (H15 y H16).

## Prioridades actuales

- **El núcleo y los hitos hasta Claude Code (H6 → H12, ver «Orden de trabajo») van por delante de todo lo demás.**
- **El cargador UEFI puede esperar hasta H14.** QEMU arranca por BIOS y no bloquea ningún hito. Pero es **obligatorio para la nube**: las VPS modernas (por ejemplo las AArch64 de Oracle Cloud) sólo arrancan por UEFI. Se hará antes de desplegar en una VPS real.
- **El TLS propio e `iron-curl` dejan de ser urgentes.** Node trae OpenSSL y OpenSSH trae su criptografía, así que para HTTPS y SSH basta con que el kernel dé sockets TCP. Quedan como objetivo opcional a largo plazo, igual que el SSH propio.
- **Orden de hardware real:** servidores y VPS (H14) → Raspberry Pi (H15) → escritorio (H16).

## Niveles de privilegio

De menos a más poder (sin hipervisor: ver «Decisión: sin hipervisor»):

1. **Usuario (ring 3 / EL0).** Los programas de siempre.
2. **Sandbox por programa.** Cada programa corre encerrado por el kernel y no puede salir: sólo tiene los permisos que declara (ficheros, red, dispositivos), sus syscalls se filtran y ve su propio árbol de ficheros y procesos. Por defecto, nada.
3. **Root / kernel (ring 0 / EL1).** El usuario dueño de la máquina tiene control total del sistema, salvo una cosa: no puede tocar al Guardián.
4. **Guardián.** Entorno de rescate propio, como el modo seguro de una consola:
   - Sólo se entra arrancando la máquina, con contraseña.
   - El sistema no puede borrarlo ni modificarlo: el kernel de IRON OS se niega a escribir su zona del disco, también para root, y no hay forma de quitar esa regla desde dentro.
   - Sirve para recuperar la máquina: kernels verificados con SHA-256, copia buena protegida e instantáneas que el sistema no puede borrar (contra borrados y ransomware).
   - Sólo se actualiza desde fuera (medio de instalación), nunca desde IRON OS.
   - Opcional para blindarlo del todo: llevarlo en un USB o una SD con protección física de escritura.

### Decisión: sin hipervisor
Se descartó que el Guardián fuera un hipervisor siempre activo:
- No funcionaría en los VPS: ya son máquinas virtuales y casi ningún proveedor da virtualización anidada.
- Los PCs de 2000-2005 no tienen VT-x/AMD-V.
- El coste es enorme, y sin IOMMU la protección se puede saltar con DMA.
- Chocaría con Docker.

Es el mismo enfoque que el modo seguro de las consolas, el recovery de Android o el de ChromeOS: arranque verificado más una zona de rescate que el sistema no puede escribir.

## Hitos

Estado: ✅ hecho · 🔄 en curso · ⏳ pendiente.

### H0 — Base ✅
Bootloader BIOS propio para x86-64 y x86-32, compatibilidad Multiboot2, kernels de 4 arquitecturas, terminal serie, SHA-256, framing SSH, frame allocator prototipo y suite de tests en QEMU.

### H1 — Texto Unicode (UTF-8 / UTF-16) ✅ (consola serie)
- Codificador y decodificador UTF-8 estrictos: rechazan sobrelargos, surrogates, valores > U+10FFFF y secuencias truncadas.
- Decodificador incremental byte a byte para la entrada de terminal.
- UTF-16 LE/BE con pares surrogate; conversión UTF-8 ↔ UTF-16 sin heap.
- Ancho de columna: combinantes con ancho 0 y CJK/emoji con ancho 2.
- La terminal acepta y edita UTF-8: el borrado elimina el carácter entero y no un byte suelto.
- Después (con H16, escritorio): fuente bitmap propia para la consola gráfica.

**Prueba (superada):** los 1.112.064 valores escalares codificados y decodificados contra `core` en UTF-8 y UTF-16, validación UTF-8 cotejada con `core` en todos los patrones de 1–3 bytes, y QEMU con `ñandú € 日本 😀`, borrado de caracteres anchos y un byte inválido en la terminal de las 4 arquitecturas (incluida ARMv7). Código: `crates/iron-core/src/text/` y `terminal.rs`. La consola gráfica con fuente propia queda para H16.

### H2 — Memoria ✅
- Mapa de memoria normalizado: solapamientos resueltos a favor de la clasificación más restrictiva. Fuentes:
  - x86: BIOS E820, obtenido por el trampolín de 16 bits del cargador propio, o Multiboot2.
  - AArch64: Device Tree (nodos `memory`, `/memreserve/`, `/reserved-memory`), con parser FDT propio.
- Reservas: primer MiB en x86, imagen del kernel, DTB, estructura Multiboot2 y bitmaps del allocator.
- Frame allocator integrado; los bitmaps se colocan en RAM libre.
- Mapa directo de toda la RAM (sin los huecos de dispositivos):
  - x86-64: HHDM en `0xFFFF800000000000` con NX.
  - AArch64: HHDM vía TTBR1 con XN.
  - x86-32: mapa directo en `0x80000000` (hasta 1792 MiB de RAM) con páginas PSE de 4 MiB; sin PAE no hay NX ni RAM por encima de 4 GiB.
- Mapeador de páginas de 4 KiB y `translate` (en AArch64 con `AT S1E1R`).
- Heap del kernel propio (lista libre con fusión), ampliable bajo demanda; habilita `alloc` (`Vec`, `String`, `BTreeMap`).
- **Movido a H5:** kernel en la mitad alta, W^X del propio kernel y guard pages, porque dependen de separar el espacio de usuario.

**Prueba (superada):** QEMU con 64 MiB, 128 MiB, 512 MiB y 6 GiB en las tres arquitecturas activas: frames únicos escritos y leídos por el mapa directo, doble liberación rechazada, `translate`, un `Vec` de 4–16 MiB que obliga a crecer al heap, `String` UTF-8 y `BTreeMap`, con todo devuelto al final. Comando `mem` en la terminal. `scripts/test-memory.sh`.

### H3 — Interrupciones y tiempo ✅ (base)
- **x86-64:** GDT con TSS e IST (NMI, #DF y #MC en pilas propias), IDT con las 32 excepciones, Local APIC con timer periódico de 100 Hz calibrado con el PIT, TSC calibrado, PIC 8259 reubicado y enmascarado, `hlt` en reposo.
- **x86-32:** lo mismo con IDT de 32 bits; el #DF se atiende por puerta de tarea (TSS propia con pila y CR3 propios).
- **AArch64:** tabla de vectores `VBAR_EL1`, GICv2 localizado por el Device Tree, timer genérico virtual (PPI 27) a 100 Hz, `wfi` en reposo; funciona entrando en EL1 o en EL2.
- **Fallos:** volcado de registros (RIP/ELR, CR2/FAR, código de error/ESR) y parada controlada. #BP/BRK vuelven y continúan.
- **Terminal:** comandos `uptime` y `fault pf|ud|de|df|bp`.
- **Pendiente** (se hará cuando lo necesite un driver, H8/H10/H14):
  - IOAPIC y tablas ACPI (MADT), IRQ de la UART.
  - GICv3: lo necesitan servidores ARM como Ampere y Graviton.
  - Reloj de pared (RTC).

**Prueba (superada):** `scripts/test-interrupts.sh`. Timer, `uptime` y breakpoint que vuelve en las tres arquitecturas; page fault, opcode inválido, división por cero y double fault con pila rota diagnosticados en x86-64 y x86-32; data abort e instrucción indefinida en AArch64; AArch64 entrando en EL2.

### H4 — Scheduler ✅ (una CPU)
- Planificador round-robin preemptivo común (`crates/iron-core/src/sched.rs`): hilos del kernel con pila propia de 64 KiB, quantum de un tick (10 ms), `sleep_ms`, `yield_now`, `join`, salida al volver de la función, liberación diferida de pilas y un hilo `idle` que sólo corre cuando no hay nada más.
- Cambio de contexto por arquitectura:
  - x86-64: registros callee-saved; el kernel es soft-float.
  - x86-32: EBX/ESI/EDI/EBP, más `fxsave`/`fxrstor` en cada interrupción.
  - AArch64: x19–x30 y d8–d15, más q0–q31/FPSR/FPCR en cada excepción.
- **Expulsión segura:** el timer no expulsa a un hilo que tiene un spinlock cogido. Así se evita el interbloqueo en una sola CPU, por ejemplo con el heap.
- **Bug corregido de H3:** los manejadores de interrupción podían pisar los registros SSE (x86-32) o NEON (AArch64) del código interrumpido.
- Comando `ps`.
- **Pendiente:** SMP, en H9, con locks que deshabiliten interrupciones y colas por CPU.

**Prueba (superada):** en las tres arquitecturas activas:
- Dos hilos que nunca ceden la CPU avanzan los dos (expulsión por el timer).
- Dos hilos de coma flotante, expulsados a mitad de cálculo, obtienen el resultado bit a bit exacto.
- Un hilo que duerme despierta 3 veces a tiempo.
- Todos los hilos terminados se liberan.

Prueba negativa: quitando `fxsave`, el test falla.

### H5 — Modo usuario, syscalls y ELF ✅
- Capa común `crates/iron-core/src/process.rs`: carga de ELF estáticos (ELF64 y ELF32, también PIE), pila inicial al estilo Linux (argv, envp, auxv con AT_RANDOM/AT_PLATFORM/AT_EXECFN), copia validada desde y hacia usuario, salida, muerte por fallo y registro de programas (`run <programa>`).
- Syscalls de Linux comunes (`linux.rs`): `read`, `write`, `writev`, `close`, `brk`, `mmap`/`mmap2` (solo `MAP_PRIVATE|MAP_ANONYMOUS` con permisos representables), `munmap`, `mprotect`, `madvise` (consejos no mutantes), `uname`, `fstat`/`fstatat`, `clock_gettime`(64), `getrandom`, `exit_group`… `MAP_SHARED`, archivos, `PROT_NONE` y permisos solo-escritura/solo-ejecución aún no se soportan. Cada arquitectura traduce su numeración.
- Por arquitectura:
  - x86-64: ring 3, `syscall`/`sysret`, TLS con `arch_prctl` (FS). El kernel sólo conserva los 4 MiB bajos (supervisor) y la mitad alta; usuario en `0x400000–0x7FFFFFFFF000`.
  - x86-32: ring 3, `int 0x80` con la numeración i386, TLS con `set_thread_area` (GDT y %gs), TSS.ESP0 por hilo. Reparto 2/2 GiB: usuario en `0x400000–0x80000000`, mapa directo en `0x80000000`, heap en `0xF0000000`.
  - AArch64: EL0, `svc`, TTBR0 por proceso y kernel/dispositivos en TTBR1; SP_EL0 y TPIDR_EL0 por excepción.
- Un fallo en modo usuario mata sólo al proceso (código 139 para fallos de memoria) y el kernel sigue.
- Los binarios de terceros (glibc, LGPL) sólo se usan en las pruebas como módulo Multiboot2; nunca forman parte de las imágenes de IRON OS.
- **Pendiente:** kernel en la mitad alta en x86-64/AArch64 (hoy usa los 2 MiB bajos / un bloque de 1 GiB sólo de supervisor), W^X del propio kernel y guard pages; señales y sincronización de procesos (H7); cargador dinámico (H7+); RAM por encima de 1792 MiB en x86-32 (highmem o PAE).

**Prueba (superada):** `scripts/test-user.sh`.
- Programas propios en ensamblador en las tres arquitecturas activas (AArch64 entrando en EL1 y en EL2): `write`, `uname`, `brk`, TLS, `exit_group(42)`, y un proceso que lee la dirección 0 y muere con 139 sin tumbar el kernel ni perder memoria.
- El mismo programa C con glibc estática **sin modificar** en x86-64 e i386: `printf` UTF-8, `malloc`, `uname`, TLS y código de salida 7.

### T — Terminal en un PC real ✅
Objetivo: grabar un USB, arrancar un PC de casa y tener la terminal de IRON OS en la pantalla con el teclado.
- **Consola local** (`crates/iron-core/src/pc.rs`, común a los dos kernels x86 y al Guardián):
  - Pantalla VGA de texto: UTF-8 convertido a CP437 (ñ, á, ¿, ¡), caracteres anchos en dos celdas, ANSI básico y cursor por hardware.
  - Teclado PS/2 (y USB vía la emulación legacy de la BIOS) en distribución española, con AltGr y tildes muertas; `keymap es|us` en la terminal.
  - COM1 sólo si existe un UART: sin puerto serie no entra basura.
- **El Guardián lee y escribe el disco por la BIOS** (int 13h desde modo protegido mediante un salto a modo real). Usa siempre el disco desde el que arrancó (USB, SATA, NVMe o IDE en modo legacy), así que nunca toca otro disco por error.
- `sudo scripts/install-usb.sh /dev/sdX` graba `build/iron-disk.img`, el disco completo con Guardián y kernels.
- **Requisito:** arranque Legacy/CSM en la BIOS del PC. UEFI llega en H14.

**Prueba (superada):** `scripts/test-pc-console.py`. QEMU arranca desde un USB emulado (EHCI + usb-storage), sin disco ATA ni puerto serie, en x86-64 y en un Atom N270 de 32 bits. Se teclea por el teclado PS/2 y se lee la memoria de vídeo:
- colores del Guardián;
- `echo hola ñ é!` con tilde muerta y Shift;
- AltGr+2 = @;
- `keymap us`.

### G — Guardián (rescate) 🔄
- **G1. Arranque y rescate (x86).** ✅
  - El MBR carga el Guardián, no el kernel.
  - Un mismo disco (`guardian/build.sh` → `build/iron-disk.img`) arranca x86-64 o x86-32 según la CPU.
  - Consola serie, pantalla VGA y teclado PS/2.
  - Zona protegida en disco con la copia buena de los kernels y el hash de la contraseña (PBKDF2-HMAC-SHA256).
  - Arranque verificado: si el kernel activo está dañado, arranca la copia protegida.
  - Terminal de rescate: `status`, `restore`, `boot`, `passwd`, `reboot`.
  - **Prueba (superada):** `scripts/test-guardian.py`.
    - Se crea la contraseña (sin eco, mínimo 6 caracteres) y arranca x86-64.
    - Con el kernel activo dañado en disco, arranca la copia protegida.
    - Una contraseña errónea se rechaza y `restore` repara el área del sistema.
    - El mismo disco en un Atom N270 arranca x86-32.
- **G2. Zona intocable (VirtIO-blk).** El driver reconoce el formato Guardian validando las tablas `IRONGRD1` y `IRONSYS1`; desde ese momento rechaza escrituras por sector y rangos de bytes que intersecten LBA 2048–34815, también desde root y antes de emitir E/S. La protección cubre escrituras directas, read-modify-write y write-back de la caché. `scripts/test-guardian-protection.py` arranca el kernel desde Guardian con una copia del mismo disco como VirtIO, intenta escribir dentro y cruzando el límite, y comprueba por hash que los 16 MiB no cambian. Prueba QEMU superada. Los futuros drivers ATA/AHCI/NVMe/USB deberán aplicar la misma política.
- **G3. Instantáneas.** Copias del sistema y de los datos que IRON OS no puede borrar; se restauran desde el Guardián. Prueba: se cifra o borra todo y se recupera.
- **G4. Guardián en ARM y desde USB protegido.** Raspberry Pi y Oracle (AArch64); medio con protección física de escritura.
- **Límite conocido:** un disco robado se puede leer; el cifrado llega más adelante.

### Base de H6/H7 — Consola por interrupciones ✅
- El scheduler puede bloquear un hilo hasta un evento (`wait_until` / `wake`), sin despertares perdidos.
- TTY común (`crates/iron-core/src/tty.rs`): los drivers meten la entrada desde su interrupción. La disciplina de línea edita (borrado UTF-8 por columnas, Ctrl-U, Ctrl-C, Ctrl-D) y hace el eco.
- `read(0)` de los procesos bloquea hasta tener una línea.
- Drivers por interrupción: teclado (IRQ 1) y COM1 (IRQ 4) por el PIC en x86-64 y x86-32; UART PL011 por el GIC en AArch64 (el número de interrupción sale del Device Tree).
- **Prueba (superada):**
  - `run lee` en las tres arquitecturas: se edita la línea, el programa recibe `hola ñaa!` y sale con 11.
  - `test-terminal.py` con ráfagas de entrada; destapó y corrigió una carrera del UART de ARM.

### H6 — VFS e initramfs ✅
- ✅ **H6.1 VFS:** árbol en memoria (tmpfs) con las reglas de rutas de Linux (`.`, `..`, enlaces simbólicos, errores iguales).
- ✅ **H6.2 Descriptores y llamadas:** tabla por proceso y `openat`, `read`/`write`, `lseek`, `getdents64`, `stat`, `mkdir`, `unlink`, `rename`, `chdir`, `dup`, `fcntl`… en x86-64, i386 y AArch64. `/dev/null`, `/dev/zero` y consola funcionan; `/dev/random`/`urandom` están creados pero sus lecturas devuelven `ENOSYS` hasta disponer de un CSPRNG.
- ✅ **H6.3 Initramfs:** cpio newc propio (empaquetado en `build.rs` desde `rootfs/`, lector en `initramfs.rs`) dentro de cada kernel. Terminal con `ls [-a] [-l]`, `cat`, `cd` y `pwd`; el prompt muestra el directorio.
- ✅ **H6.4 Programas propios en Rust** en `/bin`:
  0. **Cargador nativo sin el límite de 512 KiB:** el MBR copia el kernel por encima de 1 MiB (`0x100000`), tanto en x86-64 como en x86-32 (el modo Guardian conserva la carga baja con `-D LOAD_LOW=1`).
  1. **`iron-rt` (`crates/iron-rt`):** runtime mínimo propio `#![no_std]` sin libc (`_start`, asignador sobre `brk`, syscalls en x86-64, x86-32 `int 0x80` y AArch64, salida limpia en pánico).
  2. **Binario multiorden `ironbox` (`crates/iron-box`):** `ls`, `cat`, `echo`, `pwd`, `mkdir`, `rmdir`, `rm`, `mv`, `ln`, `touch`, `stat`, `uname`, `true`, `false` en un único binario; `/bin/<orden>` y `/bin/busybox` son enlaces a `/bin/ironbox`.
  3. **Initramfs por arquitectura:** el común (`rootfs/`) concatenado con el `initramfs-arch.cpio` generado para cada arquitectura en `/bin`.
  4. **Ejecutar desde archivos:** `run` y la terminal buscan en `/bin` (o la ruta indicada) pasando `argv` y respetando el directorio de trabajo.
  5. **Pruebas:** tests unitarios en PC (`iron-core` e `iron-box`) y pruebas reales en QEMU en x86-64, x86-32 y AArch64 creando, listando, moviendo y borrando archivos.
  - **Fuera de H6, a H7:** `/proc`, montajes, redirecciones y tuberías, porque necesitan `fork`/`exec` y la IRON Shell.

**Prueba:** binarios propios en Rust (`ironbox`, `/bin/ls`, `/bin/cat`, `/bin/touch`, `/bin/mv`, `/bin/rm`, `busybox ls`, etc.) en las tres arquitecturas. El harness incluye un programa C con glibc estática sin modificar para x86-64 e i386 cuando la libc estática disponible usa una ISA compatible con el target; una libc del host compilada con AVX no es una prueba válida para el baseline de IRON.

### H7 — Procesos completos y terminal 🔄
- ✅ **H7.1 Tuberías y `poll` reales:** `crates/iron-core/src/pipe.rs`, `pipe`/`pipe2`, `ioctl(FIONREAD)`, cierre automático por referencia (EOF/`EPIPE`), lectura/escritura bloqueante y no bloqueante, y `poll`/`ppoll` con espera real sobre tuberías y consola TTY.
- ⏳ **H7.2.1 Procesos privados (`fork`/`execve`/`wait4`):** implementación presente: tabla padre/hijo/zombi (`getppid`, huérfanos y auto-reap), copia de espacios de direcciones, registros completos de usuario, herencia de descriptores, `mprotect`, carga `#!` y espera con `WNOHANG`. El test `iron-check` cubre aislamiento, `fork` + `execve` + tuberías, códigos de salida, reintento de `wait4` tras `EFAULT` y shebang. `WNOHANG` está soportado; estados stopped/continued y `rusage` no están y devuelven `ENOSYS`. Los escenarios x86-64 y x86-32 pasan en este host; falta ejecutar el mismo test en QEMU AArch64 antes de cerrar el paso.
- ⏳ **H7.2.2 Memoria compartida y `vfork` (implementado; falta validar AArch64):** `vfork` comparte temporalmente el espacio de direcciones con una propiedad contada (`Arc`); el padre queda bloqueado hasta que el hijo completa `execve` o sale. Al ejecutar otro ELF, el hijo cambia a su nuevo espacio y la tabla anterior solo se libera cuando el padre deja de usarla. `iron-check` prueba memoria compartida, `execve` y salida directa; pasa en QEMU x86-64 y x86-32. El wrapper de usuario es una syscall en línea sin marco de pila posterior, requisito para que el hijo no pise la pila del padre. `CLONE_VM` aislado, `CLONE_THREAD`, `CLONE_FILES` y flags compartidos no implementados siguen devolviendo `ENOSYS`. AArch64 compila, pero su ejecución QEMU queda pendiente en este host.
- ⏳ **H7.3.1 Grupos y sesiones:** `getpgid`, `getpgrp`, `setpgid`, `getsid` y `setsid` ya están implementados en el kernel común y mapeados en x86-64, i386 y AArch64. Se validan PID, sesión, padre/hijo, cambio de grupo antes de `execve`, y restricciones entre sesiones. `iron-check` pasa los casos de ejecución en QEMU x86-64 y x86-32; falta ejecutar el mismo test en QEMU AArch64.
- ⏳ **H7.3.2 Señales:** `kill`, `tkill`/`tgkill`, `rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`, entrega al volver a usuario y Ctrl-C (`SIGINT`) al grupo en primer plano. Las operaciones de instalación de handlers/máscaras/altstack devuelven `ENOSYS` hasta tener entrega real; no se simulan como éxito.
- ⏳ **H7.4.1 TTY de consola y `termios` básico:** cambio canónico/raw con `TCGETS`, `TCSETS`, `TCSETSW` y `TCSETSF`; `ICANON`, `ECHO`, `ECHOE` e `ISIG`; lectura raw con `VMIN=1`/`VTIME=0`; `O_NONBLOCK` devuelve `EAGAIN` sin dormir cuando no hay datos. `VINTR` genera `SIGINT` y `VQUIT` genera `SIGQUIT` al grupo en primer plano, vaciando la entrada y devolviendo `EINTR` al lector. `iron-check` valida raw real por serie y Ctrl-C con handler; QEMU x86-64/x86-32 pasa. `VMIN`/`VTIME` general, transformaciones adicionales y AArch64 en ejecución siguen pendientes.
- ⏳ **H7.4.2 TTY completa y pseudoterminales (`/dev/ptmx`, `/dev/pts`):** la consola tiene grupo en primer plano y `TIOCGPGRP`/`TIOCSPGRP`, restringidos a grupos vivos de la misma sesión; la shell transfiere el terminal a los procesos de primer plano y lo recupera al terminar. Aún faltan estado independiente por terminal, `VMIN`/`VTIME` general, `/dev/ptmx`/`/dev/pts`, sesiones de terminal y señales de job control.
- ⏳ **H7.5 IRON Shell y cargador dinámico (`PT_INTERP`):** primera `iron-shell` de usuario en Rust, publicada como `/bin/sh` y `/bin/shell`. En QEMU x86-64 ejecuta comandos por `PATH`, `cd`, `export`, tuberías, `<`, `>`, `>>`, `2>`, grupos de procesos, trabajos básicos en segundo plano y `jobs`; las pruebas automáticas cubren comandos, pipe y redirecciones. No hay todavía `fg`/`bg`, scripts de shell ni expansión completa de sintaxis. El cargador `PT_INTERP`/ELF dinámico sigue pendiente.
- ⏳ **H7.6 Sandbox por programa (nivel 2):** permisos declarados (ficheros, red, dispositivos), filtro de syscalls y vista propia de ficheros y procesos (por defecto, nada).

**Prueba:** `iron-check` valida procesos, señales, grupos/sesiones, tuberías y TTY en QEMU x86-64/i386; el harness prueba la shell de usuario x86-64 con tuberías y redirecciones. AArch64 solo compila en este host porque falta `qemu-system-aarch64`. Para cerrar H7 siguen pendientes PTY, job control completo, scripts/`PT_INTERP` y sandbox por programa. El sandbox se valida aparte: un programa no puede leer fuera de los permisos concedidos ni escapar.

### H8 — Almacenamiento 🔄
H8.1: driver PCI VirtIO-blk legacy operativo (256 descriptores DMA), lectura/escritura por sectores, `FLUSH` y E/S por byte con read-modify-write. H8.2: ext2 conservador (bloques de 1/2/4 KiB, grupos, inodos, directorios lineales y bloques directos/indirectos hasta triple indirecto); asigna bloques e inodos, crea directorios/archivos, sobrescribe y amplía archivos, y mantiene bitmaps/contadores. H8.3: caché LRU write-back de 16 páginas de 4 KiB con expulsión dirty y `FLUSH`. H8.4: importación del árbol ext2 a `/mnt` en VFS y sincronización explícita desde VFS a ext2 (`mount-ext2`, `sync-ext2`, `umount-ext2`); el sync recorre directorios anidados y propaga altas/cambios de archivos/directorios, no borrados ni symlinks. `scripts/test-ext2.sh` crea una imagen ext2, escribe un archivo nuevo de 100 KiB (más de 16 páginas de caché), crea `/app/bin/node`, importa a VFS, modifica desde VFS, sincroniza, reinicia y verifica los contenidos; `e2fsck -fn` termina sin errores. `scripts/test-storage.sh` valida persistencia del driver VirtIO. Ambas pruebas pasan en QEMU. Pendiente: montaje VFS en vivo (ahora snapshot + sync), truncado/liberación de bloques, borrado/renombrado, symlinks, particiones/GPT, multigrupo y pruebas concurrentes. ext4, AHCI y NVMe no están implementados.

**Prueba:** escribir, reiniciar y leer los mismos datos.

### H9 — Runtime completo para Node.js ⏳
- 🔄 **Primer bloque H9 — futex privado y eventfd:** `FUTEX_WAIT_PRIVATE`/`FUTEX_WAKE_PRIVATE` con comprobación del valor, timeout relativo y límite de despertares; `eventfd2` con contador de 64 bits, modo semáforo, `EFD_NONBLOCK`, `EFD_CLOEXEC` y readiness para `poll`; `mmap(MAP_PRIVATE)` sobre archivos VFS con lectura paginada, offset, cero al final de fichero y protección W^X. Mapeados en x86-64, i386 y AArch64; `iron-check` valida ambos en QEMU x86-64/i386. No hay todavía `CLONE_VM`/`CLONE_THREAD`, futex compartido, requeue, `WAIT_BITSET`, robust lists ni wake por salida de hilo; `MAP_SHARED` y `PT_INTERP` siguen sin soporte, por tanto esto no permite aún ejecutar pthreads ni el Node dinámico.
- Threads POSIX: `clone` con TLS, `futex`, `set_robust_list`.
- `mmap`/`mprotect` con páginas ejecutables (JIT de V8), `madvise`.
- `epoll`, `eventfd`, `timerfd`, `signalfd`, `getrandom` y relojes de alta resolución.
- ELF dinámico: `ld-linux` y glibc en el initramfs.
- SMP: varias CPUs.

**Prueba:** `node -e "console.log('hola ñ😀')"`; después `npm --version`.

### H10 — Red ⏳
- Driver virtio-net.
- Ethernet, ARP, IPv4, ICMP, UDP y TCP (retransmisión, ventanas, timeouts).
- Cliente DHCP, loopback y API de sockets de Linux (`socket`, `connect`, `bind`, `listen`, `accept4`, `poll`/`epoll`). DNS por `/etc/resolv.conf`, que resuelve la libc.
- IPv6 después.

**Prueba:** `ping`, y un `fetch('https://…')` desde Node (el TLS lo pone OpenSSL dentro de Node).

### H11 — SSH ⏳
- Cliente OpenSSH sin modificar: `ssh usuario@host`.
- Servidor `sshd`: usuarios, `/etc/passwd`, pty y `setuid`.
- Opcional a largo plazo: SSH propio a partir del framing RFC 4253 existente.

**Prueba:** IRON OS → SSH a un Linux, y Linux → SSH a IRON OS.

### H12 — Claude Code ⏳
- Lo que necesita Claude Code: pty en modo raw, `git`, `ripgrep`, `bash`, HTTPS a la API y ficheros grandes.

**Prueba:** sesión de Claude Code en QEMU que lee y edita un archivo y ejecuta un comando.

### H13 — Docker ⏳
- Namespaces: mount, PID, UTS, IPC, red y usuario.
- cgroups v2, overlayfs, `pivot_root`.
- veth, bridge y NAT (netfilter/nftables).
- seccomp-bpf, capabilities, `/proc` y `/sys` completos.
- Runtime de Go: señales, futex y epoll.

**Prueba:** `docker run hello-world` (o podman/crun como paso intermedio).

### H14 — Servidores y VPS reales ⏳
- Cargador UEFI propio para x86-64 y AArch64, sin código de 16 bits.
- ACPI (tablas, apagado, CPUs) y Device Tree en ARM.
- Drivers virtio completos para KVM y la nube; NVMe/AHCI; NICs de servidor (Intel e1000e/igb, Realtek r8169).
- Consola serie del firmware y de la nube.

**Prueba:** IRON OS arrancando en una VPS AArch64 de Oracle Cloud y en un servidor x86-64 físico, accesible por SSH.

### H15 — Raspberry Pi 4 y 5 ⏳
- Arranque con el firmware de cada modelo, UART, GIC, timer, SD/eMMC, PCIe, Ethernet y Wi-Fi propios de cada Pi.

**Prueba:** arranque y SSH en una Pi 4 y una Pi 5 físicas.

### H16 — Uso doméstico / escritorio ⏳
- Consola gráfica con fuente propia (UTF-8 completo en pantalla), teclado PS/2 y USB (xHCI), ratón y audio. Más adelante, entorno gráfico.

**Prueba:** uso interactivo con pantalla y teclado en un PC físico.

## Dependencias entre hitos

```text
H1 ─┐
H2 → H3 → H4 → H5 → T → G1 → H6 → H7 → H9 ─┐
                                  │           ├→ H12 (Claude Code) → H11 (SSH)
                                  ├→ H8 → G2  │
                                  │      └→ G3│
                                  └→ H10 ─────┘
                                         H9 + H10 → H13
H14 (servidores/VPS) en paralelo a partir de H8; H15 (Pi) después de H14; H16 (escritorio) al final
```

## Principios que no cambian
- No declarar nada hecho sin test en QEMU (y en hardware cuando aplique).
- No inventar criptografía; seguir estándares y vectores de prueba.
- Sin código de terceros en el kernel.
