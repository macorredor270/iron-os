# IRON64 — arquitectura, estado real y hoja de ruta

IRON64 es un proyecto de sistema operativo propio, escrito principalmente en Rust `no_std` y ensamblador, con una arquitectura de núcleo compartido y código de entrada/controladores específico por plataforma. El objetivo es construir un sistema operativo de texto, modular, multiplataforma y con una implementación propia de sus subsistemas: arranque, memoria, interrupciones, almacenamiento, red, herramientas de usuario y shell.

**Estado actual: prototipo de kernel y arranque. No es todavía un sistema operativo completo, no tiene aislamiento entre procesos, no monta discos, no tiene red funcional y no debe usarse como sistema seguro ni como sistema de producción.** Este documento distingue lo implementado, lo compilado, lo probado en emulación y lo que sigue siendo diseño o trabajo pendiente.

## 1. Objetivos del proyecto

### 1.1 Objetivos funcionales

- Kernel sin dependencias de runtime de terceros.
- Interfaz de terminal primero; no se está desarrollando una interfaz gráfica en esta fase.
- Bootloader propio para BIOS legacy, con compatibilidad de arranque mediante GRUB/Multiboot2.
- Núcleo común reutilizable y adaptadores por arquitectura.
- Arquitecturas objetivo actuales:
  - x86-64.
  - x86 de 32 bits con requisito SSE2.
  - ARMv7 / AArch32.
  - AArch64.
- Raspberry Pi 4 y Raspberry Pi 5 como plataformas de hardware ARM prioritarias, con soporte específico para cada generación y revisión.
- Implementación propia de los subsistemas de memoria, interrupciones, almacenamiento, red, shell y utilidades de usuario.
- Red cableada y Wi-Fi reales, incluyendo DHCP, DNS, IPv4, TCP y una herramienta propia equivalente a `curl`.
- SSH interoperable con el protocolo estándar, implementado dentro del proyecto.

### 1.2 Principios técnicos

1. **Código propio no significa inventar estándares.** Los protocolos de red y criptografía deben seguir estándares publicados y superar vectores de prueba interoperables. No se deben diseñar algoritmos criptográficos caseros.
2. **No declarar compatibilidad por compilar.** Un target que genera un ELF no está probado hasta arrancar y superar pruebas en un emulador o dispositivo concreto.
3. **Separar mecanismos de política.** El núcleo compartido define contratos y estructuras comunes; cada arquitectura implementa el acceso a registros, tablas de páginas, interrupciones y controladores específicos.
4. **No habilitar interrupciones antes de tener handlers válidos.** La configuración actual mantiene las interrupciones deshabilitadas en x86.
5. **No liberar memoria por defecto.** Sólo se pueden asignar páginas que procedan de regiones de RAM utilizables verificadas y que no estén ocupadas por kernel, firmware, boot info, tablas, bitmap, MMIO u otras reservas.
6. **Pruebas reproducibles.** Cada subsistema debe tener tests unitarios, tests de integración en QEMU y, cuando corresponda, pruebas en hardware físico.
7. **No añadir dependencias de runtime externas.** Las herramientas de compilación/emulación (Rust, LLVM, NASM, GRUB, xorriso, QEMU) son herramientas del entorno de desarrollo, no componentes originales del sistema. La política de dependencias deberá revisarse para cada nuevo componente.

## 2. Arquitectura del repositorio

```text
IRON64/
├── .cargo/config.toml
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── build.rs
├── linker.ld
├── boot/
│   ├── mbr.asm
│   └── entry.asm
├── src/
│   ├── main.rs
│   └── serial.rs
├── crates/
│   └── kernel-core/
│       └── src/
│           ├── lib.rs
│           ├── memory.rs
│           ├── frame_allocator.rs
│           ├── runtime.rs
│           ├── terminal.rs
│           ├── text/          (UTF-8, UTF-16, ancho de columna)
│           ├── crypto/
│           │   ├── mod.rs
│           │   └── sha256.rs
│           └── ssh/
│               └── mod.rs
├── platforms/
│   ├── x86_32/
│   ├── armv7/
│   └── aarch64/
├── grub/grub.cfg
├── scripts/
│   ├── build.sh
│   ├── build-all.sh
│   ├── run-qemu.sh
│   ├── test-native-boot.sh
│   ├── test-grub-boot.sh
│   ├── test-terminal.py
│   ├── test-all.sh
│   └── install-usb.sh
└── docs/
    ├── BOOT-PROTOCOL.md
    ├── THREAT-MODEL.md
    ├── architecture/
    └── platforms/
```

### 2.1 Kernel compartido: `crates/kernel-core`

Es una biblioteca `no_std` local, enlazada por las imágenes de las arquitecturas existentes. Actualmente contiene:

