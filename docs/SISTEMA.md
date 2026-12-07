# IRON OS: qué es, cómo está hecho y su filosofía

## 1. Qué es

IRON OS es un **sistema operativo escrito desde cero en Rust**. No es una distribución de Linux ni un Linux modificado: el kernel (IRON Core), los cargadores y el entorno de recuperación (IRON Guardian) están en este repositorio.

IRON OS implementa partes del ABI de Linux. Ya ejecuta ELF estáticos de usuario, llamadas de archivos y procesos como `fork`, `vfork`, `execve` y `wait4`; también gestiona grupos y sesiones con `setpgid`, `getpgid`, `getpgrp`, `getsid` y `setsid`. Esto no significa que ejecute cualquier binario Linux: faltan señales completas, memoria compartida entre hilos, ELF dinámico, almacenamiento persistente y red.

El objetivo prioritario son servidores y entornos de desarrollo. Después llegarán Raspberry Pi y escritorio, cuando exista soporte real de firmware y dispositivos para cada modelo.

## 2. Filosofía

1. **Todo el código del sistema es propio.** Dentro del kernel y del entorno de recuperación no se integra código de terceros; Rust aporta `core`/`alloc`. GRUB y glibc se usan como cargador o binarios de prueba, no dentro de las imágenes finales.
2. **Compatible con Linux por fuera, propio por dentro.** Se implementa el contrato ABI (syscalls, ELF y semánticas) sin copiar el código de Linux.
3. **Aislamiento por etapas.**
   - Los procesos de usuario se ejecutan sin privilegios y con espacios de direcciones separados.
   - El sandbox por programa, las señales y el control de permisos todavía están en desarrollo.
   - El kernel es privilegiado.
   - IRON Guardian es un entorno de recuperación separado del sistema normal; no es un quinto nivel de privilegio de CPU. La protección de su zona de disco frente al kernel está pendiente de H8/G2.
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

Este camino se construye con `scripts/build.sh` y las variantes de arquitectura. No pasa por Guardian.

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

Guardian también permite `restore`. Los hashes detectan cambios respecto a la tabla almacenada, pero no son firmas: el disco completo y sus tablas no tienen todavía una raíz de confianza autenticada. La zona de Guardian aún no está protegida frente a escrituras del propio kernel; eso depende de H8/G2.

### ARM

En AArch64 y ARMv7, el firmware o el cargador de QEMU `virt` entrega el control directamente al kernel y, cuando corresponde, un Device Tree con el mapa del hardware. No usan el MBR x86 ni el diseño de disco de Guardian. Los modelos Raspberry Pi no están soportados todavía.

GRUB/Multiboot2 es una ruta de compatibilidad y pruebas para x86; no es requisito del arranque nativo.

## 4. Organización del código

| Carpeta | Qué hay |
|---|---|
| `crates/iron-core/` | Lógica común: memoria, scheduler, procesos, ABI de Linux, VFS, pipes, TTY, texto y criptografía |
| `crates/iron-rt/` | Runtime mínimo `#![no_std]` para programas Rust de usuario |
| `crates/iron-box/` | Utilidades multiorden `ironbox` instaladas en `/bin` |
| `src/` + `boot/` | Kernel x86-64, cargador BIOS y capa de máquina |
| `platforms/x86_32/` | Kernel x86 de 32 bits |
| `platforms/aarch64/` | Kernel ARM de 64 bits |
| `platforms/armv7/` | ARM de 32 bits congelado: sólo bring-up |
| `guardian/` | Entorno de rescate, comprobación y restauración de kernels |
| `user/` | Programas de prueba que corren como procesos de usuario |
| `rootfs/` | Archivos comunes del initramfs |
| `scripts/` | Construcción, pruebas, creación de disco e instalación USB |
| `docs/` | Plan, arquitectura, seguridad y marca |

Cada arquitectura aporta las piezas específicas de su hardware: tablas de páginas, excepciones, interrupciones, timer, cambio de contexto y entrada al kernel. El resto vive en `iron-core`.

