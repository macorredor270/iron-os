# Capturas de pantalla

Capturas reales de IRON OS y de IRON Browser, sacadas por los tests en QEMU
o con `iron-browser --screenshot`. Solo imágenes: nada de esta carpeta se usa
para compilar.

## `desktop/`: escritorio gráfico de IRON OS (H16)

Sacadas por `scripts/test-iron-desktop.sh --keep DIR`, en x86-64, x86-32 y
AArch64 (`<arq>-<paso>.png`, 1024x768):

| Paso | Qué se ve |
|------|-----------|
| `desktop` | Escritorio recién arrancado (`-fw_cfg name=opt/iron/desktop,string=1`) |
| `terminal` | Ventana de terminal abierta con el ratón, con `/bin/sh` |
| `echo` | Tras escribir `echo hola`: la shell responde `hola` |
| `browser` | Ventana del navegador abierta desde la barra |
| `images` | Botón «Imágenes»: carpeta `/usr/share/imagenes` con miniaturas (JPEG, PNG, WebP, GIF y SVG) |
| `after` | Tras "Salir": vuelta a la consola de texto |

`linux-desktop-preview.png`: el mismo escritorio dibujado en Linux, con una
terminal y el navegador (`iron-browser --desktop-screenshot`).

Además: `x86_64-desktop-and-terminal.png` (escritorio y terminal, lado a lado)
y `x86_64-browser-window-zoom.png` (ventana del navegador, ampliada).

## `gui/`: navegador a pantalla completa en IRON OS (B7)

Sacadas por `scripts/test-iron-gui.sh` (`<arq>-<paso>.png`): `start`
(inicio), `hover` (puntero sobre un enlace), `clicked` (enlace abierto),
`back` (tecla `b`, atrás) y `after` (tecla `q`, consola de texto).

## `browser/`: páginas reales en IRON Browser (Linux, `--screenshot`)

| Archivo | Página |
|---------|--------|
| `hacker-news-tables.png` | Hacker News con tablas (B3.1); `-v1` es la versión anterior |
| `wikipedia-css.png` | Wikipedia con hojas CSS externas (B5.6); `-v1` es la versión anterior |
| `wikipedia-hierro.png`, `duckduckgo-hierro.png`, `hacker-news.png`, `rust-lang.png` | Primeras pruebas contra webs reales |
| `old-*.png` | Pruebas anteriores de esas mismas webs |
| `comparison.png` | rust-lang.org y DuckDuckGo Lite lado a lado |
| `basic-fixture.png` | Página de prueba básica del repositorio |
| `images-google.png` | Portada de Google con su logo (imágenes, B5.7) |
| `images-wiki.png` | Wikipedia con el logo SVG, iconos PNG e imágenes |
| `images-rust.png` | rust-lang.org con el logo SVG |
| `images-webp.png` | Imágenes WebP de la galería de Google: con pérdida, sin pérdida y con transparencia |
| `image-folder.png` | Carpeta local como índice con miniaturas (`assets/imagenes/`) |
| `image-document-svg.png` | Una dirección de imagen (`rayo.svg`) abierta directamente |
| `home-svg-icon.png`, `home-svg-icon-zoom.png` | Página de inicio con la lupa SVG en línea (y ampliada) |
| `home-before-svg-icon.png` | Inicio antes de arreglar el trazo SVG (la lupa no salía) |
| `google-gzip-before-svg.png` | Google cargado con gzip, antes del SVG (logo como texto) |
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
| `browser/layout-ddg.png` | Resultados de DuckDuckGo HTML («hierro») con el layout nuevo |
