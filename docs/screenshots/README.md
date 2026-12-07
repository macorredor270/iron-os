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
| `after` | Tras "Salir": vuelta a la consola de texto |

`linux-desktop-preview.png`: el mismo escritorio dibujado en Linux, con una
terminal y el navegador (`iron-browser --desktop-screenshot`).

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
| `images-wikipedia-png-jpeg.png` | Wikipedia con las primeras imágenes PNG/JPEG, antes del SVG |
