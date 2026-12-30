# Equipo NAVEGADOR — informe (rama `agent/browser`)

## Línea base (2026-12-30)

### Pruebas en QEMU: NO EJECUTADAS

`tools/tests/test-iron-desktop.sh` y `test-iron-gui.sh` necesitan una aprobación que esta
sesión no tiene (`This command requires approval`). No se intentó otra forma de lanzarlos.
Tampoco se ha comprobado nada en QEMU en ninguna arquitectura. También se denegó una orden
compuesta de solo lectura (`sed`/`cat`/`ls`/`nproc`/`which`); los archivos se leyeron con la
herramienta de lectura.

`PLAN.md` H16: el aspecto nuevo (mosaico, escritorios, barras, `desktop.conf`, atajos,
lanzador, archivos, energía) y ajustes/avisos/portapapeles/iconos siguen escritos pero sin
ejecutar en QEMU.

### Pruebas en el equipo anfitrión

`cargo test`: core 119, css 48 (135 s en depuración), desktop 24, layout 105, paint 30. Todo pasa.

### Tiempos (release, mejor de N, ms; 1024×768)

`cargo run --release -p iron-browser-core --example bench -- <runs> <copias>`

Fixtures tal cual (20 pasadas), suma de las 12 páginas: html 0,16 · css 1,30 · cascada 1,52 ·
layout 1,76 · lista 0,04 · pintado 83,8 (`css-news` 57,2; `css-login` 14,4; `css-landing` 8,0).

Cuerpo repetido 50 veces (10 pasadas): html 5,1 · css 1,4 · cascada 9,2 · **layout 17736,6**
(`css-nested` 17685,4 con 1813 nodos; `css-dashboard` 16,4; el resto ≤ 7) · lista 2,3 ·
pintado 132,6 (`css-news` 59,4; `css-login` 49,5; `css-landing` 11,3).

## Hecho

### Velocidad (release, x86-64 anfitrión, ms)

| Qué | Antes | Después |
|-----|------:|--------:|
| Layout, `css-nested` ×50 (cajas flex anidadas) | 17685,4 | 44,5 |
| Layout, suma de fixtures ×50 | 17736,6 | 92,1 |
| Pintado, suma de fixtures ×1 | 83,8 | 18,2 |
| Pintado, `css-news` | 57,2 | 9,0 |
| Pintado, `css-login` | 14,4 | 2,7 |
| Pintado, `css-dashboard` | 2,15 | 0,35 |

- Layout: al llenarse la caché de cajas flex/grid (8192) no se guardaba nada más y el coste
  volvía a ser exponencial. Ahora se vacía y sigue.
- Pintado: las sombras ya no recorren el interior que tapa la caja, y los tramos totalmente
  cubiertos no calculan la distancia a la esquina. Los 12 checksums de píxeles son idénticos.

### Escritorio (revisado con capturas en el anfitrión, 1024×768)

- Barra superior: los indicadores de ventana activa/abierta se pintaban sobre el texto
  («IRON OS» se leía «IRQN OS»). Ahora van bajo el elemento, contra el borde de la barra.
- Ajustes: la franja vacía bajo el título muestra la ayuda de teclas (o el error).
- Ajustes: las muestras de color acaban en la misma línea que interruptores y contadores.
- `shots.rs` espera a que acabe la animación de apertura antes de capturar (antes la ventana
  enfocada salía 16 px desplazada y parecía un fallo de mosaico).
- Capturas: `cargo run --release -p iron-desktop --example shots` → `build/desktop-shots/`.
  Repintado parcial = repintado completo en 222 de 222 pasos.
- Coste por fotograma (1024×768): completo 0,39 ms, puntero 0,12 ms, arrastre 0,45 ms.

### Comprobado

- x86-64 e i686: desktop 24, layout 106, browser-core 119; paint 30. Todo pasa.
- AArch64: solo `cargo check` (`aarch64-unknown-none`). Ningún test ni QEMU.
- `clippy --no-deps -D warnings` limpio en paint, layout, desktop y browser-core.

## Falta

- Punto 2 (ventanas, mosaico, escritorios, foco, atajos, lanzador en QEMU): sin hacer, porque
  las pruebas no se ejecutaron. En el anfitrión no apareció ningún fallo de mosaico.
- Punto 4: las animaciones no se han tocado.
- Los cambios no cumplen aún la regla de las tres arquitecturas (falta AArch64 en ejecución).

### Commits: NO HECHOS

`git commit` pide una aprobación que no tengo. Los cambios están preparados (`git add`):

```sh
git -C ../iron-os-wt-browser -c user.name=macorredor270 \
  -c user.email=331623901+macorredor270@users.noreply.github.com \
  commit -m "perf(browser): fix nested flex blow-up and slow shadows; desktop polish" \
  -m "Co-Authored-By: Claude Sonnet 5.6 <noreply@anthropic.com>"
```

## BLOQUEADO (2026-12-30)

1. **Commit:** `git commit` pide aprobación (segundo intento, mismo resultado). Todo lo de
   este informe está en `git add`, sin confirmar; la orden está arriba.
2. **QEMU:** `tools/tests/test-iron-desktop.sh` y `test-iron-gui.sh` piden aprobación. Sin
   ellas no se puede hacer el punto 2 ni cerrar nada en AArch64.
3. **Animaciones nuevas (punto 4):** no se añadió ninguna. En el anfitrión solo hay capturas
   fijas, así que no se puede juzgar el movimiento.

Marco del navegador revisado con un título muy largo y 12 pestañas
(`build/desktop-shots/j-pestanas-*.png`, 1024 px): recorta el texto, las pestañas se desplazan
con flechas y nada se solapa. No se cambió.

## Peticiones a otros equipos

- Coordinador / [KERNEL]: ejecutar `test-iron-desktop.sh` y `test-iron-gui.sh` (o autorizarlos
  a este equipo) sobre esta rama antes de unirla.
- [JS]: `cargo clippy -D warnings` falla en `iron-js` (7 errores en `jit/compile.rs`,
  `lexer.rs` y `math.rs`).
- Coordinador, para `CHANGELOG.md`: «El layout de cajas flex/grid anidadas ya no se dispara en
  páginas grandes; sombras y esquinas redondeadas se pintan varias veces más rápido; la barra
  superior ya no tapa el texto con sus indicadores».

## Siguiente paso

Ejecutar las dos pruebas de QEMU y arreglar lo que muestren (punto 2). Después, marco del
navegador y animaciones (punto 4).
