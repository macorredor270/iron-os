# IRON OS — plan maestro

## Objetivo del proyecto

IRON OS debe convertirse en un sistema operativo propio, compatible con el ABI de Linux y útil para desarrollo y servidores. El objetivo no es solo arrancar runtimes: queremos poder **desarrollar, compilar y servir aplicaciones web modernas desde IRON OS**, sin depender de una distribución Linux anfitriona.

Objetivos finales, por orden de llegada:

1. ✅ **Unicode correcto y consola usable.**
2. **Node.js completo + ecosistema web:** V8, npm, TypeScript, Vite, Astro, React, Express y Next.js, con compilación y ejecución de producción.
3. **Red de sistema:** TCP/IP, sockets, DHCP, DNS, TLS y acceso real a Internet.
4. **Claude Code** funcionando en IRON OS, con terminal, Git, herramientas de desarrollo y HTTPS.
5. **SSH** cliente y servidor.
6. **Docker / contenedores Linux.**
7. **Hardware real:** servidores y VPS → Raspberry Pi → escritorio.
8. **Extra — IRON Browser:** navegador y motor web propios, escritos en Rust desde cero, sin Chromium, WebKit, Gecko, Servo ni motores JavaScript externos. Se desarrolla como proyecto independiente y se integra cuando IRON OS tenga las APIs de usuario necesarias.

La red se construye en paralelo con el runtime: Node puede arrancar sin Internet, pero npm y la instalación de dependencias necesitan red. No se declarará completo el objetivo web hasta que las pruebas de frameworks funcionen en IRON OS.

## Orden de trabajo

| Orden | Hito | Resultado | Horas (estimación) | Estado |
|---:|---|---|---:|---|
| 0 | Base — H0–H6, T y G1 | Arranque, memoria, scheduler, modo usuario, Unicode, consola, VFS e initramfs | 34 | ✅ Base completada |
| 1 | H7 — Procesos y terminal | Pipes, procesos, señales, grupos, shell, PTY y sandbox | 9–14 | ✅ H7 completo: pipes, procesos, `SA_SIGINFO`/altstack, grupos y sesiones, PTY Unix98, sandbox, `rusage` con memoria y page faults y control de flujo de la shell, validados en QEMU x86-64/i386/AArch64. Las señales dirigidas a hilos y los flags compartidos de `clone` pasan a H9.1.3 y el cargador dinámico completo a H9.2 |
| 2 | H8 — Almacenamiento | VirtIO-blk/AHCI/NVMe, caché, ext2 y ext4, persistencia tras reinicio | 8–12 | ✅ 8/8 bloques completos |
| 3 | G2 — Guardian protegido | El kernel bloquea escrituras a la región protegida, también desde root | 2–3 | ✅ Validado en QEMU |
| 4 | H9 — Plataforma Node.js y desarrollo web | ABI, threads, ELF dinámico, V8, Node, npm y frameworks | 20–40 | 🔄 5 completos y 5 parciales; glibc real dinámico con pthreads y `ld-linux` ya ejecuta; Node.js 26, npm sin descargas y HTTPS ya funcionan en x86-64; faltan `npm install` del registro y los frameworks |
| 5 | H10 — Red | VirtIO-net, TCP/IP, sockets, DHCP, DNS y TLS para aplicaciones | 4–10 (restante) | 🔄 VirtIO-net, Ethernet/ARP/IPv4/ICMP/UDP/TCP cliente, DHCP, `/etc/resolv.conf`, sockets cliente, CSPRNG (virtio-rng) y reloj RTC funcionando en QEMU x86-64, x86-32 y AArch64 (el navegador abre HTTPS reales); servidor TCP y UDP con `bind`/`listen`/`accept4`, `sendmsg`/`recvmsg`, loopback 127.0.0.1 e IPv6 loopback `::1` probados con glibc en x86-64 y x86-32; interrupciones de red (PIC legacy en x86, GIC SPI en AArch64) con el hilo de red despertado por IRQ y sondeo de respaldo; 🔄 IPv6 global en curso (NDP/SLAAC y direcciones globales implementados; faltan AAAA en el navegador y la prueba con un router real); ⏳ faltan las pruebas con Node/npm |
| 6 | H12 — Claude Code | Entorno de desarrollo con Node, Git, herramientas, PTY y HTTPS | 10–20 | ⏳ Pendiente |
| 7 | H11 — SSH | OpenSSH cliente y servidor | 5–10 | ⏳ Pendiente |
| 8 | G3 — Instantáneas | Recuperación de sistema y datos desde Guardian | 2–5 | ⏳ falta: más capacidad y ejecutar las pruebas |
| 9 | H13 — Docker | Namespaces, cgroups, overlayfs y red de contenedores | 30–60 | ⏳ Pendiente |
| 10 | H14 — Servidores y VPS | UEFI, ACPI, drivers y despliegue físico/cloud | 15–25 | ⏳ Pendiente |
| 11 | H15 — Raspberry Pi 4/5 | Arranque y periféricos en hardware real | 15–30 | ⏳ Pendiente |
| 12 | H16 — Escritorio | Gráficos, USB, ratón y audio | 25–65 (restante) | 🔄 adelanto en QEMU: `/dev/fb0` y `/dev/input/mice` (Bochs/std-VGA + PS/2 en x86, ramfb + VirtIO en AArch64) y escritorio gráfico propio `iron-desktop` (ventanas, navegador y terminal con `/bin/sh`) ✅ en las tres arquitecturas; ⏳ faltan USB, audio y hardware físico |
| 13 | Extra — IRON Browser | Motor HTML/DOM, CSS, layout, renderizado, JavaScript propio y networking | 170–960 (restante) | 🔄 B1 ✅ (Linux e IRON OS en QEMU x86-64, x86-32 y AArch64), modo texto interactivo; B5 ✅ TLS 1.3, HTTP/1.1, DNS, búsquedas reales y hojas CSS externas en Linux **y en IRON OS** (red propia del kernel, fechas de certificados comprobadas con el RTC); formularios sin JavaScript; B2/B7 🔄 navegador gráfico con ratón y teclado en IRON OS (`iron-browser --window`, las tres arquitecturas en QEMU) y ventana X11 propia en Linux (⏳ falta probarla con un servidor X real); B3 🔄 tablas ✅, posicionamiento ⏳; B5.7 ✅ imágenes PNG/JPEG/GIF/SVG/WebP y gzip; JavaScript propio integrado (test262: 76,1 %), WebAssembly con SIMD, WebGL 1 y vídeo VP9 sin sonido; ⏳ faltan WebGL 2, audio, *service workers* y compatibilidad (B8) |

**Regla de avance:** trabajar por bloques verificables y cerrar objetivos grandes. Durante el desarrollo se ejecutan pruebas unitarias, de integración y QEMU focalizadas según el cambio. `tools/test-all.sh` se reserva para el cierre de un hito grande o una validación de release; no se ejecuta tras cada cambio pequeño.

## Decisiones de base

- **El kernel es 100 % propio.** Los programas que corren encima (Node.js, OpenSSH, Git, Docker, Claude Code…) son de terceros y se ejecutan sin modificar, como en cualquier sistema operativo. Eso no afecta a la licencia de IRON OS.
- **Compatibilidad con el ABI de Linux.** Para ejecutar Node, OpenSSH o Docker sin portarlos, el kernel implementa las syscalls de Linux, el formato ELF y la semántica de procesos, ficheros, sockets y terminales de Linux. Es el mismo enfoque que gVisor o el *linuxulator* de FreeBSD.
- **Tres arquitecturas activas: x86-64, x86-32 y AArch64.** El código común se mantiene portable; las pruebas de runtime se ejecutan en las arquitecturas con emulador y cobertura disponible:
  - Todo lo que pueda ser común va en `kernel`: memoria, scheduler, VFS, red, syscalls, texto y terminal. Así cada mejora llega a las tres a la vez.
  - Cada arquitectura sólo implementa su capa propia: tablas de páginas, excepciones e interrupciones, timer, cambio de contexto, entrada de syscalls y arranque.
  - **No se cierra un hito sin pruebas suficientes.** La suite completa se reserva para el cierre de hitos grandes; durante el trabajo se usan pruebas focalizadas.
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
- **Cada bloque tiene pruebas proporcionadas a su alcance.** Nada se marca hecho sin evidencia; la suite global se reserva para hitos grandes, no para cada modificación.
- **Hardware objetivo:** PCs de 2000 en adelante (x86-32 con SSE2, x86-64) y ARM de 64 bits (servidores, VPS y Raspberry Pi 4/5). ARMv7 sólo como target congelado. Sin targets de 16 bits.

## Extra — IRON Browser (proyecto independiente)

**Objetivo:** crear un navegador web y un motor de navegador propios para IRON OS. Todo el motor se implementará en Rust. No se utilizarán Chromium/Blink, WebKit, Gecko, Servo, Electron, WebView ni motores JavaScript de terceros. No se copiará ni adaptará el código de esos proyectos.

Este extra **no bloquea ni retrasa H9 (Node.js), H10 (red), H12 (Claude Code) ni los hitos del sistema operativo**. Se desarrolla en un workspace separado y como programa de usuario; nunca se introduce código del navegador en `iron-core` ni en el kernel salvo que una necesidad genérica del sistema esté justificada por su propio hito.

La web de progreso se presenta como una consola de escritorio de IRON OS: resume el avance en porcentaje y horas estimadas, distingue hitos cerrados, parciales y pendientes, y permite leer la escala por horas o por número de paso. El inventario de código es buscable y ordenable, y el lector Markdown muestra bloques numerados con lenguaje y copia rápida.

### Fases del navegador

- ✅ **B1 — HTML y renderizado inicial:** tokenizador/parser HTML, DOM, parser CSS básico, cascada, selectores, box model, layout block/inline, display list y rasterizador por software, con barra monocroma y logo de IRON. Hecho en `apps/iron-browser/`: el CLI de Linux genera PNG/PPM y `/bin/iron-browser` ejecuta el mismo pipeline como proceso de usuario en IRON OS. `tools/tests/test-iron-browser.sh` comprueba en QEMU x86-64/x86-32 que la salida coincide byte a byte con la de Linux; también en AArch64 desde que hay `qemu-system-aarch64`. Adelanto: `iron-browser` abre un navegador interactivo a pantalla completa en la consola de texto de IRON OS (enlaces, historial, páginas `iron://`, archivos del VFS); la red y las búsquedas muestran que aún no hay conexión.
- 🔄 **B2 — Plataforma gráfica:** ventana, entrada de teclado/ratón, fuentes, imágenes y salida gráfica mediante una API de plataforma desacoplada.
  - ✅ **B2.1 Interfaz gráfica común** (`iron-browser-core::gui`): barra monocroma con el logo, botón atrás y campo de dirección, página pintada por `iron-paint`, barra de estado, puntero, enlaces y controles de formulario con clic, rueda y teclado. Probada con tests unitarios y en IRON OS.
  - 🔄 **B2.2 Ventana X11 en Linux** (`iron-browser --window`, también con `ssh -X`): cliente del protocolo X11 escrito desde cero (sin Xlib/XCB), cookie MIT-MAGIC-COOKIE-1, `PutImage`, teclado, ratón y cierre. Envía solo las filas que cambian, junta las ráfagas de eventos del ratón antes de dibujar y usa el formato de píxel del servidor (posición de los canales y orden de bytes; pantallas de 24 y 32 bits). Probada por el usuario con `ssh -X` antes de estos arreglos (iba lenta y el ratón no respondía); ⏳ falta volver a probarla.
  - ✅ **B2.3 Imágenes y fuentes escalables:** las imágenes se dibujan escaladas (bilineal) y con transparencia; el navegador gráfico usa **IRON Sans** (`iron-font`), una tipografía proporcional propia (trazos en un em de 1000 unidades, ASCII, acentos, ñ, €, comillas…) rasterizada con suavizado al tamaño CSS real (13 px ≠ 16 px), negrita de verdad y caché de glifos. El modo texto sigue con la rejilla monoespaciada.