- `lib.rs`: exports de módulos y contrato `Console`.
- `terminal.rs`: intérprete de comandos común con editor de línea UTF-8 (sólo guarda caracteres completos y válidos, borra por carácter según su ancho, ignora secuencias de escape, Ctrl-C/Ctrl-U).
- `text/`: UTF-8 estricto (rechaza sobrelargos, surrogates, > U+10FFFF y truncados), decodificador incremental byte a byte, UTF-16 LE/BE con surrogates y BOM, conversión UTF-8 ↔ UTF-16 sin heap y ancho de columna (combinantes 0, CJK/emoji 2).
- `memory.rs`: tipos comunes `MemoryKind`, `MemoryRegion` y `MemoryMap`, con comprobaciones de longitud, overflow, regiones utilizables y búsqueda de regiones.
- `frame_allocator.rs`: primera implementación genérica de asignador de frames físicos de 4 KiB mediante bitmaps proporcionados por el llamador. Se ha empezado a probar en host; todavía no está conectado al arranque del kernel ni gestiona la memoria física real de ninguna plataforma.
- `runtime.rs`: implementaciones freestanding de `memset`, `memcpy`, `memmove` y `memcmp`, necesarias para satisfacer símbolos que pueden generar los compiladores en targets bare-metal.
- `crypto/sha256.rs`: SHA-256 siguiendo FIPS 180-4, con tests de respuestas conocidas para los mensajes vacíos y `abc`.
- `ssh/mod.rs`: parser/encoder limitado del framing de paquetes SSH de RFC 4253. No es una implementación completa de SSH.

La biblioteca compartida no contiene aún scheduler, heap, VFS, sistema de archivos, red, controladores de hardware genéricos ni aislamiento de procesos.

### 2.2 Código específico de arquitectura

- `src/` es el kernel x86-64 principal.
- `platforms/x86_32/` contiene el kernel x86 de 32 bits, su trampolín BIOS y sus tests de arranque.
- `platforms/aarch64/` contiene la entrada AArch64 y el acceso inicial a PL011.
- `platforms/armv7/` contiene la entrada ARMv7 y el acceso inicial a PL011.

La abstracción `Console` permite reutilizar la shell, pero no convierte automáticamente los controladores UART ni el resto del hardware en código portable.

## 3. Arranque actual

### 3.1 x86-64: bootloader BIOS propio

`boot/mbr.asm` implementa un sector de arranque BIOS de 512 bytes:

- Comprueba soporte BIOS EDD/LBA.
- Lee el payload del kernel desde sectores posteriores mediante INT 13h.
- Carga el kernel en memoria baja y transfiere el control a la rutina de entrada.
- El sector incluye la firma de arranque `0x55AA`.
- La lectura actual usa LBA; no se implementa una ruta CHS de compatibilidad.

El cargador nativo no proporciona todavía un mapa de memoria de firmware al kernel. Por ello, el kernel no debe tratar la RAM detectada por su cuenta como libre.

### 3.2 x86-64: transición a long mode

`boot/entry.asm` implementa:

- Entrada desde el bootloader nativo BIOS.
- Header y entrada Multiboot2 para GRUB.
- GDT inicial.
- Transición desde el modo de arranque de 16 bits usado por BIOS al modo protegido y después a long mode de 64 bits. Esto es un detalle de transición del firmware, no un target de kernel x86 de 16 bits.
- Activación de PAE, EFER.LME y paginación.
- Tablas iniciales con mapeo identity de los primeros 4 GiB mediante páginas de 2 MiB.
- Limpieza de BSS y llamada a `kernel_main` en Rust.

**Limitación crítica:** el mapeo inicial es un bootstrap permisivo. No proporciona todavía aislamiento por proceso ni permisos estrictos W^X, guard pages, KASLR ni un mapa virtual final seguro.

### 3.3 Compatibilidad GRUB

`grub/grub.cfg` inicia el ELF x86-64 mediante Multiboot2. El kernel reconoce el magic de Multiboot2 y recorre tags con comprobaciones básicas de tamaño y alineación. El tag de mapa de memoria se inspecciona y se clasifican los tipos conocidos de manera conservadora.

La compatibilidad GRUB no significa que GRUB forme parte del bootloader propio: es una segunda ruta de arranque para pruebas e interoperabilidad.

**IRON64 no incluye GRUB.** El build por defecto sólo produce código propio (imagen BIOS nativa y ELFs). Los ELF x86 cumplen la especificación Multiboot2, así que cualquier GRUB instalado por el usuario puede arrancarlos con `grub/grub.cfg` (configuración propia). La validez del header la comprueba `scripts/check-multiboot2.py`, propio, sin usar `grub-file`. Las ISOs con GRUB sólo se generan con `--grub`, para pruebas locales de compatibilidad, y no son artefactos de release.

### 3.4 x86 32-bit

`platforms/x86_32` arranca con el mismo sector de arranque BIOS propio que x86-64 (`boot/mbr.asm`): el kernel está enlazado en `0x10000` y empieza con un trampolín de 16 bits (`.boot16`) que activa A20, carga la GDT propia y pasa a protected mode. También acepta cualquier cargador Multiboot2. En ambos caminos `_start` carga su propia GDT, porque Multiboot2 no garantiza un GDTR válido. Inicializa COM1 y entra en la terminal compartida. El target actual se compila con ABI i686 y requiere SSE2; no se debe describir como compatible con cualquier CPU 80386/i386. La entrada fija su propia pila (Multiboot2 deja ESP indefinido) y comprueba CPUID/SSE2 antes de ejecutar Rust: si falta, lo informa por COM1 y se detiene en lugar de producir un triple fault.

### 3.5 Hardware x86 objetivo y modo real

