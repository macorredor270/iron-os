# IRON Browser — especificación técnica y roadmap

**Producto:** navegador propio de IRON OS.
**Lenguaje:** Rust.
**Plataformas de ejecución:** Linux x86-64 para desarrollo, pruebas y uso local; IRON OS como aplicación nativa de usuario.
**Prioridad:** IRON OS es el destino principal. Linux es el entorno de desarrollo y una plataforma de ejecución del mismo motor, no un producto separado ni una excusa para depender de APIs exclusivas de Linux.

## 1. Qué estamos construyendo

IRON Browser debe ser un navegador creado por el proyecto IRON, con motor propio. No es un shell de Chromium ni una interfaz sobre otro motor. El parser HTML, DOM, CSS, layout, renderizador, motor JavaScript y la integración web serán código propio.

El mismo motor se compila y ejecuta en dos entornos:

1. **Linux:** binario nativo para desarrollar, probar y utilizar el motor durante su evolución.
2. **IRON OS:** binario ELF estático de usuario, ejecutado por nuestro propio kernel mediante su ABI de procesos/syscalls.

En IRON OS el navegador se ejecuta en **modo usuario**, como proceso aislado. No se enlaza dentro del kernel, no se ejecuta en ring 0/EL1 y no se añade código de navegador a `iron-core`. La expresión “navegador para nuestro kernel” significa una aplicación nativa que nuestro kernel carga y ejecuta.

No se desarrollará un port para Windows o macOS salvo decisión posterior explícita.

## 2. Restricciones absolutas

- Prohibido reutilizar Chromium/Blink, WebKit, Gecko, Servo, Electron, WebView o cualquier motor web externo.
- Prohibido reutilizar V8, SpiderMonkey, JavaScriptCore, Boa, QuickJS o cualquier motor JavaScript externo.
- No copiar ni adaptar implementaciones de otros navegadores.
- No depender de Node.js, npm, glibc, libc ni runtimes externos para el binario nativo de IRON OS.
- El motor compartido debe ser `no_std` y usar `core` + `alloc`; la aplicación Linux puede tener una capa pequeña con `std`.
- Seguir las reglas de `CLAUDE.md`: no incorporar código de terceros al sistema. No añadir crates externos sin una autorización explícita y una justificación revisada.
- No modificar kernel, scheduler, ABI, VFS, syscalls ni drivers para saltarse una carencia del navegador. Si una capacidad de kernel falta, documentar el bloqueo y proponer una interfaz mínima separada; no fingir que existe.
- El navegador no debe bloquear H9 (Node.js), H10 (red), H12 (Claude Code) ni otros hitos principales de IRON OS.
- No afirmar compatibilidad con “la web moderna” sin pruebas de conformidad reproducibles.

## 3. Lo que existe hoy en IRON OS y lo que no se debe asumir

La documentación y el código actuales muestran:

- El kernel dispone de carga/ejecución de procesos ELF y una ABI de syscalls compatible con un subconjunto de Linux.
- Existe `crates/iron-rt`, un runtime Rust `#![no_std]` con punto de entrada, allocator y wrappers de syscalls para x86-64, i386 y AArch64.
- Los build scripts compilan programas de usuario estáticos y los incluyen en `/bin` del initramfs mediante `scripts/user_build.rs`.
- El kernel implementa operaciones de usuario como lectura, escritura, apertura/cierre de archivos, `brk` y `mmap`; cada syscall que use el navegador debe verificarse contra `crates/iron-core/src/linux.rs`, `crates/iron-rt/src/sys.rs` y pruebas reales.
- x86-64, x86-32 e AArch64 son arquitecturas activas para procesos de usuario según la documentación de portabilidad. ARMv7 está congelado para bring-up; no ampliar su soporte sin una instrucción expresa.
- La pila de red del sistema sigue pendiente. No asumir TCP, sockets, DNS ni TLS funcionales.
- No asumir que exista una API de framebuffer, ventana, ratón, fuentes o compositor disponible para procesos de usuario. Inspeccionar código y pruebas antes de declararla existente.
- El kernel no tiene filesystem persistente completo. Verificar qué rutas del initramfs/VFS se pueden leer o escribir desde procesos.