- 🔄 **B3 — CSS avanzado:** flexbox, grid, posicionamiento, tipografía, medidas, pseudo-clases y recálculo de layout.
  - ✅ **B3.1 Tablas:** layout automático de columnas (anchos mínimo/máximo, ajuste al ancho, reparto proporcional), `colspan`, `border-spacing`, altura de filas, `vertical-align` y centrado; atributos HTML de presentación (`bgcolor`, `width`, `height`, `align`, `valign`, `cellpadding`, `cellspacing`, `border`, `<font color>`) y modo quirks sin `<!DOCTYPE>`. Hacker News y las tablas de Wikipedia se ven como tablas. `rowspan` ocupa sus filas y reparte su altura entre ellas, y las celdas posteriores siguen en su columna.
  - 🔄 **B3.2 Posicionamiento y desbordamiento:** `position: relative`/`absolute`/`fixed` con `top`/`right`/`bottom`/`left`, bloque contenedor y posición estática de respaldo; `z-index` ordena los posicionados (los negativos detrás del flujo, el resto delante y de forma estable); `float: left`/`right` con ajuste al contenido y filas que envuelven; `overflow: hidden` recorta de verdad en el pintado (clips anidados, texto, imágenes y sombras), sin descartar el contenido. `clear`, contextos de formato y texto que fluye alrededor de los floats ✅.
  - 🔄 **B3.3 Flexbox, grid, floats, márgenes en línea, `@media` y fuentes proporcionales:** ✅ fuentes proporcionales, `inline-block`/`inline-flex` (caja en la línea con márgenes, relleno, bordes y ancho ajustado al contenido), `border-radius` suavizado, controles de formulario dibujados como en un navegador (campo con placeholder y cursor, botones, casillas, radio, desplegable), propiedades personalizadas de CSS (`:root`, herencia y `var(--x, fallback)` anidado), `line-height` (`normal`, px, `%`, número; con medio interlineado en el layout) y `@media` por ancho/alto, `screen`/`print`, `prefers-color-scheme` (claro), `prefers-reduced-motion` y `forced-colors`, con listas, `not`/`only` y bloques anidados; `object-fit` (`fill`, `contain`, `cover`, `none`, `scale-down`) con recorte en el rasterizador y `box-shadow` (desplazamiento, desenfoque, extensión y color) pintado detrás de la caja; `display: grid` con `grid-template-columns` y `grid-template-rows` (px, %, `fr`, `auto`, un `repeat()`), colocación explícita con `grid-column`/`grid-row` (línea, `span` y `inicio / fin`), reserva de celdas definidas antes de la colocación automática y `gap`, el atajo numérico `grid-area` (`fila / columna / fin-fila / fin-columna`), `grid-auto-flow: column` (rellena hacia abajo las filas definidas antes de pasar a la siguiente columna; sin filas definidas los elementos recorren las columnas y saltan de fila, porque el motor aún no crea columnas implícitas) y áreas con nombre (`grid-template-areas` con celdas `'head head' 'side main'` y `grid-area: <nombre>`, incluidas áreas que ocupan varias celdas). ✅ B3.3 cerrado salvo `clear` y el flujo de texto alrededor de floats.
  - 🔄 **B3.4 Tipografías de las páginas (`@font-face`):** ✅ TTF, OTF/CFF, TTC, WOFF y WOFF2, fuentes variables, `unicode-range` y descarga con caché; ⏳ faltan las WOFF2 que usan el diccionario estático de Brotli (se ven en IRON Sans).
- 🔄 **B4 — JavaScript propio:** el crate `apps/iron-browser/crates/iron-js` implementa lexer, parser, intérprete, objetos, funciones, generadores, `Promise`, `Map`/`Set`, `Date`, `Math` completo (trigonometría, logaritmos, `random`, `sqrt` correctamente redondeada) y un motor regex propio. Pasa el 76,1 % de test262 (`language` + `built-ins`, 35 890 de 47 163; `Temporal`, unas 4 180 pruebas, no está hecho). ✅ Integrado en el navegador: `<script>` en línea, externo y `type="module"` (con `import`/`export`, `export *` y top-level `await`), bindings DOM (`getElementById`, `querySelector`/`querySelectorAll`, `textContent`, `setAttribute`/`getAttribute`, `classList`, `createElement`/`appendChild`, `addEventListener`/`removeEventListener`), event loop (`DOMContentLoaded`/`load`, temporizadores y microtareas), `fetch`/`XMLHttpRequest` con cabeceras, `document.cookie` con el jar real y CORS simple, y EME para Clear Key. La portada de Google ejecuta sus scripts. ✅ También canvas 2D, `innerHTML`, `MutationObserver`, `IntersectionObserver`, `ResizeObserver`, `WebSocket`, `Worker`, `localStorage`, `indexedDB`, elementos personalizados, `Intl`, `URLSearchParams` y `eval`. ⏳ Faltan `Temporal`, `SharedArrayBuffer`/`Atomics`, WebGL 2, los *service workers* y el sonido (B6/B8).
- ✅ **B5 — Red (salvo subrecursos):** HTTP, HTTPS, URL, carga de recursos, políticas de origen y certificados, usando la interfaz de red del sistema.
  - ✅ **B5.1 Criptografía propia** (`iron-net`): SHA-256/384/512, HMAC, HKDF, X25519, AES-128/256-GCM, ChaCha20-Poly1305, RSA PKCS #1 v1.5 y PSS, ECDSA P-256/P-384, verificadas con los vectores de los RFC y con las raíces del sistema.
  - ✅ **B5.2 TLS 1.3 propio, con TLS 1.2 para servidores antiguos:** handshake, programa de claves (RFC 8448), registros cifrados, X.509, cadena hasta raíces de confianza, nombre de host y fechas. Probado contra Wikipedia, Google, GitHub y DuckDuckGo.
  - ✅ **B5.3 HTTP/1.1 y URLs:** redirecciones, chunked, cookies, POST de formularios, `meta refresh`, ISO-8859-1→UTF-8.
  - ✅ **B5.4 Navegación real en Linux:** direcciones, enlaces relativos y búsquedas (Brave Search por defecto; `!d` DuckDuckGo Lite, `!g` Google, `!b` Bing, `!w` Wikipedia) en el navegador de texto.
  - ✅ **B5.5 En IRON OS:** sockets del kernel (H10), DNS propio por UDP, `getrandom` y `CLOCK_REALTIME`. `tools/tests/test-iron-net.sh` abre `https://es.wikipedia.org` desde IRON OS en QEMU x86-64, x86-32 y AArch64.
  - ✅ **B5.6 Hojas CSS externas:** `<link rel=stylesheet>` (pantalla, sin alternativas ni sólo impresión) se descarga y se aplica en el orden del documento; máximo 8 hojas y 1,5 MiB por página, con caché para atrás/recargar.
  - ✅ **B5.7 Imágenes** (crate propio `iron-image`): DEFLATE/zlib/gzip (también para HTTP: `Accept-Encoding: gzip, deflate`), PNG (todos los formatos, transparencia, entrelazado), GIF (LZW, primer fotograma) y JPEG baseline y progresivo, comprobados contra imágenes de prueba (JPEG casi idéntico a ImageMagick: diferencia media 0,04/255). `<img>` (`src`, `srcset`, `data:`) se carga en el navegador gráfico con límites (64 imágenes, 4 MiB por imagen, 16 MiB por página) y se coloca en línea con su tamaño CSS o de atributos, sin pasar del ancho de la línea; si no carga, se muestra su `alt`. SVG propio (formas, trazados con curvas y arcos, transformaciones, `<use>`, `<style>` sencillo, degradados con su primer color, relleno y trazo con antialiasing), también como `<svg>` en línea dentro del HTML. Probado en Linux con Wikipedia, rust-lang.org y la portada de Google (logos SVG); en IRON OS, `test-iron-gui.sh` comprueba en QEMU (x86-64, x86-32 y AArch64) que el icono SVG de la página de inicio se pinta. WebP propio: sin pérdida (VP8L, todas las transformaciones) y con pérdida (VP8 según el RFC 6386, con filtro de bucle y transparencia `ALPH`); el primer fotograma de las animaciones. Comprobado contra la decodificación de libwebp: idéntico sin pérdida, diferencia máxima 1 con pérdida.
- 🔄 **B6 — Web APIs:** módulos, promesas, timers, eventos, formularios, Canvas 2D y almacenamiento.
  - ✅ **B6.1 Formularios sin JavaScript:** campos de texto, contraseñas, casillas, radios, `select`, `textarea` y botones, con envío GET y POST.
  - ⏳ **B6.2 APIs que necesitan JavaScript** (depende de B4). EME está implementado para **Clear Key** (`org.w3.clearkey`, el sistema de claves abierto de la W3C): negociación, `MediaKeys`/`MediaKeySession`, petición de licencia `keyids` por `onmessage`, licencia con `keyStatuses` y claves guardadas. Widevine/PlayReady/FairPlay rechazan con `NotSupportedError` (son CDM propietarios con licencia y binarios de terceros); Spotify y Netflix no se reproducen aquí. Queda como opción de producto cargar un Widevine instalado por el usuario, y las claves aún no descifran nada: el vídeo (B6.4) solo reproduce contenido sin cifrar. Los `<script type="module">` ya se ejecutan (deferidos de hecho) y `nomodule` se ignora; el cargador registra el grafo, resuelve imports contra el módulo (no la página), cachea exports para ciclos y enlaza imports con enlaces y `export` de variables, funciones, default y listas; soporta también `export class` y `export async function`; une los inicializadores multilínea de `export const/let/var`; también enlaza destructuring de objeto exportado (`export const { a, b: c } = …`); también enlaza re-exports con nombre (`export { a as b } from …`); también enlaza `export * from`, imports multilínea y el import combinado de default más nombres (`import d, { a }`); `import('./x.js')` con ruta literal precarga el módulo y devuelve una promesa con su namespace; el módulo de entrada admite top-level `await` (se registra como arrow async), aunque un módulo dependiente con top-level await se rechaza porque el registro resuelve dependencias de forma síncrona. las peticiones cross-origin pasan por una comprobación CORS simple (`Access-Control-Allow-Origin` `*` u origen exacto), sin preflight todavía; `document.cookie` se conecta al jar real de `iron-net` (con `HttpOnly` oculto a JS) y las cabeceras de respuesta llegan a `Response.headers`/XHR (lectura del `Cookie` de la página y escritura vía el `Loader`), aunque aún no filtra `HttpOnly`/`SameSite` ni persiste entre sesiones; `fetch` y `XMLHttpRequest` ya existen para GET, POST, PUT, PATCH y DELETE con cuerpo, `content-type` y cabeceras propias (que `iron-net` escribe en la petición, reservándose `Host`, `Content-Length`, `Content-Type`, `Cookie` y `Connection`) (`Response.text/json/arrayBuffer`, `onload`/`onerror`, URLs relativas y `file://`), sin CORS, cookies, cabeceras propias ni streaming todavía.
  - 🔄 **B6.3 Canvas 2D:** ✅ trazados, degradados, recortes, transformaciones, texto, píxeles y PNG; ⏳ faltan líneas discontinuas, patrones, sombras y modos de mezcla.
  - 🔄 **B6.4 Vídeo:** ✅ VP9 perfil 0 propio (`iron-video`), WebM/MP4, `<video>` y MSE (`iron-media`); ⏳ faltan el sonido (depende del driver de audio de H16), otros códecs y comprobar la reproducción en YouTube.
  - 🔄 **B6.5 WebGL:** ✅ WebGL 1 por software con compilador GLSL propio (`iron-gl`); ⏳ falta WebGL 2.
  - ✅ **B6.6 WebAssembly:** motor propio (`iron-wasm`) con SIMD de 128 bits.