El objetivo x86 son PCs de aproximadamente el año 2000 en adelante. No hay soporte para sistemas ni CPUs de 16 bits. Las pocas instrucciones de 16 bits del arranque BIOS son un trampolín obligatorio, porque cualquier BIOS entrega el control en modo real; se ejecutan una sola vez y no constituyen un target de 16 bits. La única forma de evitarlas es UEFI (pendiente, apartado 13).

- x86-64: cualquier CPU de 64 bits (2003 en adelante).
- x86-32: requiere SSE2, es decir Pentium 4, Pentium M, Athlon 64 o Atom y posteriores. Pentium III y Athlon XP (sin SSE2) se detienen con un mensaje por COM1. Probado en QEMU con `-cpu pentium3` (mensaje de no soportado) y `-cpu n270` (Atom de 32 bits, arranca).
- Ambos requieren una BIOS con lecturas LBA (EDD), presentes en prácticamente todas las BIOS desde finales de los 90.

### 3.6 ARMv7 y AArch64

Los dos targets tienen entradas de bajo nivel, inicialización de stack/BSS y salida/entrada básica por UART PL011 en el mapa de memoria de la plataforma QEMU `virt`.

Ambas entradas:

- Aparcan los cores secundarios (MPIDR != 0) hasta que exista SMP.
- Activan la MMU con un identity map antes de entrar en Rust. Sin MMU toda la memoria es Device/strongly-ordered y los accesos desalineados que genera LLVM fallan. Mapa (QEMU `virt`): por debajo de 1 GiB, Device y XN; de 1 GiB en adelante, Normal write-back. AArch64 usa bloques de 1 GiB (granule 4 KiB, T0SZ=25); ARMv7 usa secciones de 1 MiB (short descriptors). Es un mapa bootstrap, sin permisos finos ni aislamiento.

AArch64 transiciona de EL2 a EL1 (sin trap de FP/SIMD vía `CPTR_EL2`), fija `SCTLR_EL1` a un valor conocido y habilita FP/SIMD con `CPACR_EL1.FPEN`: Rust emite instrucciones NEON y sin ello el primer self-test producía una excepción de *SIMD/FP access trap* y el kernel se colgaba. La entrada en EL3 no está soportada y se aparca. ARMv7 aparca la entrada en modo HYP (no soportada todavía).

Ambos kernels arrancan en QEMU `virt` y superan el test de terminal interactiva (AArch64 en EL1, en EL2 y con 4 CPUs; ARMv7 con Cortex-A15). No hay vectores de excepción: cualquier excepción deja la CPU en un bucle.

**QEMU `virt` no es Raspberry Pi.** La dirección PL011 de QEMU no demuestra compatibilidad con los UART, firmware, memoria, reloj, GPIO, almacenamiento ni PCIe de Pi 4/5.

## 4. Terminal actual

La shell es deliberadamente mínima y se ejecuta sobre `Console`:

- `help`: lista comandos.
- `version`: versión y arquitectura.
- `clear`: envía secuencia ANSI de borrado.
- `echo <texto>`: repite el texto (UTF-8).
- `unicode <texto>`: code point, ancho, bytes UTF-8 y unidades UTF-16 de cada carácter.
- `utf-test`: self-test UTF-8/UTF-16.
- `crypto-test`: ejecuta los known-answer tests de SHA-256.
- `ssh-info`: informa del estado real del framing SSH y ejecuta su self-test.
- `halt`: detiene la CPU mediante el mecanismo específico de la arquitectura.

No hay procesos de usuario, sistema de permisos de archivos, historial, pipes, redirecciones, scripting, entorno, terminal virtual, pseudo-terminales ni ejecución de binarios ELF de usuario.

## 5. Criptografía y SSH existentes

### 5.1 SHA-256

La implementación SHA-256 está dentro del repositorio y tiene pruebas conocidas para dos entradas. Esto sólo valida una parte pequeña del algoritmo. Faltan vectores extensos, fuzzing, análisis independiente, pruebas de temporización y auditoría.

No debe anunciarse como reemplazo de OpenSSL. Una biblioteca criptográfica de sistema necesita bastantes primitivas y protocolos adicionales, además de revisión especializada.

### 5.2 SSH

El módulo actual implementa exclusivamente el framing binario básico de paquetes de RFC 4253, con límites de tamaño, padding mínimo de 4 bytes y longitud total múltiplo de 8 (RFC 4253 §6, sin cifrado negociado). No implementa:

- Identificación/version exchange completa.
- KEX (por ejemplo, algoritmos modernos de intercambio de claves).
- Host keys ni verificación de identidad.
- Autenticación de usuario.
- Cifrado de transporte.
- MAC/AEAD.
- Gestión de claves.
- Canales, forwarding, cliente ni servidor.
- Transporte TCP.

El objetivo futuro es un cliente/servidor interoperable con OpenSSH. Se deberán implementar los algoritmos normalizados y probar interoperabilidad real, sin inventar criptografía.

## 6. Asignador físico de páginas: estado y diseño

### 6.1 Lo que existe ahora

`frame_allocator.rs` es un primer componente genérico de asignación de frames de 4096 bytes:

- El llamador proporciona los bitmaps; no requiere heap.
- Un bitmap representa frames asignados/reservados.
- Un segundo bitmap distingue frames que pertenecen al conjunto de RAM gestionada.
- La inicialización parte de memoria no asignable.
- `add_usable_region` libera únicamente páginas completas dentro de una región marcada como utilizable y recorta la región al rango administrado.
- `reserve_range` reserva frames que intersectan rangos vivos, como kernel y boot structures, siempre dentro del conjunto administrado.
- `allocate` encuentra un frame libre usando una pista de búsqueda.
- `free` valida alineación, pertenencia al rango, gestión previa y doble liberación.
- Se comprueban overflow y tamaños de bitmap.
- El orden está forzado: tras la primera reserva o asignación el allocator queda sellado y `add_usable_region` devuelve `FrameError::Sealed`. Antes, una reserva hecha cuando la región aún no estaba gestionada se perdía en silencio y una región añadida después podía liberar páginas vivas (kernel, tablas).

Tiene 12 tests en host: duplicados, reservas que cruzan huecos, agotamiento y reutilización, último byte parcial del bitmap, direcciones altas sin overflow, liberaciones inválidas, sellado y clasificación de tipos Multiboot2.

**No está integrado en `kernel_main`, no recibe aún el mapa Multiboot2 real, no reserva el kernel real y no se utiliza para asignar tablas de páginas. No existe todavía un heap.** No se debe tratar como gestor de memoria físico operativo del sistema.

### 6.2 Integración pendiente obligatoria

1. Obtener y validar mapa de memoria en todos los boot protocols.
2. Construir un mapa normalizado, sin solapamientos ambiguos. En caso de conflicto, la clasificación más restrictiva debe prevalecer.
3. Reservar explícitamente:
   - Primer MiB y regiones heredadas necesarias.
   - Kernel completo, `.text`, `.rodata`, `.data`, `.bss` y stack.
   - Estructuras de bootloader y Multiboot2.
   - Tablas de páginas actuales y futuras.
   - Bitmaps y metadatos del allocator.
   - ACPI/firmware, framebuffer, MMIO y regiones de dispositivo.
   - Initramfs/módulos y buffers de DMA cuando existan.
4. Ubicar el bitmap en memoria reservada y calcular su tamaño sin overflow.
5. Activar allocator sólo después de reservar todas las estructuras vivas.
6. Añadir locking/gestión SMP antes de permitir asignaciones concurrentes.
7. Probar agotamiento, fragmentación, rangos altos, memoria no contigua, double-free y corrupción de bitmap.
8. Añadir allocator de orden superior (buddy) si las necesidades de páginas contiguas lo justifican.

### 6.3 Política de memoria

No redondear regiones utilizables hacia fuera. Los límites deben excluir páginas parciales. La memoria que no se ha probado como RAM utilizable queda reservada. Ningún frame debe poder salir dos veces ni liberarse si nunca perteneció al pool administrado.

## 7. Memoria virtual y aislamiento — pendiente

Objetivo: implementar un address space por proceso y separar el kernel de los espacios de usuario.

### x86-64

- Sustituir el mapeo identity temporal de 4 GiB por un mapa virtual final.
- Crear/destruir PML4/PML5 según capacidades detectadas; inicialmente PML4 de 4 niveles.
- Mapear kernel con permisos correctos: código RX, datos RW/NX, páginas no ejecutables por defecto.
- Separar user/supervisor mediante U/S.
- Restringir escrituras mediante R/W y NX cuando esté disponible.
- Mapear guard pages para stacks y estructuras críticas.
- Crear mapas de usuario separados y cambiar CR3 al cambiar de proceso.
- Gestionar TLB y shootdowns en SMP.
- Evitar mapeos de páginas físicas arbitrarias y validar canonical addresses.
- Activar SMEP/SMAP cuando CPU y configuración lo permitan.

### ARMv7 / AArch64

- Diseñar tablas de traducción por arquitectura y nivel de excepción.
- Configurar TTBR, TCR, MAIR y atributos de memoria en AArch64.
- Configurar TTBR/DACR y dominios/AP/XN según el modelo de ARMv7 elegido.
- Implementar ASID/TTBR switching y TLB invalidation.
- Definir mapas device-memory para MMIO y caché coherente para DMA.

### Política común

El núcleo común puede ofrecer abstracciones de regiones y permisos, pero las tablas reales y sus instrucciones son específicas de arquitectura. No se declara aislamiento hasta tener procesos de usuario reales y tests que demuestren que un proceso no puede leer/escribir la memoria de otro ni ejecutar páginas NX.

## 8. Excepciones, interrupciones y temporizadores — pendiente

### x86

- IDT con entradas válidas para las 256 posiciones.
- Stubs de excepción y guardado/restauración de registros.
- Manejo explícito de excepciones CPU: divide error, invalid opcode, page fault, general protection fault, double fault y NMI.
- IST y stacks separados para excepciones críticas en x86-64.
- Diagnóstico de registros de control y error code.
- PIC 8259 sólo como fallback heredado si se necesita; objetivo principal APIC local + IOAPIC.
- Inicialización de Local APIC, IOAPIC y MSI/MSI-X en dispositivos PCIe.
- Temporizador APIC y HPET/TSC calibrados; PIT sólo para bootstrap/fallback.

### ARM

- Vectors de excepción correctos por estado/EL y nivel de privilegio.
- Stacks separados por modo/nivel donde proceda.
- GICv2/GICv3 según hardware, incluyendo Raspberry Pi por revisión.
- Generic Timer y gestión de interrupciones de reloj.
- Enmascaramiento, prioridad, EOI y routing correctos.

