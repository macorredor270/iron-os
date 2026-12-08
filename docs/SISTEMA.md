# IRON OS: qué es, cómo está hecho y su filosofía

## 1. Qué es

IRON OS es un **sistema operativo escrito desde cero en Rust**. No es una distribución de Linux ni un Linux modificado: el kernel (IRON Core), los cargadores y el entorno de recuperación (IRON Guardian) están en este repositorio.

IRON OS implementa partes del ABI de Linux. Ya ejecuta ELF estáticos de usuario, llamadas de archivos y procesos como `fork`, `vfork`, `execve` y `wait4`; también gestiona grupos y sesiones con `setpgid`, `getpgid`, `getpgrp`, `getsid` y `setsid`. Esto no significa que ejecute cualquier binario Linux: faltan señales avanzadas, hilos POSIX, ELF dinámico completo, el montaje vivo del sistema de archivos y sockets de servidor.

El objetivo prioritario son servidores y entornos de desarrollo. Después llegarán Raspberry Pi y escritorio, cuando exista soporte real de firmware y dispositivos para cada modelo.

## 2. Filosofía

1. **Todo el código del sistema es propio.** Dentro del kernel y del entorno de recuperación no se integra código de terceros; Rust aporta `core`/`alloc`. GRUB y glibc se usan como cargador o binarios de prueba, no dentro de las imágenes finales.
2. **Compatible con Linux por fuera, propio por dentro.** Se implementa el contrato ABI (syscalls, ELF y semánticas) sin copiar el código de Linux.
3. **Aislamiento por etapas.**
   - Los procesos de usuario se ejecutan sin privilegios y con espacios de direcciones separados.
   - El sandbox por programa (H7.6) aplica políticas declarativas de ficheros, red, dispositivos, `spawn`, `exec` y señales; las señales siguen siendo parciales.
   - El kernel es privilegiado.
   - IRON Guardian es un entorno de recuperación separado del sistema normal; no es un quinto nivel de privilegio de CPU. La protección de su zona de disco frente al kernel está implementada y probada en QEMU (G2).
4. **Eficaz y ligero.** La CPU duerme cuando no hay trabajo. Un fallo de usuario termina el proceso afectado, no debería derribar el kernel.
5. **Del PC x86 con SSE2 al servidor ARM de 64 bits.** x86-64, x86-32 y AArch64 son los targets activos. ARMv7 está congelado en su etapa de arranque.
6. **Nada se da por hecho sin prueba.** Un paso se cierra con pruebas en QEMU para las arquitecturas activas; compilar un target no equivale a demostrar que arranca.

## 3. Cómo arranca

El camino depende del target y de la imagen que se construya.

### x86 con el cargador BIOS nativo

```text
BIOS Legacy
  → MBR propio en 0x7C00
  → EDD/LBA + mapa BIOS E820
  → kernel cargado en 0x100000
  → entrada protegida de 32 bits
  → transición a long mode (x86-64) o kernel protegido (x86-32)
  → IRON Core
```

Este camino se construye con `tools/build.sh` y las variantes de arquitectura. No pasa por Guardian.

### x86 con el disco completo de Guardian

```text
BIOS Legacy
  → MBR propio
  → IRON Guardian
       · verifica SHA-256 del kernel activo frente a la tabla del disco
       · arranca la copia protegida si la activa falta o está dañada
       · tecla G: rescate con contraseña
  → IRON Core x86-64 o x86-32
```

Guardian también permite `restore`. Los hashes detectan cambios respecto a la tabla almacenada, pero no son firmas: el disco completo y sus tablas no tienen todavía una raíz de confianza autenticada. Desde G2, el despachador de bloques rechaza las escrituras del kernel en la zona de Guardian, también desde root, para los tres drivers (VirtIO, AHCI y NVMe).

### ARM

En AArch64 y ARMv7, el firmware o el cargador de QEMU `virt` entrega el control directamente al kernel y, cuando corresponde, un Device Tree con el mapa del hardware. No usan el MBR x86 ni el diseño de disco de Guardian. Los modelos Raspberry Pi no están soportados todavía.

GRUB/Multiboot2 es una ruta de compatibilidad y pruebas para x86; no es requisito del arranque nativo.

## 4. Organización del código