- 🔄 **B7 — Integración IRON OS:** backend de archivos, memoria, procesos, red, gráficos y entrada sobre APIs reales de IRON OS. No se declara integrado hasta que existan y estén probadas las capacidades requeridas.
  - ✅ **B7.1 Archivos, consola y red:** VFS, consola raw, sockets, DNS, entropía y reloj del kernel.
  - ✅ **B7.2 Gráficos y ratón:** `iron-browser --window` dibuja en `/dev/fb0` y lee `/dev/input/mice`. `tools/tests/test-iron-gui.sh` mueve el ratón de QEMU sobre un enlace, hace clic y comprueba las capturas en x86-64, x86-32 y AArch64; en x86 vuelve la consola de texto al salir.
  - ✅ **B7.3 Teclado gráfico en AArch64:** driver VirtIO de entrada genérico (ratón y teclado); el teclado usa el mismo decodificador que el PS/2 del PC y alimenta la consola. `tools/tests/test-iron-gui.sh` pulsa `b` (atrás) y `q` con el teclado emulado en las tres arquitecturas.
  - ⏳ **B7.4 Pantalla y ratón en hardware real** (PC físico).
- ⏳ **B8 — Seguridad y compatibilidad:** aislamiento de páginas, límites de recursos, pruebas de conformidad, estabilidad y compatibilidad progresiva.

### Reglas de integración

- El motor será independiente del sistema operativo; Linux será la plataforma inicial de desarrollo y pruebas.
- Mantener `apps/iron-browser/` fuera de `kernel`; exponer interfaces de plataforma explícitas y documentadas.
- No asumir ventanas, GPU, sockets, TLS, threads ni APIs gráficas en IRON OS antes de que existan.
- Dependencias externas sólo se aceptarán para utilidades no equivalentes a un motor web (por ejemplo, tooling de desarrollo); parser, DOM, CSS, VM y renderizador serán código propio.
- Cada fase tendrá tests focalizados y fixtures reproducibles. `tools/test-all.sh` seguirá reservado para hitos grandes del sistema operativo.
- Claude Code puede implementar las fases del extra siguiendo estas reglas; los cambios se revisan y se integran mediante commits, sin tocar el kernel por iniciativa propia.

## Uso objetivo: desarrollo y servidores

IRON OS se orienta primero a **desarrollo y servidores sin pantalla**, no a uso doméstico. En la práctica:

- **La consola es el puerto serie, la pantalla de texto con teclado (consola local de servidor) y, más adelante, SSH.** No hay escritorio gráfico ni ratón hasta la fase doméstica.
- **El hardware prioritario son las máquinas virtuales y los servidores:** QEMU/KVM, VPS en la nube y servidores x86-64 y AArch64. Los drivers primero son los virtio (red, disco, consola) y después NVMe/AHCI y NICs de servidor.
- **Funciones de servidor por delante:** red estable, SSH, almacenamiento fiable, procesos en segundo plano, logs, relojes precisos y contenedores.
- **Raspberry Pi y escritorio, después** (H15 y H16).

## Prioridades actuales

- **Prioridad actual: H7 → H9/H10 → H12.** El resultado prioritario es una plataforma real de desarrollo web; Docker y escritorio vienen después.
- **El cargador UEFI puede esperar hasta H14.** QEMU arranca por BIOS y no bloquea ningún hito. Pero es **obligatorio para la nube**: las VPS modernas (por ejemplo las AArch64 de Oracle Cloud) sólo arrancan por UEFI. Se hará antes de desplegar en una VPS real.
- ⏳ **Cargador UEFI propio (`bootloader/uefi/`):** escrito para x86-64 y AArch64, sin arrancar nunca. Falta probarlo en OVMF/AAVMF, una Secure Boot (no soportado). La consola de texto sobre el framebuffer está escrita en x86 (sin probar); falta la consola en AArch64 vía GOP.
- ⏳ **USB propio (x86-64):** xHCI con teclado y ratón HID de arranque escrito, nunca ejecutado (`tools/tests/test-usb-input.sh`). Un nivel de hubs USB 2. Faltan varios controladores, hubs encadenados, MSI, USB en x86-32/AArch64 y hardware real.
- ⏳ **Ethernet Intel gigabit (x86-64):** `kernel/src/e1000.rs` (8254x, 82574L y 82583V). En QEMU (commit 0481319) detectó una tarjeta `e1000` e inició DHCP; no se sabe si obtuvo concesión. El 82574L no se ha ejecutado nunca. `tools/tests/test-e1000.sh` (concesión y descarga HTTP) escrito, sin ejecutar.
  - **I225/I226 (no implementados):** solo se pudo leer la actualización de especificaciones del I225 (`cdrdv2.intel.com/v1/dl/getContent/621661`), que no da identificadores PCI ni registros. Haría falta el datasheet de Intel del I225/I226 con el mapa de registros y los descriptores; no se encontró publicado.
  - **I219 (no implementado, sin verificar en documentos):** es el MAC integrado en el chipset con un PHY aparte. Haría falta el datasheet del PCH (identificadores y registros del MAC) y el del PHY I219 (acceso por MDIO y arbitraje con el firmware de gestión). No se ha comprobado que la documentación pública baste.
  - **Realtek RTL8111/8168/8125 (no implementados, sin verificar en documentos):** haría falta el datasheet de registros de Realtek de cada familia (anillos, reinicio, PHY). No se ha comprobado que Realtek lo publique sin acuerdo de confidencialidad; sin él no se escribe el driver.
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

**Prueba (superada):** los 1.112.064 valores escalares codificados y decodificados contra `core` en UTF-8 y UTF-16, validación UTF-8 cotejada con `core` en todos los patrones de 1–3 bytes, y QEMU con `ñandú € 日本 😀`, borrado de caracteres anchos y un byte inválido en la terminal de las 4 arquitecturas (incluida ARMv7). Código: `kernel/src/text/` y `terminal.rs`. La consola gráfica con fuente propia queda para H16.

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

**Prueba (superada):** QEMU con 64 MiB, 128 MiB, 512 MiB y 6 GiB en las tres arquitecturas activas: frames únicos escritos y leídos por el mapa directo, doble liberación rechazada, `translate`, un `Vec` de 4–16 MiB que obliga a crecer al heap, `String` UTF-8 y `BTreeMap`, con todo devuelto al final. Comando `mem` en la terminal. `tools/tests/test-memory.sh`.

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

**Prueba (superada):** `tools/tests/test-interrupts.sh`. Timer, `uptime` y breakpoint que vuelve en las tres arquitecturas; page fault, opcode inválido, división por cero y double fault con pila rota diagnosticados en x86-64 y x86-32; data abort e instrucción indefinida en AArch64; AArch64 entrando en EL2.

### H4 — Scheduler ✅ (una CPU)
- Planificador round-robin preemptivo común (`kernel/src/sched.rs`): hilos del kernel con pila propia de 64 KiB, quantum de un tick (10 ms), `sleep_ms`, `yield_now`, `join`, salida al volver de la función, liberación diferida de pilas y un hilo `idle` que sólo corre cuando no hay nada más.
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
- Capa común `kernel/src/process.rs`: carga de ELF estáticos (ELF64 y ELF32, también PIE), pila inicial al estilo Linux (argv, envp, auxv con AT_RANDOM/AT_PLATFORM/AT_EXECFN), copia validada desde y hacia usuario, salida, muerte por fallo y registro de programas (`run <programa>`).
- Syscalls de Linux comunes (`linux.rs`): `read`, `write`, `writev`, `close`, `brk`, `mmap`/`mmap2` (solo `MAP_PRIVATE|MAP_ANONYMOUS` con permisos representables), `munmap`, `mprotect`, `madvise` (consejos no mutantes), `uname`, `fstat`/`fstatat`, `clock_gettime`(64), `getrandom`, `exit_group`… `MAP_SHARED`, archivos, `PROT_NONE` y permisos solo-escritura/solo-ejecución aún no se soportan. Cada arquitectura traduce su numeración.
- Por arquitectura:
  - x86-64: ring 3, `syscall`/`sysret`, TLS con `arch_prctl` (FS). El kernel sólo conserva los 4 MiB bajos (supervisor) y la mitad alta; usuario en `0x400000–0x7FFFFFFFF000`.
  - x86-32: ring 3, `int 0x80` con la numeración i386, TLS con `set_thread_area` (GDT y %gs), TSS.ESP0 por hilo. Reparto 2/2 GiB: usuario en `0x400000–0x80000000`, mapa directo en `0x80000000`, heap en `0xF0000000`.
  - AArch64: EL0, `svc`, TTBR0 por proceso y kernel/dispositivos en TTBR1; SP_EL0 y TPIDR_EL0 por excepción.
- Un fallo en modo usuario mata sólo al proceso (código 139 para fallos de memoria) y el kernel sigue.
- Los binarios de terceros (glibc, LGPL) sólo se usan en las pruebas como módulo Multiboot2; nunca forman parte de las imágenes de IRON OS.
- **Pendiente:** kernel en la mitad alta en x86-64/AArch64 (hoy usa los 2 MiB bajos / un bloque de 1 GiB sólo de supervisor), W^X del propio kernel y guard pages; señales y sincronización de procesos (H7); cargador dinámico (H7+); RAM por encima de 1792 MiB en x86-32 (highmem o PAE).

**Prueba (superada):** `tools/tests/test-user.sh`.
- Programas propios en ensamblador en las tres arquitecturas activas (AArch64 entrando en EL1 y en EL2): `write`, `uname`, `brk`, TLS, `exit_group(42)`, y un proceso que lee la dirección 0 y muere con 139 sin tumbar el kernel ni perder memoria.
- El mismo programa C con glibc estática **sin modificar** en x86-64 e i386: `printf` UTF-8, `malloc`, `uname`, TLS y código de salida 7.