### Contratos

La capa común deberá ofrecer registro/desregistro de IRQ, dispatch, prioridades y reloj monotónico. El código de arquitectura controla el hardware. Las interrupciones globales permanecerán deshabilitadas hasta que las rutas de excepción y dispatch sean válidas.

## 9. Planificador y procesos — pendiente

Aunque no estaba en la lista inicial del usuario, es requisito para el aislamiento real:

- Context switch por arquitectura.
- Scheduler preemptivo con quantum y prioridades.
- Threads kernel y procesos de usuario.
- Syscall ABI estable y validación de punteros de usuario.
- Estados de proceso, señales/eventos y terminación segura.
- IPC y sincronización.
- SMP, afinidad y locks correctos.
- Protección entre kernel y user mode.

No se debe construir un VFS o red compleja como si ya existiera un modelo de procesos definitivo; se deben definir interfaces mínimas que no bloqueen la evolución.

## 10. VFS y almacenamiento — pendiente

### VFS

- Árbol de mount points y resolución de rutas.
- Inodos/nodos, dentries, archivos, directorios y descriptores.
- Operaciones read/write/seek/stat/open/close/readdir.
- Permisos y ownership una vez exista identidad de proceso.
- Caché de bloques y política de sincronización.
- Sistemas de archivos desacoplados del dispositivo físico.

### Primer sistema de archivos sugerido

Implementar primero un formato sencillo y documentado, por ejemplo un FS propio mínimo o FAT32 para interoperabilidad. No declarar soporte ext4/NTFS sin implementar y probar sus semánticas reales. El formato inicial debe incluir comprobaciones de límites, consistencia y recuperación frente a apagado inesperado.

### Drivers de almacenamiento

- Controlador de bloque abstracto.
- AHCI/SATA y/o NVMe para PC.
- SD/eMMC para Raspberry Pi, según modelo/controlador.
- PCI/PCIe enumeration y DMA seguro.
- Cache flush, barreras y manejo de errores.

## 11. Red cableada, Wi-Fi, TCP/IP, TLS, SSH y `curl` — pendiente

El objetivo es una pila propia dentro de IRON64. No hay conectividad funcional actualmente.

### 11.1 Capa de dispositivos

Primero hacen falta PCI/PCIe enumeration, BAR mapping, interrupciones, DMA y un contrato de driver de red. Para PC, se debe elegir una NIC Ethernet concreta y soportada para el primer bring-up; no prometer que funcionará cualquier tarjeta. Un dispositivo de referencia como virtio-net en QEMU permite pruebas deterministas, pero no sustituye pruebas con hardware físico.

Para Raspberry Pi 4/5 se deben estudiar sus rutas de red reales por separado: Ethernet integrado/controlador asociado, PCIe/USB según el modelo y Wi-Fi integrado. El driver debe identificar chipset/revisión, firmware requerido y bus. No asumir que Pi 4 y Pi 5 comparten driver.

### 11.2 Ethernet y Wi-Fi

Ethernet:

- Driver de NIC y rings TX/RX.
- DMA buffers y coherencia de caché.
- MAC address y enlace físico.
- Ethernet II, ARP y detección de MTU.

Wi-Fi:

- Driver específico del chipset.
- Escaneo, asociación, autenticación y gestión de claves.
- WPA2/WPA3 según hardware y protocolos soportados.
- Gestión de firmware del dispositivo cuando el fabricante lo exija. El firmware binario del dispositivo debe documentarse como tal; no fingir que es código propio.
- Roaming, reconexión, ahorro energético y regulatory domain.

**“Todo hecho por nosotros” se aplica al código de IRON64: drivers, stack y utilidades propios. No significa reimplementar el firmware de cada chip ni ignorar los estándares 802.11, Ethernet, TCP/IP o criptográficos.**

### 11.3 Pila de red

Orden propuesto:

1. Ethernet II.
2. ARP para IPv4.
3. IPv4 con validación de longitudes, fragmentación según alcance elegido y checksum.
4. ICMP (ping/errores).
5. UDP.
6. DHCP client.
7. DNS resolver.
8. TCP: handshake, retransmisión, ventana, control de congestión básico, cierre y timeouts.
9. Socket API y buffers.
10. IPv6: NDP, SLAAC/DHCPv6, ICMPv6 y TCP/UDP IPv6.

La pila debe tener fuzzing de parsers, límites estrictos de paquetes, tests con PCAPs y pruebas de interoperabilidad con Linux/BSD.

### 11.4 TLS y certificados

> No urgente (ver `docs/PLAN.md`): Node.js trae OpenSSL y OpenSSH su propia criptografía; para HTTPS y SSH basta con sockets TCP del kernel.

Una herramienta equivalente a `curl https://...` requiere TLS, validación de certificados y confianza de CA. SHA-256 por sí solo no proporciona TLS. Habrá que implementar los algoritmos normalizados seleccionados, X.509, validación de cadena, hostname verification, fechas, revocación según alcance y almacenamiento de CA. Deben utilizarse suites modernas y evitar protocolos/cifrados obsoletos. Todo requiere vectores de prueba e interoperabilidad.

### 11.5 SSH completo

Después de TCP y primitivas criptográficas:

- SSH identification y negociación.
- KEX y host keys.
- Cifrado autenticado y rekeying.
- Autenticación de usuario.
- Canales, shell y subsistemas.
- Cliente primero; servidor después.
- Interoperabilidad contra OpenSSH en ambos sentidos.

### 11.6 `iron-curl`

> No urgente (ver `docs/PLAN.md`).

Se construirá una utilidad propia, no un wrapper de curl/libcurl. Nombre provisional: `iron-curl`.

MVP esperado:

- `iron-curl http://host/path`.
- `iron-curl https://host/path` cuando TLS y certificados estén implementados.
- DNS, TCP, GET y salida de headers/body.
- Timeouts, límites de respuesta y errores explícitos.
- Después: POST, headers custom, redirects, HTTP/1.1 keep-alive y descarga a VFS.

No anunciar HTTPS hasta superar pruebas reales con servidores públicos y certificados válidos. No anunciar soporte HTTP/2/HTTP/3 hasta implementar sus protocolos.

## 12. Raspberry Pi 4 y Raspberry Pi 5 — pendiente de hardware

Se tratarán como plataformas diferentes. La ruta de arranque, memoria, UART, interrupciones, almacenamiento, PCIe, Ethernet y Wi-Fi debe validarse por separado.

### Trabajo requerido

- Documentar el proceso de boot firmware/EEPROM y formatos de imagen exigidos por cada modelo.
- Implementar handoff específico y detección de board/revision.
- UART de depuración real de cada modelo.
- Mapa de RAM y reserved regions correcto.
- GIC/timer compatibles con el SoC.
- GPIO, reloj y resets cuando se necesiten.
- SD/eMMC y lectura del root filesystem.
- PCIe/NVMe/USB donde aplique.
- Ethernet y Wi-Fi reales, con drivers por chipset.
- Pruebas en Pi 4 y Pi 5 físicas; registrar modelo, revisión, firmware y periféricos.

QEMU `virt` será el primer entorno ARM general para validar AArch64, pero no se considerará prueba de Raspberry Pi.

## 13. Bootloader, UEFI y seguridad de arranque — pendiente

- El bootloader propio actual es BIOS legacy x86 y depende de EDD/LBA.
- GRUB Multiboot2 es una ruta de arranque alternativa.
- UEFI x86-64 todavía no está implementado.
- AArch64 Pi boot firmware no equivale a UEFI.
- Pendiente: UEFI loader, GOP no necesario para terminal serial, memory map UEFI, ExitBootServices correcto, ACPI/DTB parsing y Secure Boot/verified boot.
- El protocolo de handoff debe versionarse y transportar mapa de memoria, módulos, framebuffer opcional, ACPI/DTB, entropy y reservas.

## 14. Seguridad: requisitos antes de cualquier claim

El threat model está en `docs/THREAT-MODEL.md`. Las áreas que siguen abiertas incluyen:

- IDT/vectores y gestión de excepciones.
- Memoria virtual con separación user/kernel y W^X.
- Allocator validado, heap y protección de metadatos.
- User mode, syscalls y validación de punteros.
- DMA isolation/IOMMU cuando el hardware lo permita.
- Drivers aislados o con límites claros.
- Secure/verified boot y gestión de claves.
- Criptografía auditada y RNG criptográficamente seguro.
- Protección SMP y sincronización.
- Fuzzing de parsers y protocolos.
- Sanitización, hardening, reproducible builds y auditoría externa.

No se debe llamar a IRON64 “extremadamente seguro” hasta implementar y verificar estas capas. Tampoco se debe presentar SHA-256 o el framing SSH actual como una biblioteca criptográfica/SSH completa.

## 15. Matriz de estado conocida

| Componente | Estado | Evidencia / limitación |
|---|---|---|
| x86-64 kernel | Implementado | Rust `no_std`, QEMU boot probado |
| BIOS bootloader propio | Implementado | QEMU native BIOS test; requiere EDD/LBA |
| GRUB Multiboot2 x86-64 | Implementado | QEMU GRUB test |
| x86-64 paging bootstrap | Implementado, temporal | Identity map primeros 4 GiB; no aislamiento |
| x86-32 kernel | Implementado | QEMU: bootloader BIOS propio y Multiboot2; requiere SSE2 |
| ARMv7 kernel | Implementado | QEMU `virt` Cortex-A15: arranque + terminal interactiva; MMU identity bootstrap |
| AArch64 kernel | Implementado | QEMU `virt` Cortex-A72 en EL1, EL2 y SMP 4: arranque + terminal; MMU identity bootstrap |
| Terminal serial compartida | Implementada | Entrada UTF-8 interactiva probada en x86-64, x86-32, AArch64 y ARMv7 |
| UTF-8 / UTF-16 | Implementado | Exhaustivo contra `core` en host; entrada y edición UTF-8 probadas en QEMU |
| SHA-256 | Implementado parcialmente | Vectores NIST (vacío, abc, 448 y 896 bits, un millón de 'a') y updates troceados; no auditado |
| SSH framing | Implementado parcialmente | RFC 4253 framing con alineamiento a 8; no SSH operativo |
| Memory map types | Implementado parcialmente | Parser Multiboot2 x86-64 y tipos comunes; sin mapa nativo BIOS |
| Physical frame allocator | Implementado | Integrado en x86-64, x86-32 y AArch64 con mapas E820/Multiboot2/DTB; QEMU 64 MiB–6 GiB |
| Mapa directo + heap del kernel | Implementado | HHDM (x86-64, AArch64), mapa directo PSE en `0x80000000` (x86-32); heap propio ampliable con `alloc` |
| Virtual memory isolation | Implementado | Espacio de direcciones por proceso en x86-64, x86-32 y AArch64; kernel sólo de supervisor |
| IDT / ARM exception vectors | Implementado | Volcado y parada en fallos del kernel; un fallo de usuario mata sólo al proceso |
| APIC / GIC / timers | Implementado parcialmente | Local APIC (x86), GICv2 (AArch64), timer a 100 Hz; sin IOAPIC/GICv3/RTC |
| Scheduler / user processes | Implementado parcialmente | Round-robin preemptivo, una CPU; ELF estáticos de Linux (glibc estática sin modificar en x86-64 e i386); sin `fork`/`execve` |
| VFS / filesystem | No implementado | — |
| Storage drivers | No implementado | — |
| Ethernet | No implementado | — |
| Wi-Fi | No implementado | — |
| TCP/IP / DHCP / DNS | No implementado | — |
| TLS / X.509 | No implementado | — |
| SSH client/server | No implementado | Sólo framing |
| `iron-curl` | No implementado | Depende de TCP, DNS, TLS y VFS |
| Raspberry Pi 4 | No implementado/probado | Sin boot físico |
| Raspberry Pi 5 | No implementado/probado | Sin boot físico |
| UEFI / Secure Boot | No implementado | — |

