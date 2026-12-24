# Capturas de pantalla

Capturas reales de IRON OS y de IRON Browser, sacadas por los tests en QEMU
o con `iron-browser --screenshot`. Solo imágenes: nada de esta carpeta se usa
para compilar.

## `desktop/`: escritorio gráfico de IRON OS (H16)

`tools/tests/test-iron-desktop.sh --keep DIR` saca las capturas de cada paso
(escritorio, terminal, `echo`, navegador, imágenes y salida) en x86-64, x86-32
y AArch64; no se guardan en el repositorio. Aquí quedan:

| Archivo | Qué se ve |
|---------|-----------|
| `x86_64-desktop.png` | Escritorio recién arrancado (lo usa `tools/make-sample-images.sh`) |
| `x86_64-browser.png` | Ventana del navegador abierta desde la barra (lo usa `tools/make-sample-images.sh`) |
| `x86_64-desktop-and-terminal.png` | Terminal, página de inicio y carpeta de imágenes en mosaico |
| `x86_64-browser-window-zoom.png` | Ventana del navegador, ampliada |
| `linux-desktop-preview.png` | El mismo escritorio dibujado en Linux (`iron-browser --desktop-screenshot`) |

Las capturas del navegador a pantalla completa (B7) las saca
`tools/tests/test-iron-gui.sh` al ejecutarse; tampoco se guardan.

## `browser/`: páginas reales en IRON Browser (Linux, `--screenshot`)

| Archivo | Página |
|---------|--------|
| `hacker-news-tables.png` | Hacker News con tablas (B3.1) |
| `wikipedia-css.png` | Wikipedia con hojas CSS externas (B5.6) |
| `wikipedia-hierro.png`, `duckduckgo-hierro.png`, `hacker-news.png`, `rust-lang.png` | Primeras pruebas contra webs reales |
| `comparison.png` | rust-lang.org y DuckDuckGo Lite lado a lado |
| `basic-fixture.png` | Página de prueba básica del repositorio |
| `images-google.png` | Portada de Google con su logo (imágenes, B5.7) |
| `images-wiki.png` | Wikipedia con el logo SVG, iconos PNG e imágenes |
| `images-rust.png` | rust-lang.org con el logo SVG |
| `images-webp.png` | Imágenes WebP de la galería de Google: con pérdida, sin pérdida y con transparencia |
| `image-folder.png` | Carpeta local como índice con miniaturas (`assets/imagenes/`) |
| `image-document-svg.png` | Una dirección de imagen (`rayo.svg`) abierta directamente |
| `home-svg-icon.png`, `home-svg-icon-zoom.png` | Página de inicio con la lupa SVG en línea (y ampliada) |
| `wikipedia-404-page.png` | Página 404 de Wikipedia, con sus iconos |
| `basic-fixture-640.png` | Página de prueba básica a 640 px |
| `images-wikipedia-png-jpeg.png` | Wikipedia con las primeras imágenes PNG/JPEG, antes del SVG |

## Web (`web/`)

Capturas de la web en Next.js con Firefox (1280 px), tomadas sobre `npm run build`.

| Fichero | Qué muestra |
|---|---|
| `web/home.png` | Portada: pantalla de arranque, hoja de ruta, código, capturas y documentos esenciales |
| `web/ruta.png` | Hoja de ruta completa con los 14 pasos |
| `web/codigo.png` | Líneas de código por componente y por crate |
| `web/documentos.png` | Gestor de documentos con búsqueda |
| `web/doc-README.es.png` | Un documento (README en español) con su índice |
| `web/doc-docs-PLAN.png` | El plan maestro |
| `web/movil-home.png` | Portada en un móvil (390 px) |
| `web/404.png` | Página de error 404 |
| `browser/layout-layout.png` | Página de prueba `fixtures/layout-moderno.html`: flexbox (fila, columna, wrap, `gap`, `justify-content`, `margin-left: auto`), `position` absolute/relative/fixed y floats |
| `browser/layout-wiki.png` | Wikipedia «Hierro» con el layout nuevo (barra Idioma/Editar/Compartir por flexbox) |
| `browser/layout-google.png` | Portada de Google con el layout nuevo |
| `browser/google-iron-sans.png` | Portada de Google con IRON Sans, `inline-block`, `border-radius` y controles de formulario reales |
| `browser/form-widgets.png` | Formulario de prueba: campos, placeholder, casillas, radio, desplegable, botones y cajas redondeadas |
| `browser/layout-ddg.png` | Resultados de DuckDuckGo HTML («hierro») con el layout nuevo |