### T — Terminal en un PC real ✅
Objetivo: grabar un USB, arrancar un PC de casa y tener la terminal de IRON OS en la pantalla con el teclado.
- **Consola local** (`kernel/src/pc.rs`, común a los dos kernels x86 y al Guardián):
  - Pantalla VGA de texto: UTF-8 convertido a CP437 (ñ, á, ¿, ¡), caracteres anchos en dos celdas, ANSI básico y cursor por hardware.
  - Teclado PS/2 (y USB vía la emulación legacy de la BIOS) en distribución española, con AltGr y tildes muertas; `keymap es|us` en la terminal.
  - COM1 sólo si existe un UART: sin puerto serie no entra basura.
- **El Guardián lee y escribe el disco por la BIOS** (int 13h desde modo protegido mediante un salto a modo real). Usa siempre el disco desde el que arrancó (USB, SATA, NVMe o IDE en modo legacy), así que nunca toca otro disco por error.
- `sudo tools/install-usb.sh /dev/sdX` graba `build/iron-disk.img`, el disco completo con Guardián y kernels.
- **Requisito:** arranque Legacy/CSM en la BIOS del PC. UEFI llega en H14.

**Prueba (superada):** `tools/tests/test-pc-console.py`. QEMU arranca desde un USB emulado (EHCI + usb-storage), sin disco ATA ni puerto serie, en x86-64 y en un Atom N270 de 32 bits. Se teclea por el teclado PS/2 y se lee la memoria de vídeo:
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
  - **Prueba (superada):** `tools/tests/test-guardian.py`.
    - Se crea la contraseña (sin eco, mínimo 6 caracteres) y arranca x86-64.
    - Con el kernel activo dañado en disco, arranca la copia protegida.
    - Una contraseña errónea se rechaza y `restore` repara el área del sistema.
    - El mismo disco en un Atom N270 arranca x86-32.
- **G2. Zona intocable (VirtIO-blk).** El driver reconoce el formato Guardian validando las tablas `IRONGRD1` y `IRONSYS1`; desde ese momento rechaza escrituras por sector y rangos de bytes que intersecten LBA 2048–34815, también desde root y antes de emitir E/S. La protección cubre escrituras directas, read-modify-write y write-back de la caché. `tools/tests/test-guardian-protection.py` arranca el kernel desde Guardian con una copia del mismo disco como VirtIO, intenta escribir dentro y cruzando el límite, y comprueba por hash que los 16 MiB no cambian. Prueba QEMU superada. Los futuros drivers ATA/AHCI/NVMe/USB deberán aplicar la misma política.
- **G3. Instantáneas.** Copias del sistema y de los datos que IRON OS no puede borrar; se restauran desde el Guardián. Prueba: se cifra o borra todo y se recupera.
  - ✅ **G3.1 Instantáneas en la zona protegida.** `snapshot create` / `snapshot` (lista) / `snapshot restore N` (verifica y lista lo que se sobrescribirá; con `confirm`, escribe) en el terminal de rescate. Guarda el área del sistema y las particiones MBR primarias y lógicas (desde LBA 63496) del disco de arranque. Cada una con su fecha. Dos ranuras: se sustituye la dañada o la más antigua, la cabecera se escribe al final y todo se verifica con SHA-256 antes de restaurar. Prueba QEMU: `tools/tests/test-guardian-snapshot.py`.
  - ⏳ **G3.2** En un disco con Guardian el kernel rechaza también las escrituras en LBA 0–2047 (MBR y Guardian). Escrito y compilado; falta ejecutar `test-guardian-protection.py`.
  - ⏳ **G3.3** Capacidad: unos 4 MiB comprimidos (LZ propio) por instantánea. Falta una región mayor protegida por el kernel; también otros discos.
- **G4. Guardián en ARM y desde USB protegido.** Raspberry Pi y Oracle (AArch64); medio con protección física de escritura.
- **Límite conocido:** un disco robado se puede leer; el cifrado llega más adelante.

### Base de H6/H7 — Consola por interrupciones ✅
- El scheduler puede bloquear un hilo hasta un evento (`wait_until` / `wake`), sin despertares perdidos.
- TTY común (`kernel/src/tty.rs`): los drivers meten la entrada desde su interrupción. La disciplina de línea edita (borrado UTF-8 por columnas, Ctrl-U, Ctrl-C, Ctrl-D) y hace el eco.
- `read(0)` de los procesos bloquea hasta tener una línea.
- Drivers por interrupción: teclado (IRQ 1) y COM1 (IRQ 4) por el PIC en x86-64 y x86-32; UART PL011 por el GIC en AArch64 (el número de interrupción sale del Device Tree).
- **Prueba (superada):**
  - `run lee` en las tres arquitecturas: se edita la línea, el programa recibe `hola ñaa!` y sale con 11.
  - `test-terminal.py` con ráfagas de entrada; destapó y corrigió una carrera del UART de ARM.

### H6 — VFS e initramfs ✅
- ✅ **H6.1 VFS:** árbol en memoria (tmpfs) con las reglas de rutas de Linux (`.`, `..`, enlaces simbólicos, errores iguales).
- ✅ **H6.2 Descriptores y llamadas:** tabla por proceso y `openat`, `read`/`write`, `lseek`, `getdents64`, `stat`, `mkdir`, `unlink`, `rename`, `chdir`, `dup`, `fcntl`… en x86-64, i386 y AArch64. `/dev/null`, `/dev/zero` y consola funcionan; `/dev/random`/`urandom` están creados pero sus lecturas devuelven `ENOSYS` hasta disponer de un CSPRNG.
- ✅ **H6.3 Initramfs:** cpio newc propio (empaquetado en `build.rs` desde `userland/rootfs/`, lector en `initramfs.rs`) dentro de cada kernel. Terminal con `ls [-a] [-l]`, `cat`, `cd` y `pwd`; el prompt muestra el directorio.
- ✅ **H6.4 Programas propios en Rust** en `/bin`:
  0. **Cargador nativo sin el límite de 512 KiB:** el MBR copia el kernel por encima de 1 MiB (`0x100000`), tanto en x86-64 como en x86-32 (el modo Guardian conserva la carga baja con `-D LOAD_LOW=1`).
     - ⏳ **Apagado y reinicio:** `reboot(2)`, `poweroff`/`reboot`, ACPI propio y PSCI. Compila; sin probar en QEMU ni en hardware. Límites: registros de apagado solo por E/S, `\_S5` literal; todos los procesos son uid 0; un fichero escrito en varias llamadas puede quedar a medias.
     - ⏳ **Máquinas UEFI reales:** framebuffer temprano, PAT, IOAPIC enmascarado y calibración sin PIT escritos y compilados, sin probar. Falta HPET, y write-combining en el mapeo de `/dev/fb0` de usuario.
     - ⏳ **Refuerzo del cargador:** escrito y ensamblado, sin probar en QEMU (reintentos, A20, E820, CRC-32 de la imagen, códigos de error, comprobaciones de la entrada x86-64, encadenado desde GRUB/Limine). Guardian y la entrada x86-32 ya comprueban A20 y la firma de arranque. El CRC no es arranque seguro.
  1. **`iron-rt` (`userland/iron-rt`):** runtime mínimo propio `#![no_std]` sin libc (`_start`, asignador sobre `brk`, syscalls en x86-64, x86-32 `int 0x80` y AArch64, salida limpia en pánico).
  2. **Binario multiorden `ironbox` (`userland/iron-box`):** `ls`, `cat`, `echo`, `pwd`, `mkdir`, `rmdir`, `rm`, `mv`, `ln`, `touch`, `stat`, `uname`, `true`, `false` en un único binario; `/bin/<orden>` y `/bin/busybox` son enlaces a `/bin/ironbox`.
  3. **Initramfs por arquitectura:** el común (`userland/rootfs/`) concatenado con el `initramfs-arch.pack` generado para cada arquitectura en `/bin`.
  4. **Ejecutar desde archivos:** `run` y la terminal buscan en `/bin` (o la ruta indicada) pasando `argv` y respetando el directorio de trabajo.
  5. **Pruebas:** tests unitarios en PC (`iron-core` e `iron-box`) y pruebas reales en QEMU en x86-64, x86-32 y AArch64 creando, listando, moviendo y borrando archivos.
  - **Fuera de H6, a H7:** `/proc`, montajes, redirecciones y tuberías, porque necesitan `fork`/`exec` y la IRON Shell.