## 16. Tests y comandos de desarrollo

Desde `/home/m1ke/IRON64`:

```sh
# Kernel x86-64: imagen BIOS nativa + ELF Multiboot2 (sólo código propio)
cargo build --release
./scripts/build.sh
# Además, ISO con GRUB para pruebas de compatibilidad (no se publica)
./scripts/build.sh --grub

# Build de arquitecturas adicionales
./scripts/build-all.sh
cd platforms/x86_32 && ./build.sh          # ELF + bin; añade --grub para la ISO de pruebas
cd platforms/aarch64 && ./build.sh
cd platforms/armv7 && ./build.sh

# Tests de arranque e interacción
./scripts/test-native-boot.sh
./scripts/test-grub-boot.sh
python3 ./scripts/test-terminal.py
./scripts/test-all.sh

# QEMU interactivo
./scripts/run-qemu.sh
```

`rust-toolchain.toml` declara todos los targets usados (`x86_64-unknown-none`, `x86_64-unknown-linux-gnu`, `i686-unknown-linux-gnu`, `aarch64-unknown-none`, `armv7a-none-eabi`); rustup los instala automáticamente.

`scripts/test-all.sh` ejecuta, en orden: `cargo fmt --check` de todos los crates, tests unitarios del core, arranque x86-64 BIOS nativo, arranque x86-32 BIOS nativo, compatibilidad GRUB (x86-64 y x86-32, sólo si `grub-mkrescue` está instalado), builds ARM y la terminal interactiva por socket serie en todas las arquitecturas. Lo que no se puede probar por falta de herramientas se marca `SKIP`.

Última verificación (cierre de la Fase 0), todo superado:

- 50/50 tests unitarios del core (12 frame allocator, 7 UTF-8, 7 UTF-16, 2 ancho, 5 terminal, 4 SHA-256, 3 SSH, 4 runtime, 3 memoria, 3 self-tests).
- Arranque x86-64 BIOS nativo y GRUB/Multiboot2 (mapa de memoria recibido: 7 entradas).
- Arranque x86-32 con el bootloader BIOS propio y con Multiboot2.
- Terminal interactiva con entrada UTF-8 (`ñandú € 日本 😀`, borrado de caracteres anchos, byte inválido) en x86-64 y x86-32 (ambos con el bootloader propio), AArch64 (EL1, EL2, SMP 4) y ARMv7.

`scripts/build.sh` rechaza imágenes x86-64 cuyo final (incluida la BSS) supere 0x80000, porque el cargador BIOS nativo trabaja en memoria convencional y por encima empiezan la EBDA, VGA y BIOS.

## 17. Hoja de ruta recomendada por dependencias

**El plan maestro vigente está en [`docs/PLAN.md`](docs/PLAN.md)**: Unicode → SSH → Node.js → Claude Code → Docker, mediante compatibilidad con el ABI de Linux. Arquitecturas activas: x86-64, x86-32 y AArch64; un hito sólo se cierra cuando `scripts/test-all.sh` pasa en las tres. ARMv7 está congelada: sólo se mantiene su arranque. El cargador UEFI, el TLS propio e `iron-curl` no son urgentes. Las fases de abajo son el detalle técnico original y se mantienen como referencia.

No conviene desarrollar Wi-Fi, `curl` o SSH antes de tener memoria, interrupciones, drivers y TCP. Orden recomendado:

### Fase 0 — cerrar el estado actual (completada)