## 5. Las piezas de IRON Core

- **Memoria y procesos.** Cada proceso tiene su propio espacio de direcciones. El ELF loader prepara la pila inicial, `argv`, `envp` y `auxv`. `fork` copia las páginas de usuario; `execve` reemplaza la imagen; `wait4` recoge procesos terminados. Los punteros de usuario se validan en los límites de syscall.
- **Límites de proceso.** Los procesos pueden heredar descriptores y directorio actual. Se conservan estados zombie hasta `wait4`. `vfork` comparte temporalmente la memoria y bloquea al padre hasta `execve` o salida; `CLONE_VM` por sí solo, `CLONE_THREAD`, `CLONE_CHILD_CLEARTID`, futexes y robust-futex registration no están implementados. Los grupos/sesiones tienen syscalls básicas, pero no hay job control ni señales completas.
- **Page protections.** La API actual solo acepta `mmap` anónimo privado (`MAP_PRIVATE|MAP_ANONYMOUS`) con `PROT_READ` combinado opcionalmente con `PROT_WRITE` o `PROT_EXEC`; nunca permite simultáneamente escritura y ejecución (W^X). `MAP_SHARED`, mapeos de archivo, `PROT_NONE` y permisos solo-escritura/solo-ejecución devuelven `ENOSYS`: no se simulan como memoria privada o más permisiva. `munmap` valida overflow, alineación y longitud no nula; `mprotect` aplica solo permisos representables. `madvise` valida que el rango esté mapeado y solo ignora consejos no mutantes (`NORMAL`, `RANDOM`, `SEQUENTIAL`, `WILLNEED`); otros consejos conocidos devuelven `ENOSYS`. La protección NX depende de la arquitectura; x86-32 no tiene NX en su modo de paginación.
- **Interrupciones y tiempo.** APIC en x86 y GICv2/timer genérico en AArch64; tick de 100 Hz. La planificación actual utiliza una CPU. En ARM, los núcleos secundarios se aparcan.
- **Planificador.** Round-robin preventivo, quantum de 10 ms, `sleep_ms`, `yield_now` y esperas por eventos que no consumen CPU.
- **VFS y descriptores.** Árbol en memoria con reglas de rutas Linux, initramfs CPIO, descriptores por proceso, enlaces y dispositivos básicos. La información se pierde al reiniciar: H8 añadirá almacenamiento persistente.
- **Pipes y TTY.** `pipe`/`pipe2`, lectura y escritura bloqueantes/no bloqueantes, EOF/EPIPE y `poll`/`ppoll` con espera. La consola tiene editor canónico UTF-8 y `termios` básico para cambiar entre canónico y raw (`VMIN=1`, `VTIME=0`); `ECHO`/`ECHOE` son configurables. El estado es global para una sola consola. No hay `ISIG`, temporizadores, ptys ni control de trabajos.
- **Texto y criptografía.** UTF-8/UTF-16, SHA-256, HMAC y PBKDF2 con vectores conocidos. No hay CSPRNG: `getrandom` devuelve `ENOSYS` salvo petición explícita `GRND_INSECURE`, que usa xorshift64*. `/dev/random` y `/dev/urandom` existen pero sus lecturas también devuelven `ENOSYS` hasta disponer de entropía criptográfica.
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
- VFS en RAM e initramfs: sin filesystem persistente ni drivers de disco del sistema.
- Sin red, sockets, SSH ni servicios de red.
- Sin señales completas, ptys, shell propia, ELF dinámico o sandbox por programa. El modo raw disponible es solo el subconjunto de consola con `VMIN=1` y `VTIME=0`.
- Sin usuarios/grupos reales: las syscalls de UID/GID devuelven 0.
- Sin CSPRNG en el kernel ni cadena de arranque autenticada.
- Sin soporte validado de Raspberry Pi ni de servidores físicos.

IRON OS es experimental y no debe usarse en producción.

La hoja de ruta completa está en [`PLAN.md`](PLAN.md).