### H7 — Procesos completos y terminal ✅
- ✅ **H7.1 Tuberías y `poll` reales:** `kernel/src/pipe.rs`, `pipe`/`pipe2`, `ioctl(FIONREAD)`, cierre automático por referencia (EOF/`EPIPE`), lectura/escritura bloqueante y no bloqueante, y `poll`/`ppoll` con espera real sobre tuberías y consola TTY.
- ✅ **H7.2.1 Procesos privados (`fork`/`execve`/`wait4`):** tabla padre/hijo/zombi (`getppid`, huérfanos y auto-reap), copia de espacios de direcciones, registros de usuario, herencia de descriptores, `mprotect`, carga `#!`, `WNOHANG`, `WUNTRACED` y `WCONTINUED`. `iron-check` valida aislamiento, `fork`/`execve`/tuberías, códigos de salida, `EFAULT` recuperable en `wait4`, shebang y cambios de estado; probado en QEMU x86-64, i386 y AArch64. `wait4` devuelve `rusage` con tiempo de CPU, `ru_maxrss` (pico residente en KiB), `ru_minflt` y `ru_majflt`; la carga de la imagen cuenta como major faults, `mmap`/`brk` como minor faults y `fork`/`execve` reinician el residente del hijo. `iron-check` comprueba que el hijo reporta CPU y memoria no nulos.
- ✅ **H7.2.2 Memoria compartida y `vfork`:** `vfork` comparte temporalmente el espacio de direcciones (`Arc`); el padre espera a que el hijo haga `execve` o termine. `iron-check` comprueba memoria compartida, `execve` y salida directa; validado en QEMU x86-64, i386 y AArch64. El wrapper de usuario evita ejecutar código de la pila del padre antes de que este pueda reanudar. `CLONE_VM` aislado está hecho; `CLONE_THREAD`, `CLONE_FILES` y el resto de flags compartidos pasan a H9.1.3 (`ENOSYS` hasta entonces).
- ✅ **H7.3.1 Grupos y sesiones:** `getpgid`, `getpgrp`, `setpgid`, `getsid` y `setsid` implementados y mapeados en x86-64, i386 y AArch64. `iron-check` valida PID, sesión, padre/hijo, cambios de grupo y restricciones entre sesiones en QEMU en las tres arquitecturas.
- ✅ **H7.3.2 Señales y job control:** `kill`, `tkill`/`tgkill`, `rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`, handlers, máscaras y acciones por defecto. Se validan `SIGTSTP` (`Ctrl-Z`), `SIGCONT` (`bg`/`fg`) y `SIGINT` (`Ctrl-C`) al grupo foreground, junto con la reanudación de syscalls, en QEMU x86-64, i386 y AArch64. `SA_SIGINFO` (`siginfo_t` y `ucontext_t` con los `gregs` de cada arquitectura) y `sigaltstack`/`SA_ONSTACK` (stack alternativo por proceso, `SS_ONSTACK` aproximado con una profundidad) están implementados; `iron-check` valida un handler de tres argumentos ejecutado sobre un stack alternativo de 16 KiB. Las señales dirigidas a hilos concretos siguen bloqueadas por `CLONE_THREAD` (H9.1.3).
- ✅ **H7.4.1 TTY de consola y subconjunto de `termios`:** modo canónico/raw, `TCGETS`/`TCSETS*`, `ICANON`, `ECHO`, `ECHOE`, `ISIG`, `O_NONBLOCK`, `VINTR`/`VQUIT` y foreground process group. En modo no canónico están implementadas y probadas las cuatro combinaciones `VMIN/VTIME`: inmediata, timeout desde entrada, mínimo de bytes y timeout interbyte. `tools/tests/test-job-control.sh` mide el timeout con `CLOCK_MONOTONIC` y valida las cuatro en QEMU x86-64, i386 y AArch64. También se implementan `ISTRIP`, `INLCR`, `IGNCR`, `IXON` (VSTART/VSTOP), `IXOFF`/`IUTF8` (aceptados), `ECHOK`, `ECHONL`, `ECHOCTL`, `ECHOKE`, `NOFLSH`, `IEXTEN` con `VLNEXT`, y `OPOST`/`ONLCR`/`OCRNL`/`ONOCR`/`ONLRET` con seguimiento de columna en la salida de consola; hay pruebas unitarias y `iron-check` verifica que las opciones nuevas hacen round-trip por `TCSETS`/`TCGETS`.
- ✅ **H7.4.2 — PTY Unix98:** `/dev/ptmx` y `/dev/pts/N`, `posix_openpt`/`grantpt`/`unlockpt`, terminal de control (`TIOCSCTTY`), grupo foreground, `termios` y tamaño de ventana independientes por PTY, lectura/escritura bidireccional y `poll`. `iron-check` cubre el ciclo completo en QEMU x86-64, i386 y AArch64. Comparte con la consola las opciones de entrada, edición y eco; la post-transformación de salida `OPOST` se aplica a las escrituras de la consola.
- ✅ **H7.5 IRON Shell y cargador dinámico (`PT_INTERP`):** `iron-shell` de usuario en Rust, publicada como `/bin/sh` y `/bin/shell`. En QEMU x86-64/i386/AArch64 se validan `PATH`, `cd`, `export`, tuberías, redirecciones, `jobs`, `bg`/`fg`, `sh fichero` y `source fichero`. El parser acepta comillas simples y dobles, escapes, expansión de `$VAR`, `${VAR}`, `$?`, `$$`, `$#`, `$0`–`$9`, `$@` y `$*` (con división de campos solo fuera de comillas) y listas separadas por `;`, `&&` y `||`, con el estado de salida de cada comando. Los scripts se limitan a 64 KiB y UTF-8. El parser es multilínea (prompt de continuación `> `) e implementa control de flujo: `if`/`elif`/`else`/`fi`, `while`/`until`/`do`/`done`, `for`/`in`/`do`/`done`, `case`/`in`/`esac` con patrones `*`, `?` y clases, `break` y `continue`; los scripts se parsean completos antes de ejecutarse. La expansión, las listas y el control de flujo se validan con `tools/tests/test-job-control.sh` en QEMU x86-64, i386 y AArch64. Tiene también funciones, aritmética, arrays, `sh -c` y un editor de línea con historial, autocompletado y colores (faltan `declare -A`, `=~`, `select` y `getopts`). La transferencia inicial `PT_INTERP` se coordina con H9.2; el cargador dinámico completo sigue allí.
- ✅ **H7.7 Herramientas:** 99 comandos propios en `/bin` con nombre en español y de Linux (tabla en `userland/iron-box/src/names.rs`), y `traer`/`curl`, `conectar`/`ssh` e `instalar`/`pkg` en `userland/iron-nettools`. En x86-64, `tools/tests/test-tools.sh` los prueba dentro del sistema junto con el `curl` y el OpenSSH del host instalados desde un repositorio firmado, y `tools/tests/test-shells.sh` ejecuta sin modificar `bash`, `zsh` y `fish`, también de forma interactiva; `bash` se ha probado además en x86-32 y AArch64. Lo instalado sobrevive a un reinicio en x86-64 con el disco montado con `mount-ext2`. ⏳ Faltan el montaje automático al arrancar y la persistencia en x86-32 y AArch64.
- ✅ **H7.6 Sandbox por programa (nivel 2):** política declarada por programa en `/etc/iron/sandbox.conf` (prefijos de lectura y escritura, `network`, `devices`, `spawn`, `exec`, `signals`). El despachador la aplica antes de tocar memoria de usuario o el árbol de ficheros: los caminos se normalizan (`..` colapsado) y todo lo no declarado devuelve `EPERM`. Un programa sin sección sigue sin restricciones. Ocho pruebas unitarias en `sandbox.rs`. ⏳ No incluye vista privada de ficheros/procesos ni lista blanca de syscalls individuales.


**Prueba:** `tools/tests/test-job-control.sh` construye y ejecuta QEMU en x86-64, i386 y AArch64; comprueba `Ctrl-Z/jobs/bg/fg/Ctrl-C`, reanudación del shell, `sh fichero`, `source fichero` y los cuatro modos `VMIN/VTIME` (incluido un timeout medido con `CLOCK_MONOTONIC`). `iron-check` también valida `fork`/`execve`, `vfork`, procesos, señales, grupos/sesiones, PTY y tuberías en las tres arquitecturas. El mismo script valida `SA_SIGINFO`/altstack, la contabilidad de `rusage` y el control de flujo de la shell (`if`, `elif`, `for`, `case`, `while`, `until`, `break`, `continue`, multilínea y scripts); con esto H7 queda cerrado. Las señales dirigidas a hilos y los flags compartidos de `clone` siguen en H9.1.3, y el cargador dinámico completo en H9.2. `PT_INTERP` se coordina con H9.

### H8 — Almacenamiento ✅

- ✅ **H8.1 — VirtIO-blk:** driver PCI legacy, negociación de features, virtqueue DMA de 256 descriptores, lectura/escritura por sectores, `FLUSH` y E/S por byte con read-modify-write.
- ✅ **H8.2 — ext2 base:** bloques de 1/2/4 KiB, grupos, inodos, directorios lineales, bloques directos y hasta triple indirecto; asignación de inodos/bloques y contadores de grupo/superbloque.
- ✅ **H8.3 — Caché de bloques:** LRU write-back de 16 páginas de 4 KiB, expulsión dirty, `FLUSH` y contadores de hits/misses/writebacks.
- ✅ **H8.4 — Importación a `/mnt`:** importa directorios, archivos y symlinks desde ext2 a `/mnt` al montar; desde H8.6 esa importación alimenta un montaje vivo, y `sync-ext2` queda como pasada completa explícita.
- ✅ **H8.5 — Mutaciones persistentes:** `sync_vfs_files` propaga borrados, renombrados, truncados/reemplazos, directorios vacíos y symlinks rápidos y con bloques. La liberación recursiva recupera bloques directos, indirectos, dobles y triples, inodos y contadores de grupo/superbloque. La prueba QEMU encoge un archivo de 100 KiB a 1 KiB, borra `/created.txt`, mueve `/app/bin/node`, elimina `/app/bin`, crea dos symlinks (uno inline y otro block-backed), reinicia y verifica los resultados; `e2fsck -fn` pasa sin inconsistencias.
- ✅ **H8.6 — Montaje VFS en vivo:** `mount-ext2` deja `/mnt` vivo: el hilo `ext2-sync` compara la VFS con su última instantánea cada 200 ms y escribe solo lo que cambió (alta, reemplazo, cambio de tipo, renombrados, directorios anidados, symlinks y borrados de más profundo a más superficial). Cada archivo pasa por un journal de redo de una ranura (`.iron-journal`, 64 bloques): payload, cabecera confirmada con CRC, aplicación y checkpoint, de modo que un corte antes del commit deja la versión anterior y uno posterior se reproduce al montar. `sync-ext2` sigue disponible como pasada completa. Pruebas: `tools/tests/test-ext2-live.sh` (montaje y reinicio), `tools/tests/test-ext2-stress.sh` (tres escritores concurrentes sobre 24 archivos) y `tools/tests/test-ext2-crash.sh` (SIGKILL a mitad de escritura, replay y `e2fsck -fn`). Límites: el journal tiene una ranura y cubre archivos de hasta 61 KiB con bloques de 1 KiB (los mayores se escriben directo), los borrados no se registran y el sondeo es por temporizador, no por notificaciones de mutación.
- ✅ **H8.7 — Cobertura de almacenamiento ampliada:** montaje desde particiones MBR y GPT (`locate_filesystem` + `gpt_first_partition`, `tools/tests/test-ext2-part.sh`), volúmenes multigrupo (32 grupos de 1 MiB, archivo de 2,5 MiB con doble indirecto, `tools/tests/test-ext2-multigroup.sh`), pruebas concurrentes y de estrés (H8.6) y tres backends detrás de un despachador común (`block.rs`): VirtIO, AHCI (`ahci.rs`, sondeo de puerto, PRDT de una entrada, `IDENTIFY`/`READ DMA EXT`/`WRITE DMA EXT`/`FLUSH`) y NVMe (`nvme.rs`, colas admin y de E/S, `Identify`, `Create CQ/SQ`, fase de finalización, `Read`/`Write`/`Flush`). El descriptor PCI (`pci.rs`) es propio y la política de Guardian (zona LBA 2048–34815) se aplica ahora una sola vez en `block.rs`, así que también cubre AHCI y NVMe; `tools/tests/test-guardian-protection.py` la verifica en los tres. Pruebas: `tools/tests/test-ext2-ahci.sh` y `tools/tests/test-ext2-nvme.sh` montan el mismo volumen ext2, escriben, reinician y pasan `e2fsck -fn` sin VirtIO presente.
- ✅ **H8.8 — ext4 (extents):** el mismo driver monta volúmenes con `extent` y `flex_bg`. Mapea bloques recorriendo el árbol de extents (índices y hojas, profundidad arbitraria) y al escribir asigna bloques que extienden el extent anterior si son contiguos o insertan uno nuevo en orden; cuando la raíz del inodo se llena (cuatro entradas) la convierte en un bloque hoja y la sustituye por un índice de profundidad 1. La liberación recorre el árbol, libera los bloques de datos y los nodos, y deja una raíz vacía. Los inodos nuevos nacen con `EXT4_EXTENTS_FL`. Las features `64bit`, `metadata_csum`, `has_journal`, `dir_index` y `uninit_bg` se añaden en H8.9. Prueba: `tools/tests/test-ext4.sh`, con 100 huecos de un bloque que obligan a un `big.bin` de 20 KiB a quedar partido en 20 extents (raíz convertida en hoja, verificado con `debugfs`), reinicio con contenido idéntico y `e2fsck -fn` limpio.