Estas condiciones pueden cambiar. Antes de cada integración, Claude debe comprobar el estado real del código y no tratar este documento como prueba de que una API ya se implementó.

## 4. Arquitectura obligatoria

El motor y las aplicaciones deben vivir fuera del código del kernel. Crear un proyecto Rust independiente, por ejemplo bajo `apps/iron-browser/`, con su propio `Cargo.toml`/workspace. No convertir la raíz Cargo del kernel en un workspace ni alterar sus perfiles o targets sin necesidad demostrada.

Separación recomendada:

| Componente | Responsabilidad | Requisitos |
|---|---|---|
| `iron-browser-core` | Orquestación del motor y pipeline de documento | `no_std` + `alloc` |
| `iron-html` | Tokenizador y parser HTML | `no_std` + `alloc` |
| `iron-dom` | Árbol DOM, nodos, atributos y eventos | `no_std` + `alloc` |
| `iron-css` | Parser, selectores, cascada y estilos calculados | `no_std` + `alloc` |
| `iron-layout` | Geometría, box model y flujo de elementos | `no_std` + `alloc` |
| `iron-paint` | Display list, primitivas y rasterizador software | `no_std` + `alloc` |
| `iron-js` | Lexer/parser ECMAScript, VM, memoria y runtime propios | `no_std` + `alloc` |
| `iron-browser-linux` | Entrada/salida y ejecutable para Linux | `std` permitido sólo en esta capa |
| `iron-browser-iron` | Ejecutable ELF de usuario para IRON OS | `no_std`, `iron-rt`, enlace estático |
| `iron-platform` | Contratos mínimos de archivos, reloj, entrada, pantalla y red | API independiente de plataforma |

Claude puede cambiar la granularidad de crates si explica la razón. No debe crear nueve crates vacíos por diseño ceremonial; la separación debe responder a límites reales y tests útiles.

### Contrato del motor compartido

- No importar `std` desde los crates del motor.
- Usar `alloc::vec::Vec`, `alloc::string::String`, colecciones y tipos equivalentes cuando sea necesario.
- Evitar syscalls, rutas, sockets, ventanas o tipos del host dentro del motor.
- Las entradas y salidas de plataforma se inyectan mediante traits o interfaces pequeñas.
- El motor recibe bytes/documento y viewport; devuelve árbol/estilos/layout/display list y, cuando corresponda, un buffer de píxeles.
- Errores tipados, límites explícitos de memoria, profundidad de árbol y tamaño de documento.
- El resultado de renderizado debe ser determinista en fixtures de prueba.

## 5. Los dos ejecutables

### 5.1 Linux

Un ejecutable Linux nativo debe compilarse y ejecutarse en el PC de desarrollo. Sirve para abrir HTML local, ejecutar fixtures, generar una salida visual y depurar el motor.

Comando de referencia, ajustable a los nombres definitivos del workspace:

```bash
cargo test --manifest-path apps/iron-browser/Cargo.toml
cargo run --manifest-path apps/iron-browser/Cargo.toml -p iron-browser-linux -- ./fixtures/basic.html --dump-layout
```

Durante B1 debe producir una salida comprobable sin necesitar ventana gráfica: dump de layout y PNG/PPM generado por el rasterizador propio. La capa Linux no puede contener un segundo parser o motor distinto.

### 5.2 IRON OS

El ejecutable IRON OS debe ser un ELF estático de usuario, no un módulo del kernel.