| Carpeta | Qué hay |
|---|---|
| `kernel/` | Lógica común: memoria, scheduler, procesos, ABI de Linux, VFS, pipes, TTY, texto y criptografía |
| `userland/iron-rt/` | Runtime mínimo `#![no_std]` para programas Rust de usuario |
| `userland/iron-box/` | IRON Shell y utilidades multiorden `ironbox` instaladas en `/bin` |
| `platforms/x86_64/` | Kernel x86-64, cargador BIOS (`boot/`), configuración de GRUB y capa de máquina |
| `platforms/x86_32/` | Kernel x86 de 32 bits |
| `platforms/aarch64/` | Kernel ARM de 64 bits |
| `platforms/armv7/` | ARM de 32 bits congelado: sólo bring-up |
| `guardian/` | Entorno de rescate, comprobación y restauración de kernels |
| `userland/asm-tests/` | Programas de prueba en ensamblador que corren como procesos de usuario |
| `userland/rootfs/` | Archivos comunes del initramfs |
| `tools/` | Construcción, pruebas, creación de disco e instalación USB |
| `apps/iron-browser/` | IRON Browser: motor, JavaScript y escritorio |
| `docs/` | Plan, arquitectura, seguridad, marca y normas para contribuir |

Cada arquitectura aporta las piezas específicas de su hardware: tablas de páginas, excepciones, interrupciones, timer, cambio de contexto y entrada al kernel. El resto vive en `iron-core`.

## 5. Las piezas de IRON Core

- **Memoria y procesos.** Cada proceso tiene su propio espacio de direcciones. El ELF loader prepara la pila inicial, `argv`, `envp` y `auxv`. `fork` copia las páginas de usuario; `execve` reemplaza la imagen; `wait4` recoge procesos terminados. Los punteros de usuario se validan en los límites de syscall.
- **Límites de proceso.** Los procesos pueden heredar descriptores y directorio actual. Se conservan estados zombie hasta `wait4`, que devuelve `rusage` con CPU de usuario y sistema. `vfork` comparte temporalmente la memoria y bloquea al padre hasta `execve` o salida. Hay futex privado, `eventfd2`, `epoll`, grupos/sesiones y job control (`Ctrl-Z`, `bg`/`fg`, `Ctrl-C`); `CLONE_CHILD_CLEARTID` ya funciona; `CLONE_VM` por sí solo, `CLONE_THREAD`, futex compartido y robust-futex registration siguen pendientes.
- **Page protections.** `mmap` acepta mapas anónimos privados y mapas privados de archivos regulares del VFS (`MAP_PRIVATE`), copiando el contenido a páginas privadas. `PROT_READ` se combina opcionalmente con `PROT_WRITE` o `PROT_EXEC`, nunca ambos (W^X). `MAP_SHARED`, `PROT_NONE` y permisos solo-escritura/solo-ejecución devuelven `ENOSYS`. `munmap` valida overflow, alineación y longitud no nula; `mprotect` aplica solo permisos representables y `madvise` solo consejos no mutantes. La protección NX depende de la arquitectura; x86-32 no tiene NX en su modo de paginación.
- **Interrupciones y tiempo.** APIC en x86 y GICv2/timer genérico en AArch64; tick de 100 Hz. La planificación actual utiliza una CPU. En ARM, los núcleos secundarios se aparcan.
- **Planificador.** Round-robin preventivo, quantum de 10 ms, `sleep_ms`, `yield_now` y esperas por eventos que no consumen CPU.
- **VFS y descriptores.** Árbol en memoria con reglas de rutas Linux, initramfs CPIO, descriptores por proceso, enlaces y dispositivos básicos. Sobre el disco (VirtIO-blk, AHCI o NVMe, elegido por `block.rs`) hay caché write-back y un montaje vivo de ext2/ext4: al montar se importa `/mnt` y un hilo persiste cada 200 ms solo las rutas que cambiaron (altas, borrados, renombrados, truncados y symlinks), con `FLUSH` por pasada y un journal de redo de una ranura (`.iron-journal`) que se reproduce al montar tras un corte; `sync-ext2` fuerza una pasada completa. ext4 se monta con `extent` (árbol de extents, con crecimiento de hoja), `flex_bg`, `64bit`, `metadata_csum`/`metadata_csum_seed`, `dir_index`, `uninit_bg`, `orphan_file` y `has_journal`; los checksums CRC-32C cubren superbloque, descriptores de grupo, inodos, bitmaps, bloques de extent y de directorio, el htree se linealiza al primer cambio y el journal jbd2 se reproduce al montar. Quedan fuera el journal externo, `bigalloc`, `inline_data`, `encrypt`, `casefold`, `verity` y los volúmenes de más de 2^32 bloques. El volumen puede estar en el disco entero o en una partición MBR/GPT.
- **Pipes y TTY.** `pipe`/`pipe2`, lectura y escritura bloqueantes/no bloqueantes, EOF/EPIPE y `poll`/`ppoll` con espera. La consola y los PTY Unix98 (`/dev/ptmx`, `/dev/pts/N`) tienen `termios` canónico/raw, `ECHO`/`ECHOE`, `ISIG`, las cuatro combinaciones `VMIN`/`VTIME`, terminal de control y grupos foreground. El job control (`Ctrl-Z`, `bg`/`fg`, `Ctrl-C`) está probado en las tres arquitecturas; faltan opciones menores de la disciplina de línea.
- **Texto y criptografía.** UTF-8/UTF-16, SHA-256, HMAC y PBKDF2 con vectores conocidos. ChaCha20 sembrado desde virtio-rng respalda `getrandom` seguro, `/dev/random` y `/dev/urandom`; sin semilla devuelven `ENOSYS` en lugar de bytes predecibles. `GRND_INSECURE` usa el xorshift por proceso, apto solo para usos no criptográficos.
- **IRON Guardian.** Mantiene copias conocidas de kernels en una zona del disco, compara SHA-256, y ofrece recuperación con contraseña PBKDF2-HMAC-SHA256. La contraseña y los hashes no convierten el disco en un arranque autenticado: faltan firmas, Secure Boot y protección de la zona frente al sistema en ejecución.