- Tests del frame allocator, edge cases de bitmap y overflow: hechos.
- Tests host de SHA-256, SSH y runtime: hechos.
- `cargo fmt`, `cargo test` y `scripts/test-all.sh` en verde, con ARM incluido.
- Matriz de estado actualizada con resultados reales.
- Corregidos en la auditoría: header Multiboot2 sin padding a 8 bytes, pila de 16 bits dentro de la imagen del kernel, límite del cargador BIOS fuera de la memoria convencional, FP/SIMD y MMU en AArch64, MMU en ARMv7, cores secundarios sin aparcar, ESP indefinido y falta de comprobación de SSE2 en x86-32, símbolos `memcpy`/`memset` exportados en los tests de host, targets ausentes en `rust-toolchain.toml`.

### Fase 1 — memoria física real

- Protocolo de boot con mapa de memoria en BIOS y GRUB.
- Normalización de regiones y reservas.
- Colocación segura de bitmaps.
- Integrar allocator en x86-64 y validar memoria libre en QEMU.
- Añadir allocator de páginas contiguas/buddy si se necesita.

### Fase 2 — memoria virtual

- Page-table manager x86-64.
- Permisos RX/RW/NX, guard pages y kernel map.
- Map/unmap, page faults y TLB.
- Address spaces de usuario.
- Portar abstracciones y backend a AArch64/ARMv7.

### Fase 3 — excepciones, IRQ y reloj

- IDT y handlers x86-64/x86-32.
- Vectores ARM.
- APIC/IOAPIC y GIC.
- Timer monotónico y scheduler tick.

### Fase 4 — heap, scheduler y procesos

- Heap kernel.
- Context switching.
- Threads y procesos.
- Syscalls y user mode.
- SMP después de estabilizar single-core.

### Fase 5 — almacenamiento y VFS

- PCI/PCIe enumeration.
- Driver de bloque de referencia en QEMU.
- VFS y filesystem mínimo.
- Drivers NVMe/AHCI y SD/eMMC por plataforma.

### Fase 6 — red cableada

- Driver virtio-net para QEMU.
- Ethernet, ARP, IPv4, ICMP, UDP.
- DHCP y DNS.
- TCP y sockets.
- Pruebas de interoperabilidad con Linux.
- Driver de una NIC física seleccionada.

### Fase 7 — TLS, HTTP y `iron-curl`

- RNG seguro, hashes, HMAC/HKDF y primitivas modernas requeridas.
- X.509 y validación de certificados.
- TLS moderno interoperable.
- HTTP/1.1.
- `iron-curl` con GET, headers, body, timeouts y HTTPS.

### Fase 8 — Wi-Fi y SSH

- Driver Wi-Fi de chipset identificado.
- WPA2/WPA3 según soporte del hardware.
- SSH KEX, cifrado, autenticación y canales.
- Cliente SSH interoperable; servidor después.

### Fase 9 — Raspberry Pi 4/5

- Boot y UART en Pi 4 físico.
- Memoria, GIC, timer y SD.
- Ethernet y Wi-Fi por chipset.
- Repetir y validar independientemente en Pi 5.
- Automatizar regresiones en cada dispositivo.

### Fase 10 — seguridad y release

- Threat model revisado.
- Secure/verified boot.
- Fuzzing y auditoría criptográfica/protocolos.
- Hardening de drivers y DMA.
- Tests de estrés, recuperación y actualización.
- Documentación de compatibilidad por hardware y release reproducible.

## 18. Criterios de aceptación

Un subsistema sólo se marcará como implementado cuando cumpla todos los puntos aplicables:

- Código integrado en el repositorio y compilación reproducible.
- Tests unitarios de límites y errores.
- Tests de integración en QEMU o entorno controlado.
- Prueba en hardware cuando dependa de hardware físico.
- Interoperabilidad externa cuando implemente un estándar de red/seguridad.
- Documentación de limitaciones, dispositivos soportados y pasos para reproducir.
- Sin logs de éxito falsos ni funciones stub presentadas como funcionales.

## 19. Instalación en USB

`./scripts/install-usb.sh /dev/sdX` escribe la imagen raw en un disco completo y es destructivo. No ejecutar sin identificar físicamente el dispositivo y revisar el script. Esta herramienta no instala todavía un sistema multiusuario ni un sistema de archivos persistente.

## 20. Procedencia, dependencias y licencia

El código del kernel, bootloader propio, terminal, SHA-256, parser SSH y componentes compartidos presentes en el repositorio son implementaciones in-tree. Rust, LLVM, NASM, GRUB, xorriso y QEMU son herramientas externas de build, boot alternativo y pruebas. Los futuros controladores pueden requerir firmware de dispositivos; cualquier blob de firmware debe identificarse y documentarse, no atribuirse como código escrito por IRON64.

Política de licencia:

- El repositorio no contiene código de terceros ni crates externos (`Cargo.lock` sólo lista crates propios).
- Los artefactos de release son las imágenes nativas (`build/iron64.img`, `build/x86_32/iron64-x86-32.img`) y los ELF/bin de cada arquitectura. No contienen GRUB ni ningún otro componente de terceros salvo la biblioteca `core` de Rust que el compilador enlaza (MIT/Apache-2.0).
- GRUB, QEMU, NASM, LLVM y xorriso son herramientas externas del entorno de desarrollo; no se redistribuyen.
- No se redistribuyen ISOs generadas con `--grub`.

---

**Regla de proyecto:** distinguir siempre entre `implemented`, `builds`, `boots in emulator`, `tested on hardware` y `planned`. Nunca convertir una compilación correcta en una afirmación de compatibilidad o seguridad.