- Usar `iron-rt` y su macro de entrada/runtime cuando encaje con el target.
- No enlazar glibc, libc, libstd, Node.js ni un runtime de navegador externo.
- Usar únicamente llamadas de sistema que estén implementadas y probadas por el kernel. No basta con que exista un wrapper en `iron-rt`.
- No asumir que el kernel implementa el ABI completo de Linux.
- Compilar con los triples, linker flags y convenciones reales ya usados por cada build script.
- Integrar el binario en `/bin/iron-browser` del initramfs a través de la ruta existente `scripts/user_build.rs` y los build scripts de cada arquitectura. No incrustar el motor en `iron-core`.
- B1 debe ofrecer un modo `--self-test` o `--dump-layout` que procese un fixture disponible dentro del initramfs y emita el resultado por stdout. Esto demuestra ejecución real como proceso en nuestro kernel aunque todavía no exista GUI.
- Cuando se habilite una ruta de salida a archivo, verificar primero que el VFS permita la operación; la salida por stdout debe seguir disponible como fallback.

Arquitecturas:

1. **Primera prioridad:** x86-64 IRON OS.
2. **Después de validar x86-64:** x86-32 y AArch64, siguiendo los targets y ABI activos del repositorio.
3. **ARMv7:** fuera de alcance mientras permanezca congelado.

## 6. Roadmap de implementación

### B0 — Auditoría de integración

- Leer `CLAUDE.md`, `docs/PLAN.md`, `docs/architecture/BUILD-TARGETS.md`, `docs/architecture/PORTABILITY.md`.
- Revisar `crates/iron-rt`, `crates/iron-core/src/linux.rs`, `crates/iron-core/src/exec.rs`, `crates/iron-core/src/process.rs`, `scripts/user_build.rs` y los build scripts por arquitectura.
- Verificar las syscalls disponibles y las operaciones reales de archivos/stdio.
- Identificar cómo ejecutar un ELF de usuario desde el shell de IRON en QEMU.
- Entregar una tabla de APIs confirmadas, APIs ausentes y bloqueos de plataforma.
- No cambiar el kernel en esta fase.

### B1 — Motor mínimo, ejecutable en Linux e IRON OS

Implementar un pipeline real y compartido:

1. Tokenizador y parser HTML para un subconjunto documentado.
2. DOM con documento, elementos, texto y comentarios.
3. Parser CSS inicial.
4. Selectores de tipo, clase, ID y descendiente.
5. Cascada y herencia inicial.
6. Box model y layout block/inline.
7. Display list independiente de la plataforma.
8. Rasterizador por software con primitivas básicas.
9. CLI Linux que lee HTML local, produce dump de layout y genera PNG/PPM.
10. Binario ELF IRON OS que ejecuta el mismo pipeline, procesa un fixture empaquetado en initramfs y muestra el dump por stdout.

No usar dependencias de terceros para PNG, HTML, CSS, fuentes o renderizado. Implementar un formato de salida sencillo propio; si PNG se incluye en B1, implementar el encoder mínimo dentro del proyecto y probar firma/chunks/checksums. PPM puede ser formato auxiliar de depuración.

**Aceptación B1:**
- Los tests unitarios del motor pasan.
- Los mismos fixtures producen el mismo árbol, estilos, geometría y salida esperada tanto en Linux como en el binario para IRON.
- Linux ejecuta el CLI y genera una imagen comprobable.
- El ELF de IRON se compila estáticamente, aparece en el initramfs y se ejecuta en QEMU como proceso de usuario; el log demuestra el `--self-test` o `--dump-layout`.
- Se documentan limitaciones HTML/CSS y las syscalls utilizadas.
- No se afirma que exista ya navegación gráfica o por Internet.

### B2 — Presentación gráfica Linux

- Añadir una ventana Linux y entrada de teclado/ratón a través de un backend separado.
- No incorporar un toolkit que traiga un motor web ni librerías de navegador.
- Respetar la política de dependencias de `CLAUDE.md`; preferir interfaces del sistema y código propio.
- La ventana presenta el mismo buffer generado por `iron-paint`.
- El modo CLI/headless seguirá funcionando y será la base de las pruebas.

