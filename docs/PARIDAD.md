# Qué falta para webs completas y Google

Estado a 2026-12-08. IRON ya abre webs reales por HTTPS, parsea HTML y CSS, tiene motor JavaScript con DOM, `fetch`/XHR (GET y POST) y un cargador de módulos ES con imports enlazados, `import()` literal y top-level `await` en la entrada.

Esto es lo que falta para que una web moderna funcione **entera**, no solo para que pinte el primer HTML. No hay fechas: cada bloque es trabajo propio, y algunos son semanas o meses.

## 1. Red de navegador real (lo primero)

- [ ] **Cookies completas**: `iron-net` ya tiene jar, dominio, path, expiración y `Secure`, y envía `Cookie`/recoge `Set-Cookie` entre peticiones del mismo cliente; falta `document.cookie` para JavaScript y persistencia entre sesiones.
- [x] **Cabeceras de petición propias** en `fetch` y XHR (se envían al servidor; `Host`, `Content-Length`, `Content-Type`, `Cookie` y `Connection` los fija el cliente).
- [ ] **CORS**: hoy IRON no bloquea peticiones cross-origin, así que tampoco hay preflight `OPTIONS` ni credenciales; falta aplicar la política y exponer cabeceras de respuesta.
- [ ] **Fetch/XHR asíncronos de verdad**: hoy la petición se resuelve por rondas síncronas; las webs grandes encadenan decenas y necesitan streaming, `AbortController`, `Headers`, `URLSearchParams` y `FormData`.
- [ ] **HTTP/2 y compresión** (gzip/Brotli), redirects completos, caché HTTP y `ETag`. Sin HTTP/2 muchos sitios modernos negocian peor o van lentos.
- [ ] **WebSocket y SSE** para apps en vivo.
- [ ] **Service Workers** si se quieren PWAs; eso implica workers y almacenamiento persistente.

Sin cookies ni CORS, Google, YouTube o cualquier login quedan fuera aunque el HTML se pinte.

## 2. CSS y fuentes

- [ ] **`@font-face` + WOFF2/Brotli**: sin esto no hay Google Fonts ni la tipografía de la mayoría de webs. Requiere parser de TrueType/OpenType, descompresor Brotli propio, métricas y shaping.
- [ ] **Grid completo**: placement, áreas, `minmax()`, `auto-fill`/`auto-fit`, `subgrid`.
- [ ] **Flex completo**: `flex-wrap`, `flex-basis`, `align-content`, `order`.
- [ ] **Selectores y pseudoclases** (`:nth-child`, `:not`, `:is`, `::before`/`::after` con `content`), `position: sticky`, `z-index` y stacking contexts, `overflow` con scroll.
- [ ] **Transforms, transiciones y animaciones**, gradientes, filtros y `clip-path`.
- [ ] **Shaping complejo**: árabe, devanagari, bidi, ligaduras, emoji y fuentes variables. Hoy hay una tipografía propia (IRON Sans), no un motor de texto completo.

## 3. Plataforma web que usan las webs reales

- [ ] **Canvas 2D**, **WebGL/WebGPU** y **WebAssembly**: sin ellos no hay Maps, Figma, juegos, gráficos de dashboards ni buena parte de YouTube.
- [ ] **Web Components**: Custom Elements, Shadow DOM y `<template>`; muchos frameworks modernos los usan.
- [ ] **APIs de navegador**: `localStorage`/`sessionStorage`, History API, `IntersectionObserver`, `MutationObserver`, `requestAnimationFrame`, portapapeles, geolocalización y notificaciones.
- [ ] **Formularios completos**: validación, `FormData`, envío multipart y autofill.
- [ ] **Multimedia**: `<video>`/`<audio>`, MSE y códecs H.264/VP9/AV1/AAC/Opus. Sin pipeline de medios no hay YouTube ni Spotify, ni con DRM.

## 4. Motor y rendimiento

- [ ] **Event loop real**: timers con tiempo, microtasks ordenadas, `requestAnimationFrame` y tareas.
- [ ] **Aislamiento por proceso o pestaña**, sandbox, límites de memoria y un GC mejor.
- [ ] **JIT** o al menos bytecode más rápido: las webs de hoy ejecutan megabytes de JS; sin rendimiento, aunque rendericen, no se pueden usar.

## 5. Google en concreto

- **La home y la página de resultados** son HTML/CSS mayormente server-side. Con cookies y consentimiento, WOFF2, grid/flex pulido, `fetch` con cabeceras y CORS, y buen JS, es alcanzable.
- **Búsqueda con sugerencias**: peticiones a endpoints con cookies y cabeceras; hoy es parcialmente posible y está limitado por el bloque 1.
- **«Google entero»** (Imágenes, Maps, Drive, Docs, YouTube) necesita Canvas/WebGL/WASM, workers, multimedia, almacenamiento, cookies y rendimiento. Eso ya no es «una web», es una plataforma.

## 6. Orden de trabajo recomendado

1. Cookies + CORS + cabeceras + fetch asíncrono con streaming.
2. WOFF2/`@font-face` y pulido de grid/flex/selectores.
3. Canvas 2D.
4. Web Components + APIs de almacenamiento y observadores.
5. HTTP/2, caché y compresión.
6. WebGL/WASM y multimedia.

Este orden desbloquea webs reales mucho antes que intentar «Google entero» de golpe.

## 7. Lo que ya está

Para no confundir lo pendiente con lo hecho:

- HTML, CSS externo, layout de bloque/en línea, tablas, flexbox, floats, posicionamiento, `inline-block`, esquinas redondeadas, `object-fit`, `box-shadow`, grid básico y `@media` por viewport.
- Tipografía proporcional propia (IRON Sans), PNG, JPEG, GIF, SVG y WebP.
- TLS 1.3, HTTP y DNS.
- Motor JavaScript `iron-js`: DOM, eventos, timers, promesas, `Error`, `fetch`/XHR GET y POST, EME Clear Key.
- Módulos ES: side-effect, con enlaces, namespace, default, combinado, multilínea, `export` de variables/funciones/async/class/default/listas, destructuring, re-exports, `export *`, `import()` literal y top-level `await` en la entrada.
- Límites conocidos: sin top-level await en dependientes, sin `import()` con ruta no literal, sin CORS/cookies/cabeceras propias en la red.