**Pruebas:** `tools/tests/test-storage.sh` valida persistencia del driver VirtIO. `tools/tests/test-ext2.sh` cubre asignación/liberación, caché, importación/sync, borrados, renombrados, truncado, reinicio y `e2fsck -fn`. `tools/tests/test-ext2-live.sh` monta en vivo, escribe, renombra, anida y enlaza sin `sync-ext2`, reinicia y comprueba el contenido. `tools/tests/test-ext2-crash.sh` mata la máquina a mitad de escritura y valida el replay del journal. `tools/tests/test-ext2-part.sh` monta el volumen desde una partición GPT y otra MBR. `tools/tests/test-ext2-stress.sh` escribe 24 archivos desde tres hilos concurrentes. `tools/tests/test-ext2-multigroup.sh` ejercita 32 grupos con un archivo de 2,5 MiB. `tools/tests/test-ext2-ahci.sh` y `tools/tests/test-ext2-nvme.sh` repiten el montaje vivo sobre el mismo volumen ext2 con controladora AHCI (sin VirtIO) y con NVMe. `tools/tests/test-ext4.sh` hace lo mismo sobre ext4 con extents y espacio fragmentado a propósito. `tools/tests/test-guardian-protection.py` acepta `IRON_GUARDIAN_DEVICE=virtio|ahci|nvme` y comprueba en los tres que el kernel no puede escribir en la zona protegida. Pasan en QEMU x86-64, junto con `tools/tests/test-ext4-default.sh`, `tools/tests/test-ext4-index.sh`, `tools/tests/test-ext4-journal.sh` y `tools/tests/test-ext4-crash.sh`, que cubren el ext4 por defecto, los directorios indexados, el replay jbd2 y el crash sobre ext4. `tools/tests/test-ext2-blocksizes.sh` repite el montaje vivo con bloques de 2 y 4 KiB, `tools/tests/test-ext4.sh` acepta `IRON_DEVICE=virtio|ahci|nvme` y `IRON_BLOCK_SIZE`, y `tools/tests/test-ext4-sparse.sh` cubre huecos, extents sin escribir y árboles de extents que se dividen.

- ✅ **H8.9 — Cerrar los huecos de ext4 y de los drivers.** Hecho: volúmenes de 2 y 4 KiB de bloque (`tools/tests/test-ext2-blocksizes.sh`), ext4 montado también sobre AHCI y NVMe y con 4 KiB (`tools/tests/test-ext4.sh` con `IRON_DEVICE`/`IRON_BLOCK_SIZE`), lectura de huecos y de extents sin escribir como ceros (antes un archivo sparse rompía la importación y un extent `unwritten` devolvía datos viejos), y crecimiento real del árbol de extents: la raíz de cuatro entradas pasa a hoja, la hoja llena se divide en dos y la raíz se convierte en índice (hasta profundidad 2). Prueba: `tools/tests/test-ext4-sparse.sh`, que escribe 120 KiB en un volumen partido en islas de un bloque, obtiene 120 extents con bloque de árbol, lee dos archivos sparse y reinicia con `e2fsck -fn` limpio. Completado: `64bit` (descriptores de 64 B y mitades altas), `metadata_csum`/`metadata_csum_seed` (CRC-32C sin inversión final en superbloque, descriptores de grupo, inodos, bitmaps, bloques de extent y de directorio, con cola `ext4_dir_entry_tail`), `uninit_bg` (los grupos con bitmap o tabla de inodos sin inicializar se materializan antes de usarlos), `dir_index` (el primer cambio linealiza el htree y limpia `EXT4_INDEX_FL`), `has_journal` (replay jbd2 de descriptor/commit/revoke al montar, con tags de 8 B y campos big-endian; un journal limpio solo limpia `RECOVER`) y `orphan_file` aceptado. La E/S usa un comando por cada 4 KiB alineado en VirtIO, AHCI (PRDT de hasta 8 sectores) y NVMe (PRP de hasta 8 bloques), con contadores de lecturas, escrituras, bytes, flushes, errores y reintentos (`disk-stats`) y un reintento único ante error (`disk-error-test`). Pruebas nuevas: `tools/tests/test-ext4-default.sh` (features por defecto de `mke2fs`, métricas, error de rango, reinicio y `e2fsck`), `tools/tests/test-ext4-index.sh` (htree de 220 entradas linealizado al primer cambio), `tools/tests/test-ext4-journal.sh` (transacción jbd2 fabricada y replay) y `tools/tests/test-ext4-crash.sh` (SIGKILL a mitad de escritura sobre ext4). Límites: journal externo, `bigalloc`, `inline_data`, `encrypt`, `casefold`, `verity`, checksums de journal y volúmenes de más de 2^32 bloques se rechazan; el montaje vivo sigue usando `.iron-journal`, no transacciones jbd2.

### G2 — Guardian intocable ✅
La política de escritura sobre la región Guardian (LBA 2048–34815) vive en el despachador `block.rs`: cualquier backend (VirtIO, AHCI o NVMe) la aplica, también en operaciones por bytes, read-modify-write y write-back de caché. `tools/tests/test-guardian-protection.py` intenta escrituras dentro y cruzando el límite y verifica que el hash de los 16 MiB protegidos no cambia; con `IRON_GUARDIAN_DEVICE` se ejecuta contra los tres drivers. Validado en QEMU.

### H9 — Node.js y plataforma de desarrollo web 🔄

**Resultado final exigido:** arrancar IRON OS, instalar dependencias desde npm, crear proyectos, desarrollar, compilar y servir aplicaciones web reales desde IRON OS. No basta con que `node --version` funcione. La compatibilidad se medirá con versiones concretas de los frameworks y sus dependencias; no se prometerá compatibilidad universal con todo npm ni con todos los módulos nativos.

#### H9.1 — ABI y sincronización de procesos/hilos
- 🔄 **H9.1.1 — Futex:** `FUTEX_WAIT`/`WAIT_BITSET` (con `FUTEX_CLOCK_REALTIME`), `WAKE`/`WAKE_BITSET` con máscara y límite, `REQUEUE`/`CMP_REQUEUE`, timeouts absolutos y clave compartida por página física; los privados se indexan por TGID. Avance 2026-12-08: glibc real usa estas operaciones para mutex, variable de condición y `pthread_join` en QEMU x86-64 (`tools/tests/test-h9-glibc.sh`). Pendiente: `FUTEX_WAKE_OP` y `FUTEX_LOCK_PI`/`UNLOCK_PI` (prioridad heredada).
- 🔄 **H9.1.2 — `mmap` privado de archivos:** copia el contenido de VFS a páginas privadas y rellena con ceros el resto. Avance 2026-12-08: `PROT_NONE` (guard pages) en `mmap`/`mprotect` con bit Present limpio en x86-64/x86-32/AArch64; `MAP_SHARED` anónimo aceptado como fallback privado; `MAP_FIXED` ya implementado; `set_robust_list`/`rseq` devuelven 0 (stubs). Avance 2026-12-08: `user_mapped` distingue «mapeado» de «presente», así que una reserva `mmap(PROT_NONE)` se puede `mprotect` después (es lo que hace glibc al reservar pilas de 8 MiB) y `madvise` acepta los consejos (`DONTNEED`, `NOHUGEPAGE`, …) y `MADV_GUARD_INSTALL`/`MADV_GUARD_REMOVE` (102/103). Pendiente: `MAP_SHARED` con archivo, copy-on-write y el conjunto completo de permisos/mapas que necesita V8.
- 🔄 **H9.1.3 — Threads POSIX:** `clone` acepta `CLONE_VM|CLONE_THREAD|CLONE_SIGHAND|CLONE_FS|CLONE_FILES|CLONE_SYSVSEM` con pila y TLS (`CLONE_SETTLS`), comparte el espacio de direcciones con contador de referencias, y separa TID de TGID: `getpid` devuelve el grupo y `gettid` el hilo. `exit` termina solo el hilo que llama, `exit_group` y las señales fatales terminan el grupo, `tkill`/`tgkill` apuntan a un hilo concreto y `kill(pid)` al líder, y el futex privado se indexa por TGID para que los hilos compartan esperas. `CLONE_CHILD_CLEARTID` limpia el TID y despierta el futex de `pthread_join`; `sched_yield` está implementado. `iron-check` crea un hilo real (memoria compartida, TID distinto, TGID común, join por `clear_child_tid`) y el marcador `THREAD-CLONE-OK` pasa en QEMU x86-64, i386 y AArch64. Limitaciones: la tabla de descriptores ahora se comparte cuando `CLONE_FILES` está activo (`Arc<SpinLock<Files>>`); `CLONE_FS` (cwd) sigue siendo copia por hilo. Las disposiciones de señales se copian al crear el hilo (no se comparten cambios posteriores a `sigaction`), y el líder se reporta a `wait4` en cuanto sale aunque queden hilos. `set_robust_list`/`rseq` devuelven 0. Validación real (2026-12-08): `tests/linux/glibc-threads.c` crea 4 hilos con la pila por defecto de glibc (8 MiB), mutex, variable de condición, TLS por hilo, `pthread_join` y `cond_timedwait`. El join exigía despertar también la clave **compartida** del futex (Linux lo hace con `FLAGS_SHARED`), porque glibc espera el `clear_child_tid` con `FUTEX_WAIT_BITSET|CLOCK_REALTIME` sin `PRIVATE`; `tools/tests/test-h9-glibc.sh` lo comprueba en QEMU x86-64. TLS ELF completo sigue en H9.2.2.

#### H9.2 — ELF dinámico y entorno glibc
- ✅ **H9.2.1 — Primera transferencia `PT_INTERP` (x86-64):** el parser valida el intérprete ELF (ruta absoluta, terminación NUL, longitud y unicidad); el cargador mapea el ejecutable principal y un intérprete `ET_DYN` en el mismo espacio de usuario, entrega `AT_BASE`, `AT_ENTRY` y los datos `AT_PHDR` del ejecutable, y comienza por la entrada del intérprete. `tools/tests/test-dynamic-elf.sh` verifica en QEMU una PIE con un intérprete mínimo propio y confirma que éste transfiere el control al programa. Esto prueba el contrato inicial de arranque, no la compatibilidad con glibc.
- ✅ **H9.2.2 — ELF dinámico real (x86-64):** el `ld-linux` del host carga y relocaliza una PIE enlazada contra `libc.so.6` y ejecuta `printf`/`malloc`/`free` (`tests/linux/hello-dyn.c`, pasado como módulo GRUB en `/bin` con `--dynamic-linker=/bin/ld-linux-x86-64.so.2` y `-rpath,/bin`). `tools/tests/test-h9-glibc.sh` comprueba la salida y `[exit code 5]` en QEMU. Avance 2026-12-08: el mismo arnés enlaza `glibc-threads.c` contra `libc.so.6` y el loader real inicializa TLS/DTV por hilo; los 4 pthreads con mutex, condvar, TLS, join y timedwait pasan también en dinámico. Pendiente: `dlopen` de bibliotecas adicionales y cadenas de `DT_NEEDED` más allá de `libc.so.6`.
- ✅ **H9.2.3 — Entorno glibc:** árbol `/lib`, `/lib64`, `/usr/lib`, configuración del loader, enlaces simbólicos, syscalls y prueba de un binario C dinámico con pthreads sin recompilar para IRON. Avance 2026-12-08: x86-64 habilita AVX (CR4.OSXSAVE + XCR0 = x87|SSE|AVX) en `enable_sse`, con lo que un glibc estático del host (compilado con AVX) ejecuta `printf`/`malloc`/`uname`/TLS/archivos/pipes/fork en QEMU; el marcador completo de `tools/tests/test-user.sh` (glibc) pasa en x86-64. Avance 2026-12-08: glibc estático **y dinámico** con 4 pthreads, mutex, condvar, TLS y join pasan en QEMU (en dinámico, TLS/DTV los monta `ld-linux`). El arnés comprueba además el entorno de loader real: intérprete en su ruta estándar `/lib64/ld-linux-x86-64.so.2` y `libc.so.6` hallada por la búsqueda por defecto del loader (`/lib`, `/usr/lib` y multiarch provistos como enlaces a `/bin`), sin `rpath` en el programa. Límites: glibc es solo de prueba, el árbol `/lib*` lo provisiona el arnés (no se envía en las imágenes) y no hay `ld.so.cache` ni `dlopen` de bibliotecas adicionales.

