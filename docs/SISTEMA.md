# IRON OS: qué es, cómo está hecho y su filosofía

## 1. Qué es
IRON OS es un **sistema operativo escrito desde cero en Rust**. No es una distribución de Linux ni un Linux modificado: el kernel (IRON Core), el bootloader y el rescate (IRON Guardian) están escritos en este repositorio.

Pero **habla el idioma de Linux**. Los programas de Linux piden cosas al sistema mediante llamadas al sistema (*syscalls*), e IRON OS las entiende, así que un programa compilado para Linux funciona sin cambios. Ya funciona con programas sencillos: un programa C con glibc estática imprime, reserva memoria y termina bien. Ese es el camino hacia los objetivos grandes: **SSH, Node.js, Claude Code y Docker**.

Está pensado primero para **servidores y desarrollo**, después para Raspberry Pi y al final para escritorio.

## 2. Filosofía
1. **Todo es propio.**
   - Dentro del sistema no hay código de terceros; sólo el propio lenguaje Rust (`core`/`alloc`).
   - GRUB y glibc únicamente se usan en las pruebas y nunca van dentro.
2. **Compatible con Linux por fuera, propio por dentro.** No se copia Linux: se imita su contrato con los programas para aprovechar el software que ya existe.
3. **Seguridad por capas.** Cuatro niveles:
   - **Programas de usuario:** no tocan nada fuera de lo suyo.
   - **Sandbox por programa:** sólo los permisos que pide (H7).
   - **Kernel/root:** el dueño tiene control total.
   - **IRON Guardian:** el rescate intocable.
4. **Eficaz y ligero.**
   - El kernel sólo lleva lo necesario.
   - Un programa que falla muere solo.
   - La CPU duerme cuando no hay trabajo: el teclado y el puerto serie la despiertan por interrupción.
5. **Del PC del año 2000 al servidor actual.** x86 de 32 bits (desde Pentium 4, con SSE2), x86-64 y ARM de 64 bits avanzan a la vez.
6. **Nada se da por bueno sin prueba.** Cada pieza tiene tests automáticos que arrancan el sistema de verdad en máquinas virtuales. Un hito no se cierra hasta que pasa en las tres arquitecturas.

## 3. Cómo arranca un PC con IRON OS

```
Encender → BIOS
  → MBR (512 bytes, propio): carga IRON Guardian del disco o USB
  → IRON Guardian:
       · comprueba con SHA-256 que el kernel no está dañado
       · 3 segundos para pulsar G → rescate con contraseña
       · elige kernel: 64 bits si la CPU puede, si no 32 bits
  → IRON Core: memoria, interrupciones, tareas, consola...
  → IRON Shell
```

- **En ARM**, el firmware carga directamente el kernel y le pasa un **Device Tree**: un mapa del hardware con la memoria, los puertos y las interrupciones.
- **GRUB es opcional:** el kernel es compatible con él (Multiboot2), pero no lo necesita.

## 4. Organización del código

| Carpeta | Qué hay |
|---|---|
| `crates/iron-core/` | **IRON Core común** (la mayor parte de la lógica), igual para todas las arquitecturas: memoria, planificador, procesos, llamadas de Linux, consola, texto y criptografía |
| `crates/iron-rt/` | **Runtime mínimo propio** `#![no_std]` para programas de usuario en Rust (arranque, `brk`, syscalls por arquitectura y salida en pánico) |
| `crates/iron-box/` | **Utilidades multiorden `ironbox`** en `/bin` (`ls`, `cat`, `echo`, `mkdir`, `rm`, `mv`, `ln`, `touch`, `stat`, `uname`…) |
| `src/` + `boot/` | Capa de **x86-64**: arranque, interrupciones, paginación y modo usuario |
| `platforms/x86_32/` | Capa de **x86 de 32 bits** |
| `platforms/aarch64/` | Capa de **ARM de 64 bits** |
| `platforms/armv7/` | ARM de 32 bits, **congelado** (sólo arranca) |
| `guardian/` | **IRON Guardian**: rescate, disco y lanzador |
| `user/` | Programas de prueba que corren como procesos de usuario |
| `scripts/` | Construcción, tests y grabación en USB |
| `docs/` | Esta explicación, el plan y la marca |

La idea clave es que **cada arquitectura sólo aporta lo que es distinto en su hardware**: cómo se activan las interrupciones, cómo son las tablas de páginas, etc. El resto se escribe una vez en IRON Core y sirve para las tres. Es **un único kernel** compilado para cada tipo de CPU.

## 5. Las piezas de IRON Core

- **Memoria.**
  - Lee qué RAM hay, la reparte en páginas de 4 KiB y lleva la cuenta de cuáles están libres.
  - Cada programa tiene su propio **espacio de direcciones**: no puede ver la memoria de otros ni la del kernel.
  - El kernel tiene su propio heap.
- **Interrupciones y tiempo.**
  - Un reloj interrumpe 100 veces por segundo para repartir la CPU y medir el tiempo.
  - Los fallos se diagnostican; si el fallo es de un programa, muere sólo ese programa.
- **Planificador.**
  - Turnos de 10 ms entre tareas.
  - Una tarea puede dormir un tiempo, o esperar a un evento (una tecla) sin gastar CPU.
- **Procesos y compatibilidad Linux.**
  - Carga programas ELF y les prepara argumentos y entorno como Linux.
  - Atiende sus llamadas al sistema.
- **Consola (TTY).**
  - Puerto serie, pantalla de texto y teclado español (ñ, tildes, AltGr), todo por interrupciones.
  - Edita la línea que escribes y la entrega completa a los programas.
- **Texto.** UTF-8 y UTF-16 completos.
- **Criptografía propia.** SHA-256, HMAC y PBKDF2, comprobados con los vectores oficiales.
- **IRON Guardian.**
  - Zona protegida del disco con la copia buena del kernel y la contraseña guardada como hash.
  - Si el kernel se daña, arranca la copia buena; `restore` lo repara.

## 6. Calidad
- **Tests unitarios** de la lógica común, en el PC de desarrollo.
- **Pruebas de arranque real en QEMU.** Cubren:
  - Las tres arquitecturas y distintas CPUs, incluido un Atom de 32 bits.
  - De 64 MiB a 6 GiB de RAM.
  - Arranque por USB sin puerto serie.
  - Fallos provocados.
  - Programas Linux.
  - IRON Guardian con un kernel dañado a propósito.
- **Integración continua:** GitHub Actions ejecuta la suite completa en cada cambio.

## 7. Límites actuales
- Una sola CPU.
- Sólo arranque BIOS/Legacy (UEFI en H14).
- En 32 bits usa como máximo 1792 MiB de RAM.
- Sin ficheros persistentes, disco ni red.
- El generador de aleatorios aún no es criptográfico.

La hoja de ruta completa está en [`PLAN.md`](PLAN.md).