## 6. Calidad y pruebas

- Tests unitarios de la lógica común y de utilidades Rust.
- Tests de arranque, terminal y procesos en QEMU para los targets que dispongan de emulador instalado.
- El repositorio incluye casos x86-64, x86-32, AArch64 y ARMv7. La suite ARM necesita `qemu-system-aarch64`/`qemu-system-arm`; no todos los hosts de desarrollo tienen esos emuladores.
- GitHub Actions ejecuta la suite definida por el repositorio. Una prueba omitida por falta de una herramienta no equivale a un resultado satisfactorio.

## 7. Límites actuales

- Una sola CPU activa; SMP pendiente.
- Sólo arranque BIOS/Legacy en x86; UEFI previsto en H14.
- En x86-32 se usan como máximo 1792 MiB de RAM.
- VFS en RAM e initramfs, con ext2/ext4 montados en vivo sobre VirtIO, AHCI o NVMe, escritura incremental, journal de redo, particiones MBR/GPT, volúmenes multigrupo y extents de ext4; ext4 incluye `64bit`, `metadata_csum`, `dir_index`, `uninit_bg` y replay jbd2; quedan fuera el journal externo y `bigalloc`/`inline_data`/`encrypt`.
- Red local (VirtIO-net con interrupciones PCI/GIC y sondeo de respaldo, IPv4, UDP, TCP cliente y servidor, DHCP, DNS, `bind`/`listen`/`accept4`, `sendmsg`/`recvmsg`, `poll`/`epoll`, loopback 127.0.0.1 e IPv6 loopback `::1`, con el servidor probado en las tres arquitecturas; IPv6 global con NDP/SLAAC en el kernel, pendiente de probar con un router real); faltan DNS AAAA, fragmentos IPv6, SSH y servicios de red.
- Señales avanzadas (`SA_SIGINFO`, altstack, señales por hilo) y cargador ELF dinámico completo (relocations, TLS, `DT_NEEDED`) pendientes; la transferencia inicial `PT_INTERP` sí existe. PTY, shell propia, job control y sandbox por programa ya funcionan.
- Sin usuarios/grupos reales: las syscalls de UID/GID devuelven 0.
- CSPRNG ChaCha20 solo cuando virtio-rng aporta semilla; sin cadena de arranque autenticada.
- Sin soporte validado de Raspberry Pi ni de servidores físicos.

IRON OS es experimental y no debe usarse en producción.

La hoja de ruta completa está en [`PLAN.md`](PLAN.md).