#### H9.3 — APIs Linux para runtimes modernos
- ✅ **H9.3.1 — `epoll`:** `epoll_create1`, `epoll_ctl`, `epoll_pwait` con máscara nula y `epoll_wait`: modos level-triggered, edge-triggered y one-shot comprobados por `iron-check` en QEMU x86-64/i386. Limitaciones conocidas: máscara temporal en `epoll_pwait` devuelve `ENOSYS`, epoll anidado no está soportado y `EPOLLET` usa una época global que puede producir avisos espurios por actividad en otros descriptores. `timerfd` ya está integrado en `poll`/`epoll` (H9.3.3); `signalfd` sigue pendiente.
- ✅ **H9.3.2 — Relojes:** `clock_gettime`/`clock_gettime64` (MONOTONIC, REALTIME desde el RTC y BOOTTIME), `clock_getres`, `gettimeofday` y sus variantes i386 de 64 bits, con pruebas unitarias. La validación de runtime sigue limitada a `iron-check`.
- 🔄 **H9.3.3 — Timers y señales de fd:** `nanosleep` y `clock_nanosleep` (reloj MONOTONIC/REALTIME/BOOTTIME, `TIMER_ABSTIME`, validación de `timespec`), y `timerfd_create`/`timerfd_settime`/`timerfd_gettime` con lectura bloqueante, `TFD_NONBLOCK` y aviso a `poll`/`epoll`, en x86-64, i386 (incluidas las entradas `time64`, cuyo `itimerspec` de 16 bytes por campo se leía mal hasta el 2026-12-08) y AArch64. `signalfd4` sigue pendiente.
- 🔄 **H9.3.4 — Entropía:** ChaCha20 sembrado desde virtio-rng respalda `getrandom` sin `GRND_INSECURE`, `/dev/random` y `/dev/urandom`; sin semilla esas rutas devuelven `ENOSYS` en vez de bytes predecibles. `GRND_INSECURE` sigue usando el xorshift por proceso. Faltan bloqueo hasta disponer de semilla, reseeding y pruebas estadísticas.
- ⏳ `ioctl`, `fcntl`, `stat`, `procfs` mínimo y límites de recursos que exijan Node/glibc.
- ⏳ JIT de V8: permisos de memoria, transiciones W^X y caché de instrucciones por arquitectura.

#### H9.4 — SMP y estabilidad
- ⏳ **H9.4.1 — SMP seguro:** CPUs secundarias, APIC/GIC, scheduler por CPU, locks/atomics, TLB shootdown y pruebas de estrés. Primero estabilidad uniprocesador con pthreads; multicore después.

#### H9.5 — Node.js + V8
- 🔄 **H9.5.1 — Runtime Node/V8:** primer contacto 2026-12-08 con el `node` v26.13.1 del host (57 MB) y sus 42 bibliotecas pasadas como módulos junto a `ld-linux`: el binario arranca y responde `node --version` (`v26.13.1`, salida 0) con `getrandom` sembrado por virtio-rng, que es lo que V8 exige antes de crear su `Isolate` (`uv_random`). `tests/linux/provision-libs.c` crea el árbol `/lib64`, `/lib`, `/lib/x86_64-linux-gnu` y `/usr/lib` enlazando todo `/bin/*.so*` (41 bibliotecas en la prueba). La inicialización de V8 (`Isolate::Initialize`) todavía falla: con JIT, `#GP` con código de error 0x1A en el `int3/ud2` de aborto; con `--jitless`, `#PF` de escritura no presente dentro de su code range. Siguiente: identificar esa transición de permisos/retorno a usuario y validar `node -e`. x86-32 no es objetivo para Node moderno salvo soporte viable upstream; AArch64 después.
- **Avance 2026-12-23 (x86-64):** con `-cpu max` (el glibc del host usa AVX) `tools/tests/test-h9-node.sh` pasa: V8 inicializa con JIT y ejecuta JavaScript, fs, timers, crypto, streams/zlib, WebAssembly y `worker_threads` en QEMU; el fallo anterior de `Isolate::Initialize` ya no se reproduce. Bloqueos medidos, en orden: `socketpair` (`child_process` da `ENOSYS`), sockets de loopback sin tarjeta de red (`ENETDOWN`), `getrusage`/`sysinfo`, `/proc` (`process.memoryUsage`, `os.cpus`), `/etc/passwd` (`os.userInfo`) e `inotify` (`fs.watch`). i386 sin Node moderno; AArch64 sin binario `node` local. Después: `getrusage` (probado en QEMU en las tres arquitecturas), `socketpair` y `sysinfo` (compilan en las tres; sin ejecutar). También, compilado en las tres y sin ejecutar: `SCM_RIGHTS` en `socketpair`, `/proc` (`meminfo`, `uptime`, `cpuinfo`, `stat`, `self/{stat,statm,status,fd/N}`) y `/etc/passwd`/`group`. Falta `inotify`. Después, compilado en las tres y sin ejecutar: contabilidad real de CPU, `/proc/self/maps`, `stat`/`access`/`open` coherentes en `/proc`, `send`/`recv` en `socketpair` (también en el sandbox sin red) y arreglo de la reserva anticipada en x86-32/AArch64. Más tarde, en el mismo estado: `inotify` sobre el árbol en RAM, `/proc/<pid>`, `chdir` en `/proc`, tiempos de hijos e hilos terminados y `btime`.
- **Avance 2026-12-24 (x86-64):** `tests/linux/node-real.js` pasa 18 de 18 dentro de IRON OS con Node v26.15.0: HTTP, sockets Unix y UDP, `child_process`, `fork`, `cluster`, `worker_threads`, `fs` (promesas, streams, `watch`), ESM, TypeScript, SQLite, criptografía, señales, `node --test` y npm.
- ⏳ Falta: `io_uring`, `pidfd`, `clone3` y varios procesadores. i386 no tiene Node moderno y AArch64 está sin probar.

#### H9.6 — npm y herramientas de desarrollo
- 🔄 **H9.6.1 — npm y toolchain JS:** npm 12 ejecuta `--version`, `pack`, `install --offline` y `run` con binarios de paquete, y Node ejecuta TypeScript. `npm ping` llega al registro público. Faltan instalar desde él, npx, lockfiles y caché, esbuild/SWC y módulos nativos (`node-gyp`, C/C++, Python y headers).

#### H9.7 — Frameworks y aplicaciones web
- ⏳ **H9.7.1 — Frameworks web:** Vite/HMR, Astro (`dev`, `build`, `preview`), React, Express, Next.js (App Router/SSR/API/producción) y Tailwind CSS.

**Pruebas de aceptación H9:**
1. `node --version` y `npm --version` ejecutan en IRON OS.
2. `npm install` descarga e instala dependencias reales.
3. Vite levanta una web accesible desde otro equipo y compila producción.
4. Astro crea, ejecuta y construye una web estática.
5. Express sirve una API HTTP y maneja varias conexiones.
6. React compila y funciona en navegador externo.
7. Next.js ejecuta SSR y genera build de producción.
8. TypeScript compila un proyecto real.
9. Reinicios, carga concurrente y pruebas prolongadas no corrompen almacenamiento ni bloquean el sistema.

**Dependencia de H10:** el runtime y los frameworks locales se validan primero sin red; la instalación npm y el acceso externo se certifican después de TCP/IP, DNS y TLS. H9 no se cierra hasta completar la matriz anterior en la arquitectura objetivo x86-64.

#### Lo que falta para cerrar H9
- Ejecutar en QEMU lo escrito solo compilado: `socketpair`, `SCM_RIGHTS`, inotify, `/proc`, CPU por proceso (`tools/tests/test-job-control.sh`).
- `FUTEX_WAKE_OP` y futex PI; `CLONE_FS` y disposiciones de señal compartidas entre hilos; `robust_list`/`rseq` reales.
- `mmap` `MAP_SHARED` de fichero y copy-on-write; transiciones W^X y caché de instrucciones para el JIT de V8.
- `signalfd4`, máscara temporal en `epoll_pwait`, epoll anidado; `getrandom` que bloquee hasta tener semilla.
- `dlopen` y cadenas `DT_NEEDED` más allá de `libc.so.6`.
- `node --version` y las pruebas de H9.5.1 dentro de IRON OS, con `node` y sus bibliotecas en la imagen; después npm (H9.6) y los frameworks (H9.7).
- SMP (H9.4).