### B3 — CSS y renderizado ampliados

- Flexbox y luego Grid.
- Posicionamiento, overflow, unidades y media queries.
- Wrapping, tipografía y pseudo-clases gradualmente.
- Mejoras de fuentes/Unicode sin incorporar un motor externo.
- Fixtures de regresión y pruebas visuales deterministas.

### B4 — Motor JavaScript propio

- Lexer, parser y AST/representación intermedia.
- Intérprete o VM y bytecode.
- Tipos, objetos, prototipos, funciones, excepciones y closures.
- Gestión de memoria y garbage collector.
- Event loop y bindings DOM.
- Tests del subconjunto ECMAScript implementado.
- No integrar motores JavaScript de terceros bajo ninguna circunstancia.

### B5 — Red y navegación

Depende de que H10 proporcione una interfaz real y probada de red para procesos de usuario.

- URL parser/canonicalización propios.
- Cliente HTTP y gestión de respuestas.
- HTTPS/TLS sólo con una implementación propia o una futura API criptográfica del sistema revisada; no fingir que existe TLS.
- Carga de documentos, hojas CSS, imágenes y navegación.
- Timeouts, cancelación, límites y errores explícitos.
- No implementar una segunda pila TCP/IP en el navegador; usar la API de red del sistema cuando exista.

### B6 — Web APIs y experiencia de navegación

- Eventos, timers, promises, módulos y navegación.
- Formularios y políticas de origen.
- Canvas 2D.
- Historial, marcadores y pestañas.
- Almacenamiento y caché con límites.
- Interfaz del navegador: barra de URL, controles, carga y errores.

### B7 — Backend gráfico nativo IRON OS

Depende de que IRON OS disponga de APIs reales para pantalla, entrada y gestión de superficies.

- Integrar el buffer de `iron-paint` con el subsistema gráfico de IRON OS.
- Entrada por teclado y ratón mediante interfaces de usuario soportadas.
- Ejecutar como proceso de usuario aislado.
- Si faltan framebuffer, compositor, entrada o aislamiento, documentar el bloqueo y preparar la interfaz; no introducir código de navegador en el kernel ni inventar compatibilidad.
- El modo headless/serial de B1 se mantiene como fallback.

### B8 — Seguridad, estabilidad y compatibilidad

- Límites de memoria, CPU, parsing y recursos.
- Aislamiento entre orígenes y pestañas.
- Contención de errores y documentos hostiles.
- Pruebas de regresión, estabilidad prolongada y compatibilidad progresiva.
- Publicar matriz de funciones soportadas; no anunciar compatibilidad que las pruebas no demuestren.

## 7. Política de pruebas y cambios

- Cada crate incluye tests unitarios y fixtures.
- Ejecutar pruebas focalizadas del workspace en cada iteración.
- Ejecutar una compilación del binario Linux y una del target IRON OS afectado en los hitos de integración.
- Añadir smoke test QEMU específico del navegador cuando el binario se integre al initramfs.
- No ejecutar `scripts/test-all.sh` en cada iteración; reservarlo para hitos grandes o releases.
- No modificar `web/data.js` manualmente; regenerar con `python3 scripts/build-web.py` y verificar con `python3 scripts/build-web.py --check`.
- Mantener la documentación y el changelog al día.
- No hacer push a GitHub ni cambiar remotos.
- No tocar `/home/m1ke/IRON64-live`; es una copia espejo. Trabajar en el workspace abierto de servidor.

## 8. Regla de honestidad del proyecto

En cada entrega, Claude debe separar claramente:

- **Compila en Linux**
- **Se ejecuta en Linux**
- **Compila para IRON OS**
- **Se ejecuta dentro de IRON OS/QEMU**
- **Tiene interfaz gráfica**
- **Tiene red/HTTPS**
- **Tiene JavaScript**

Ninguna de estas condiciones implica automáticamente las demás. No declarar “navegador funcional” mientras sólo exista el parser o el renderizador inicial.
