# Qué falta para webs completas y Google

Estado a 2026-12-08. IRON ya abre webs reales por HTTPS, parsea HTML y CSS, tiene motor JavaScript con DOM, `fetch`/XHR (GET y POST) y un cargador de módulos ES con imports enlazados, `import()` literal y top-level `await` en la entrada.

Esto es lo que falta para que una web moderna funcione **entera**, no solo para que pinte el primer HTML. No hay fechas: cada bloque es trabajo propio, y algunos son semanas o meses.

## 1. Red de navegador real (lo primero)

- [x] **`document.cookie`** conectado al jar real: lectura del `Cookie` de la página y escritura que pasa por `Loader::set_cookie` (una asignación por sentencia, como el estándar).
- [x] **`HttpOnly`**: el jar lo parsea y `document.cookie` no muestra esas cookies; las peticiones sí las envían.
- [ ] **Cookies completas**: faltan `SameSite` (se ignora en peticiones cross-site), visibilidad por path/dominio en JS y persistencia entre sesiones.
- [x] **Cabeceras de petición propias** en `fetch` y XHR (se envían al servidor; `Host`, `Content-Length`, `Content-Type`, `Cookie` y `Connection` los fija el cliente).
- [x] **CORS simple**: una petición cross-origin se rechaza si la respuesta no trae `Access-Control-Allow-Origin: *` o el origen exacto de la página; mismo origen y páginas locales pasan siempre.
- [x] **Cabeceras de respuesta en `fetch`/XHR**: `Response.headers.get/has` y `getAllResponseHeaders` ven las cabeceras reales.
- [ ] **CORS completo**: preflight `OPTIONS` para cabeceras no simples, `Allow-Credentials`, filtrado por `Expose-Headers` y `Origin` en la petición.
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
- Tipografía proporcional propia (IRON Sans), PNG, JPEG, GIF, SVG, WebP y AVIF.
- TLS 1.3, HTTP y DNS.
- Motor JavaScript `iron-js`: DOM, eventos, timers, promesas, `Error`, `fetch`/XHR con GET, POST, PUT, PATCH y DELETE (cuerpo, `content-type` y cabeceras propias), cabeceras de respuesta, CORS simple, cookies con `HttpOnly`, y EME Clear Key.
- Módulos ES: side-effect, con enlaces, namespace, default, combinado, multilínea, `export` de variables/funciones/async/class/default/listas, destructuring, re-exports, `export *`, `import()` literal y top-level `await` en la entrada.
- Límites conocidos: sin top-level await en dependientes, sin `import()` con ruta no literal, sin CORS/cookies/cabeceras propias en la red.