### H10 — Red y TLS 🔄
- ✅ **H10.1 VirtIO común y virtio-net:** transporte legacy PCI (x86) y MMIO (AArch64), virtqueues con DMA y driver de red por sondeo desde un hilo del kernel (`kernel/src/virtio.rs`, `net.rs`).
- ✅ **H10.2 Pila IPv4 propia:** Ethernet, ARP, IPv4, ICMP echo, UDP y TCP cliente (retransmisión con RTO exponencial, ventana, FIN/RST, cierre en segundo plano), DHCP con respaldo estático de QEMU y `/etc/resolv.conf`.
- ✅ **H10.3 Sockets cliente:** `socket`, `connect`, `sendto`, `recvfrom`, `shutdown`, `getsockname`, `getpeername`, `getsockopt(SO_ERROR)`, `read`/`write` y `poll`/`epoll` sobre sockets, en x86-64, i386 y AArch64.
- ✅ **H10.4 Entropía y reloj:** CSPRNG ChaCha20 sembrado desde virtio-rng para `getrandom` y `/dev/urandom` (sin semilla siguen fallando); `CLOCK_REALTIME` desde el RTC CMOS (x86) o PL031 (AArch64).
- ✅ **H10.5 Prueba real:** `tools/tests/test-iron-net.sh` arranca QEMU con red y abre una web HTTPS con el navegador de IRON OS en las tres arquitecturas.
- ✅ **H10.6 Servidor y resto del ABI:** `bind`/`listen`/`accept4` (SYN pasivo con `SynReceived`, SYN-ACK, cola de aceptación con backlog, RST a puerto cerrado), `bind` UDP, loopback TCP/UDP por 127.0.0.1 (las tramas se reinyectan en la misma pila de entrada), `sendmsg`/`recvmsg` con iovecs y `MSG_DONTWAIT`, recepción TCP fuera de orden (buffer acotado a 64 segmentos/ventana, ACK del hueco y entrega en orden al cerrarse, con 7 tests unitarios), fast retransmit al tercer ACK duplicado y SACK. **IPv6:** direcciones de 128 bits, cabecera IPv6 con pseudo-cabecera, ICMPv6 echo por `::1`, TCP y UDP sobre el tipo `Addr` con familia por socket, `sockaddr_in6` en la ABI (`AF_INET6`, 28 bytes), `SO_DOMAIN` real y conflicto de puertos por familia; el loopback IPv6 se reinyecta igual que el de IPv4. **Interrupciones:** el vector PCI legacy (INTx) y la SPI del GIC en AArch64 despiertan al hilo de red por el canal del planificador, con enmascarado de la línea level-triggered en el ISR y rearme tras `poll()`; el sondeo (2 ms sin IRQ, 20 ms con IRQ) queda como red de seguridad. Dos fallos provocaban tormentas de interrupciones y están corregidos: el número de IRQ se publica **antes** de desenmascarar, y el GIC se deshabilita escribiendo en `ICENABLER` (0x180), no poniendo un 0 en `ISENABLER`. Prueba real `tools/tests/test-net-server.sh`: un programa glibc estático crea un listener en 127.0.0.1:45678, conecta, acepta, intercambia ping/pong (también con iovecs), recibe un datagrama UDP y repite listener/`connect`/`accept`/UDP sobre `[::1]` (puertos 45680/45681); también comprueba `accept4` no bloqueante sin conexión (`EAGAIN`), `connect` a puerto cerrado (`ECONNREFUSED`), `bind` duplicado (`EADDRINUSE`) y el rechazo de mezclar familias. Pasó en QEMU x86-64 y x86-32 con interrupciones activas (`NET-SERVER-OK tcp=127.0.0.1:45678 udp=127.0.0.1:45679 tcp6=[::1]:45680 udp6=[::1]:45681`). En AArch64 se verificó con `virtio-net-device` el DHCP (`10.0.2.15`), `[OK] Network interrupts enabled (GIC SPI)` y la shell interactiva; como el host no tiene glibc cruzado, la misma ruta de servidor se prueba con un programa estático en ensamblador sin libc (`userland/asm-tests/aarch64/net-server.S`): listener/`connect`/`accept` con ping/pong y UDP sobre `[::1]` (puertos 45690/45691), ejecutado desde la shell y pasado en QEMU (`AARCH64-NET-SERVER-OK`, `./tools/tests/test-net-server.sh aarch64`). El cliente TCP/TLS pasó `tools/tests/test-iron-net.sh` antes de estos cambios; la repetición tras las interrupciones queda pendiente.
- ⏳ **H10.7 Pruebas con Node/npm** (dependen de H9).
- 🔄 **H10.8 IPv6 global:** implementado en el kernel el camino completo de un host IPv6: dirección link-local `fe80::/64` derivada del MAC (EUI-64 con el bit U/L invertido), router solicitations (con reintentos 1/2/4 s), router advertisements (se toma el primer prefijo `/64` autónomo y on-link con vida útil distinta de cero), dirección global prefijo + interfaz EUI-64, detección de dirección duplicada (sonda NS desde `::`, la dirección no se usa hasta 1 s después y se descarta si otro nodo responde), caché de vecinos con cola de tramas pendientes (16 entradas) y resolución por NS/NA, respuesta a NS y a echo requests en cualquiera de nuestras direcciones, mapeo de multicast a `33:33:…`, selección de origen y de siguiente salto (on-link o router), y `bind`/`connect` a direcciones link-local o globales. Se aprenden los vecinos on-link también de la MAC de origen de las tramas recibidas y la del router de la opción SLLAO del RA. 6 tests unitarios cubren EUI-64, solicited-node/multicast, prefijos parciales, el prefijo del RA (incluido el rechazo de un prefijo caducado), el checksum ICMPv6 y la caché de vecinos. Pendiente: probarlo con un router real que anuncie prefijo (el `user` networking de QEMU no envía RA, así que en el host de pruebas solo se cubren los tests unitarios y el loopback), DNS AAAA (la resolución vive en `iron-net`, en espacio de usuario), fragmentos IPv6 y caducidad de vecinos/prefijos.

Pendiente conocido de H10 (2026-12-08):

- **H10.7 Node/npm:** ya no lo bloquea H9.5; `fetch` HTTPS a sitios reales y `npm ping` funcionan (prueba manual, 2026-12-24); falta `npm install` desde el registro.
- **H10.8 IPv6 global:** núcleo NDP/SLAAC hecho y con tests unitarios; faltan DNS AAAA, fragmentos, caducidad de vecinos y la prueba end-to-end con un router que anuncie prefijo (QEMU slirp no lo hace).
- **Ajeno a H10:** `tools/tests/test-user.sh` (x86-64) falla en `iron-check` → «posix threads» porque `clone(CLONE_THREAD)` devuelve `-14`; hay un `[dbg] clone flags=` de otro agente en `kernel/src/process.rs` y ese código no forma parte de H10.

Plan original:
- Driver virtio-net, colas RX/TX, interrupciones y buffers.
- Ethernet, ARP, IPv4, ICMP, UDP y TCP con retransmisión, ventanas, timeouts, cierre y backpressure.
- Loopback, DHCP, sockets Linux (`socket`, `connect`, `bind`, `listen`, `accept4`, `sendmsg`, `recvmsg`) y `poll`/`epoll`.
- DNS mediante `/etc/resolv.conf` y resolución libc; IPv6 después.
- Reloj correcto y CSPRNG necesarios para TLS. OpenSSL/BoringSSL de espacio de usuario proporciona TLS, no se implementa criptografía improvisada en el kernel.

**Pruebas:** DHCP, ping, DNS, `curl`/`fetch` HTTPS desde Node, `npm ping` y `npm install` desde el registro público. Esta fase habilita H9.6/H9.7 online.

### H11 — SSH ⏳
- Base de usuarios escrita y solo compilada (sin ejecutar): credenciales, permisos del árbol en RAM, `setuid` en `exec`, señales, puertos < 1024 y `/proc/<pid>/exe`. Faltan las pruebas en QEMU y los huecos de `docs/THREAT-MODEL.md`.
- Falta para cerrar H11: login y sesiones sin root (pendiente de decisión); `/etc/shadow` y hash de contraseñas propio; `sshd` necesita `chroot` para la separación de privilegios (no existe), `AF_UNIX` y pty (escritos, sin probar), y `TCP` en escucha (H10); después, el cliente y el servidor OpenSSH sin modificar en QEMU.
- Cliente OpenSSH sin modificar: `ssh usuario@host`.
- Servidor `sshd`: usuarios, `/etc/passwd`, pty y `setuid`.
- Opcional a largo plazo: SSH propio a partir del framing RFC 4253 existente.


### H12 — Claude Code ⏳
- Node.js en versión compatible, npm, HTTPS/TLS, CSPRNG y certificados CA.
- PTY y job control completos; `git`, `ripgrep`, shell, procesos hijos, señales y ficheros grandes.
- Persistencia fiable y credenciales protegidas; herramientas de desarrollo instalables.


### H13 — Docker ⏳
- Namespaces: mount, PID, UTS, IPC, red y usuario.
- cgroups v2, overlayfs, `pivot_root`.
- veth, bridge y NAT (netfilter/nftables).
- seccomp-bpf, capabilities, `/proc` y `/sys` completos.
- Runtime de Go: señales, futex y epoll.


### H14 — Servidores y VPS reales ⏳
- Cargador UEFI propio para x86-64 y AArch64, sin código de 16 bits.
- ACPI (tablas, apagado, CPUs) y Device Tree en ARM.
- Drivers virtio completos para KVM y la nube; NVMe/AHCI; NICs de servidor (Intel e1000e/igb, Realtek r8169).
- Consola serie del firmware y de la nube.


### H15 — Raspberry Pi 4 y 5 ⏳
- Arranque con el firmware de cada modelo, UART, GIC, timer, SD/eMMC, PCIe, Ethernet y Wi-Fi propios de cada Pi.


### H16 — Uso doméstico / escritorio ⏳
- Consola gráfica con fuente propia (UTF-8 completo en pantalla), teclado PS/2 y USB (xHCI), ratón y audio. Más adelante, entorno gráfico.
- 🔄 Adelanto (para el navegador): `/dev/fb0` (tarjeta Bochs/std-VGA de QEMU en x86 con vuelta a la consola de texto; ramfb en AArch64) y `/dev/input/mice` (ratón PS/2 por IRQ 12 en x86, ratón VirtIO en AArch64). Sin probar todavía en un PC físico.
  - ✅ **H16.1 Escritorio gráfico propio** (`/bin/iron-desktop`, crate `iron-desktop`): pantalla monocroma con el logo, barra superior (Navegador, Terminal, ventanas abiertas, reloj y Salir), ventanas que se mueven, se enfocan y se cierran, IRON Browser como ventana y ventanas de terminal con `/bin/sh` conectada por tuberías. IRON OS arranca en él con la opción de QEMU `-fw_cfg name=opt/iron/desktop,string=1`; "Salir" vuelve a la consola de texto. `tools/tests/test-iron-desktop.sh` lo prueba con el ratón y el teclado de QEMU en x86-64, x86-32 y AArch64.
  - 🔄 Ajustes, avisos, portapapeles, iconos propios y pulido del escritorio: escritos y compilan en las tres arquitecturas; sin ejecutar en pruebas ni en QEMU. Aspecto revisado solo con imágenes generadas en el equipo anfitrión (1920×1080 y 1024×768). ⏳ copiar texto seleccionado de una página.
  - ✅ Rendimiento del escritorio en framebuffer por software: repintado por rectángulos dañados y unos 4 MB de búferes (antes unos 14 MB).
  - ✅ Memoria del sistema en reposo con escritorio y una terminal (x86-64, 1024×768): unos 21 MB; arranca con 28 MB de RAM.
  - ⏳ Aspecto nuevo (mosaico, escritorios, barras, `desktop.conf`): con atajos Super, ratón, redimensionado de terminales, medidores, lanzador, gestor de archivos, menú de energía y fondo; compila en las tres arquitecturas y `test-iron-desktop.sh` está adaptado, pero falta ejecutar todas las pruebas.
  - ⏳ **H16.2 Terminal completa** (pseudo-terminales para programas interactivos), USB, audio y hardware físico.


## Dependencias entre hitos

```text
H0–H6 → H7 ────────────────┐
             │             │
             ├→ H8 → G2    ├→ H9.1 ABI/threads → H9.2 ELF/glibc
             │             │                       ↓
             └─────────────┴──────────────→ H9.5 Node/V8 → H9.6 npm/tooling
                                                   ↑           ↑
                                      H10 red/TLS ─┘───────────┘
                                                   ↓
                                      H9.7 frameworks web
                                                   ↓
                                      H12 Claude Code → H11 SSH

H8 + G2 → G3
H9 + H10 + H7 → H13 Docker
H8 → H14 UEFI/servidores → H15 Raspberry Pi → H16 escritorio
```

H9 y H10 se desarrollan en paralelo después de tener ABI y loader suficientes. La certificación completa de npm y frameworks requiere H10. Claude Code depende de Node, red, PTY y herramientas; SSH no es requisito previo. Docker queda después de contar con procesos, red, filesystem y runtime estables.

## Principios que no cambian
- No declarar nada hecho sin test en QEMU (y en hardware cuando aplique).
- No inventar criptografía; seguir estándares y vectores de prueba.
- Sin código de terceros en el kernel.
