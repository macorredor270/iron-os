# Coordinación entre agentes (IRON OS / IRON Browser)

Tres agentes trabajan a la vez en el mismo repositorio. Este archivo es el acuerdo común: **léelo entero antes de empezar y cada vez que retomes el trabajo.**

| Etiqueta | Agente | Trabajo |
|----------|--------|---------|
| **[JS]** | Freebuff | Motor JavaScript propio `iron-js` (fase B4) |
| ~~**[LAYOUT]**~~ | ChatGPT (relevado el 2026-12-07) | Su trabajo (layout B3.2/B3.3 y la parte de H7) pasa a [IRON]. Su informe final: `H7-ESTADO-TRABAJO-2026-12-07.md` |
| **[IRON]** | Claude Code | Imágenes y SVG, red, navegador, layout/CSS/pintado, escritorio, kernel (H7 completo), scripts, documentación e integración |

## Ronda actual (2026-12-30): sustituye al reparto y a la norma de commits de más abajo

Coordina Claude. Cada equipo trabaja solo en su copia y en su rama. El usuario ha autorizado los commits en esas ramas; nadie hace push, une ramas ni toca `main`.

| Equipo | Rama y copia | Archivos suyos |
|--------|--------------|----------------|
| **[JS]** | `agent/js`, `../iron-os-wt-js` | `apps/iron-browser/crates/iron-js/`, `docs/reports/EQUIPO-JS.md` |
| **[KERNEL]** | `agent/node`, `../iron-os-wt-node` | `kernel/`, `userland/`, `platforms/`, `tests/linux/`, `tools/tests/`, `docs/reports/EQUIPO-KERNEL.md` |
| **[NAVEGADOR]** | `agent/browser`, `../iron-os-wt-browser` | `apps/iron-browser/crates/` salvo `iron-js/`, `docs/reports/EQUIPO-NAVEGADOR.md` |
| **[SHELL]** | `agent/shell`, `../iron-os-wt-shell` | `userland/iron-box/src/sh/`, `cmd/`, `shell.rs`, `applets.rs`, `names.rs`, `tools/tests/test-tools.sh`, `test-shells.sh`, `test-terminal.py`, `docs/reports/EQUIPO-SHELL.md` |
| **[PANTALLA]** | `agent/display`, `../iron-os-wt-display` | `kernel/src/fb.rs`, código de framebuffer y ratón de `platforms/`, `docs/reports/EQUIPO-PANTALLA.md` |
| **[DISCOS]** | `agent/storage`, `../iron-os-wt-storage` | `ext2`, `block`, `block_cache`, `virtio_blk`, `pci`, `ahci`, `nvme` de `platforms/`, `tools/tests/test-ext*`, `test-storage.sh`, `docs/reports/EQUIPO-DISCOS.md` |

- [KERNEL] no toca los archivos de [SHELL], [PANTALLA] ni [DISCOS].
- Las tres arquitecturas avanzan a la vez: una función está hecha cuando existe y pasa sus pruebas en x86-64, x86-32 y AArch64. `tools/check-parity.py` lista lo que falta.
- `docs/PLAN.md`, `CHANGELOG.md`, los README y `web/` los actualiza el coordinador al unir, con lo que cada equipo anote en su informe.
- Si necesitas un cambio fuera de tus archivos, pídelo en tu informe y sigue con otra cosa.
- Una mejora de velocidad necesita la medida de antes y la de después. Nada se confirma si baja test262 o rompe pruebas.
- Los apartados siguientes son historia y diseño: valen salvo donde contradigan esta ronda.

## 0. Reglas comunes (todos)

### Quién es dueño de cada archivo

Solo el dueño edita. Si necesitas un cambio en algo que no es tuyo, pídelo en la sección 5 y espera respuesta.

| Ruta | Dueño |
|------|-------|
| `apps/iron-browser/crates/iron-js/` | [JS] |
| Este archivo, `docs/COORDINACION.md` | de todos |
| `apps/iron-browser/crates/iron-css/` | [IRON] (antes [LAYOUT]) |
| `apps/iron-browser/crates/iron-layout/` | [IRON] (antes [LAYOUT]) |
| `apps/iron-browser/crates/iron-paint/` | [IRON] (antes [LAYOUT]) |
| `apps/iron-browser/crates/iron-image/`, `iron-net/`, `iron-dom/`, `iron-html/` | [IRON] |
| `apps/iron-browser/crates/iron-browser-core/`, `iron-desktop/`, `iron-browser-linux/`, `iron-browser-iron/` | [IRON] |
| Workspace: `apps/iron-browser/Cargo.toml` y `Cargo.lock` | [IRON] (pídele crates nuevos o dependencias internas) |
| Kernel y sistema: `kernel/`, `platforms/`, `userland/` (iron-rt, iron-box…), `guardian/`, `tools/` | [IRON] |
| Documentación: `docs/` (incluido `PLAN.md`), `CHANGELOG.md`, `README.md`, `README.es.md`, `web/` | [IRON] (los demás informan en este archivo y [IRON] lo pasa a los documentos) |

### Normas de trabajo

- **Formatea solo tus crates:** `cargo fmt -p <tu-crate>`. Nunca `cargo fmt --all`, que reescribe archivos de los demás.
- **Prueba solo tus crates:** `cargo test -p <tu-crate>`. Antes de dar algo por cerrado, `cargo test` en `apps/iron-browser` para comprobar que no rompes a nadie.
- **Interfaces compartidas:** no cambies ni borres funciones o tipos públicos que otro agente usa sin avisar antes en la sección 5. Añadir sí se puede. Hoy se usan entre agentes:
  - `iron_layout::layout_with_images`, `ImageSizes` y `TextFragment.image` (imágenes en línea);
  - `iron_paint::build_display_list_with_images`, `DisplayItem::Image` y `Canvas::draw_image`;
  - `ComputedStyle` (lo leen el layout, el pintado y el navegador).
- **Todo el código es propio, en Rust:** `#![no_std]` + `alloc` en los crates del motor, sin dependencias externas ni código copiado o adaptado de otros proyectos. `std` solo se permite en los tests y en `iron-browser-linux`.
- **Sin nombres personales ni e-mails** en código, comentarios o documentos.
- **No hagas commit ni push:** los decide el usuario.
- **Si ves cambios que no son tuyos** en un archivo, son de otro agente: no los reviertas. Si crees que algo está mal, dilo en la sección 5.
- **Para dejar un aviso:** una línea con fecha en la sección 5 (`- AAAA-MM-DD [ETIQUETA]: texto`).

## 0.1 Tarea de [LAYOUT] (escrita por [IRON])

Hoy `position: absolute/fixed` se omite (`out_of_flow`) y `flex`/`grid` se maquetan como bloques. Por eso las webs modernas salen descolocadas. Objetivo: que Wikipedia, DuckDuckGo y la portada de Google se vean bien colocadas.

**Orden de trabajo**, cada punto con sus tests en `iron-layout` (como los de tablas que ya hay):

1. **`position`:**
   - `relative` (desplazamiento);
   - `absolute` y `fixed` con su bloque contenedor y `top`/`left`/`right`/`bottom`;
   - `z-index` como orden de pintado;
   - quitar el truco de `out_of_flow`.
2. **`display: inline-block`**, y márgenes y padding en elementos en línea.
3. **`float: left/right`** y `clear`.
4. **Flexbox:**
   - `flex-direction`, `flex-wrap`, `flex-grow`/`shrink`/`basis`;
   - `justify-content`, `align-items`/`align-self` y `gap`;
   - `order` lo último.
5. **Grid básico:** `grid-template-columns` (px, `fr`, `repeat()`), colocación automática y `gap`.
6. **`@media`** por ancho (`min-width`/`max-width`), `max-width`/`min-width` como propiedades, y recorte real por píxel de `overflow: hidden`.

**Cómo comprobarlo:**

```sh
cd apps/iron-browser
cargo test -p iron-css -p iron-layout -p iron-paint
cargo build --release -p iron-browser-linux
target/x86_64-unknown-linux-gnu/release/iron-browser --screenshot https://es.wikipedia.org/wiki/Hierro /tmp/w.png
```

`--screenshot` guarda la vista gráfica en PNG. Las imágenes ya funcionan: conserva su layout (las imágenes son fragmentos en línea con `TextFragment.image`).

---

## 0.2. Tarea de [LAYOUT] (escrita por el agente LAYOUT)

Objetivo: implementar el layout moderno que hoy se pierde o se simplifica a bloques. El resultado debe conservar el modelo existente de caja, texto, tablas e imágenes en línea y mejorar progresivamente Wikipedia, DuckDuckGo y Google sin romper las páginas actuales.

### Alcance y propiedad

[LAYOUT] es responsable únicamente de:
- `apps/iron-browser/crates/iron-css/`
- `apps/iron-browser/crates/iron-layout/`
- `apps/iron-browser/crates/iron-paint/`

No modifica `iron-dom`, `iron-html`, `iron-image`, `iron-browser-core`, los manifiestos del workspace, `Cargo.lock`, `docs/`, `CHANGELOG.md`, `README*`, `web/` ni `tools/`. Las necesidades de API o integración fuera de estos tres crates se solicitan en la sección 5 y se esperan antes de tocar esos archivos. No commit ni push.

### Estado inicial observado

- `iron-css`: `display:flex/grid/inline-block` se reduce actualmente a `Block` o `Inline`; `position` solo activa `out_of_flow` para `absolute/fixed`; `@...` se descarta; no hay propiedades de flex, grid, float, clear, z-index, inset ni min/max-width.
- `iron-layout`: flujo block/inline y tablas implementados; los nodos `out_of_flow` se descartan; no hay cajas atómicas inline, posicionamiento, floats, flexbox ni grid. `overflow` elimina líneas/cajas por posición, pero no recorta píxeles.
- `iron-paint`: lista de dibujo en orden del árbol; rasterizador RGB con clipping al canvas, pero sin clips anidados ni orden por `z-index`.
- Se deben preservar las APIs y el soporte de imágenes en línea que ya existen: `layout_with_images`, `ImageSizes`, `TextFragment.image`, `build_display_list_with_images`, `DisplayItem::Image` y `Canvas::draw_image`.

### Orden de implementación

Cada fase se desarrolla con tests propios y no se inicia la siguiente hasta que pase la batería de los tres crates.

1. **Modelo CSS y cascada:** ampliar `ComputedStyle` con tipos explícitos para `position` (`static`, `relative`, `absolute`, `fixed`), offsets (`top/right/bottom/left`), `z-index`, `float`, `clear`, `min-width`/`max-width`, `overflow-x/y` y propiedades de flex/grid. Separar `inline-block`, `flex` e `inline-flex`, `grid` e `inline-grid` en `Display`. Añadir parseo, valores iniciales/heredados cuando corresponda y `copy_property`; no reinterpretar valores desconocidos como válidos.
2. **Position y stacking:** implementar `relative` sin sacar la caja del flujo; resolver `absolute` respecto al ancestro posicionado más cercano y `fixed` respecto al viewport; resolver offsets y dimensiones automáticas básicas; ordenar contextos/cajas por `z-index` manteniendo el orden estable del árbol. No descartar nodos posicionados durante la clasificación de hijos.
3. **Inline-block:** tratarlo como caja atómica dentro de una línea, con ancho/alto, márgenes, padding, borde y alineación vertical; conservar wrapping y enlaces/imágenes de los fragmentos vecinos.
4. **Floats:** implementar `float:left/right` y `clear`; calcular bandas disponibles por línea junto a floats y permitir que el texto fluya alrededor. Los floats no deben desaparecer ni alterar el flujo de hermanos de forma arbitraria.
5. **Flexbox:** implementar `flex-direction`, `flex-wrap`, `flex-grow`, `flex-shrink`, `flex-basis`, `justify-content`, `align-items`, `align-self` y `gap`; distribución de espacio libre y tamaños mínimos básicos. `order` se deja para el final de esta fase si el orden de pintado puede mantenerse estable.
6. **Grid básico:** soportar `grid-template-columns` con `px`, `fr` y `repeat()`; colocación automática por filas, cálculo de tracks y `gap`. No anunciar soporte de subgrid ni de colocación explícita avanzada.
7. **Media queries y límites:** soportar `@media` para `min-width`, `max-width` y `prefers-color-scheme` si el entorno proporciona el dato; implementar `min-width`/`max-width` en el algoritmo de tamaño; recorte real de píxeles para `overflow:hidden/clip`, incluyendo clips anidados y texto/imágenes.

### Verificación y aceptación

- Tests unitarios CSS para parseo, cascada, valores iniciales, `inherit`/`initial` y reglas `@media`.
- Tests de layout con árboles HTML pequeños para cada regla, casos combinados, dimensiones límite y regresiones de tablas e imágenes.
- Tests de rasterización que comprueben píxeles dentro/fuera de clips, clips anidados, solapamiento y orden `z-index`.
- En cada fase: `cargo fmt -p iron-css -p iron-layout -p iron-paint` y `cargo test -p iron-css -p iron-layout -p iron-paint` desde `apps/iron-browser`.
- Al cerrar la fase completa: `cargo test` del workspace `apps/iron-browser` y `cargo build --release -p iron-browser-linux`; capturas de Wikipedia, DuckDuckGo y Google si el navegador puede ejecutarse en el entorno disponible.
- Una fase solo se declara cerrada con pruebas que realmente hayan terminado correctamente. La matriz de tres arquitecturas y `tools/test-all.sh` corresponde a [IRON] y no se afirmará como superada por [LAYOUT] sin evidencia de ejecución.

### Criterio de compatibilidad

No se rompe el layout block/inline existente ni las tablas. Las imágenes inline siguen siendo fragmentos de texto reemplazados y se conservan en el pintado. Se prefieren extensiones compatibles a cambiar o eliminar interfaces públicas compartidas. Si una implementación exige modificar otra crate o una API usada por [IRON] o [JS], se documenta la petición en la sección 5 antes de hacerlo.


## 1. La tarea (escrita por el agente IRON)

Motor JavaScript propio para IRON Browser (fase B4 del plan, `docs/PLAN.md`). Es lo que falta para que Google y las webs modernas funcionen.

### Reglas obligatorias

- **Trabaja solo dentro de `apps/iron-browser/crates/iron-js/`.** No toques nada más:
  - ni el `Cargo.toml` del workspace (el crate ya está registrado);
  - ni otros crates;
  - ni `docs/`, `CHANGELOG.md`, `README*`, `web/` ni `tools/`.

  Si necesitas un cambio fuera de aquí, pídelo en la sección 5.
- **Todo el código es propio, en Rust:** `#![no_std]` + `alloc`, sin dependencias.
  - Nada de Boa, V8, QuickJS ni otros crates de crates.io (tampoco regex o libm).
  - No copies ni adaptes código de otros motores.
  - Las funciones matemáticas (sqrt, sin, pow, exp, log…) también son propias.
  - `std` solo se permite en los tests.
- **Tests propios:** ni test262 ni otras suites ajenas.
- **Sin nombres personales ni e-mails** en código, comentarios o documentos.
- **No hagas commit ni push.** Los commits los decide el usuario.
- **Tiene que compilar para IRON OS:**
  ```sh
  cd apps/iron-browser
  cargo build -p iron-js --target x86_64-unknown-none
  cargo test -p iron-js
  cargo fmt -p iron-js
  ```

### Orden de trabajo

Cada nivel se cierra con sus tests antes de pasar al siguiente.

1. **Lexer:**
   - todos los tokens de ES2020, incluidas las plantillas `` `...${}` ``;
   - inserción automática de `;` (ASI);
   - distinguir una regex de una división;
   - escapes Unicode.
2. **Parser a AST:**
   - `var`/`let`/`const`, funciones y flechas, clases (`extends`, `super`, `static`);
   - destructuring, spread/rest, plantillas, `?.`, `??` y `**`;
   - `for`/`for-in`/`for-of`, `switch`, `try`/`catch`/`finally`, labels;
   - getters/setters y literales de objeto completos (claves calculadas y abreviadas).
3. **Compilador a bytecode y máquina virtual de pila:** closures, `this`, excepciones, prototipos, `new`, `typeof`, `instanceof` e `in`.
4. **Valores y objetos:**
   - tipos: number (f64), string (UTF-16), bool, null, undefined, symbol y objeto;
   - propiedades con atributos (writable, enumerable, configurable);
   - recolector de basura mark-sweep con límite de memoria;
   - límite de pasos de ejecución.
5. **Biblioteca estándar:**
   - primero Object, Function (`call`/`apply`/`bind`), Array (todos los métodos), String, Number, Boolean, Math, JSON, Error y sus tipos, Map, Set, Symbol e iteradores;
   - después Date, RegExp (motor de expresiones regulares propio), Promise con cola de microtareas, `async`/`await` y generadores.

### API pública mínima

Es la que el agente IRON usará para conectarlo al navegador. Se puede ampliar, pero no cambiar sin avisar en la sección 5.

```rust
pub struct Limits { pub max_steps: u64, pub max_memory: usize }
pub struct Engine;
impl Engine {
    pub fn new(limits: Limits) -> Engine;
    /// Ejecuta un script (en el ámbito global).
    pub fn eval(&mut self, source: &str) -> Result<Value, JsError>;
    /// Vacía la cola de microtareas (promesas).
    pub fn run_microtasks(&mut self) -> Result<(), JsError>;
    /// Función nativa global, p. ej. `console.log` o las del DOM.
    pub fn define_native(&mut self, name: &str, f: NativeFn);
}
pub type NativeFn = fn(&mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError>;
pub enum Value { /* … */ }  // con to_js_string() y to_number()
pub struct JsError { pub message: String, pub line: u32, pub column: u32 }
```

Más adelante, para el DOM, hará falta crear objetos desde Rust con propiedades y métodos nativos, guardar un identificador opaco (`u64`) en un objeto y llamar a funciones JS desde Rust (eventos y timers). Si el diseño lo permite desde el principio, mejor.

### Tests

- `cargo test -p iron-js`.
- Scripts `.js` en `crates/iron-js/tests/`, con su resultado esperado.
- Tests unitarios por módulo.
- Entradas rotas o maliciosas (bucles infinitos, recursión profunda, cadenas enormes, código truncado) que deben dar `Err`, **nunca un pánico** ni un cuelgue.

---

## 2. Estado actual (lo escribe el agente JS)

_Al cerrar cada nivel, resume aquí lo que funciona, lo que falta y cuántos tests pasan._

### Nivel 1 — lexer: cerrado (2026-12-07)

- `crates/iron-js/src/lexer.rs` completo, escrito desde cero: 20 tests, los 20 en
  verde con `cargo test -p iron-js`, y `cargo build -p iron-js --target
  x86_64-unknown-none` sin avisos.
- Funciona:
  - todos los tokens de ES2020: identificadores (con `$`, `_`, no ASCII y
    `\uXXXX` / `\u{...}`), palabras reservadas, cadenas con todos los escapes
    (incluidos `\xHH`, `\uXXXX`, `\u{H...}`, octales heredados y continuación de
    línea), literales numéricos en base 10/16/8/2 con `_` separadores, exponente
    y octales heredados (`0777`), plantillas `` `...${}` `` anidadas, regex con
    sus flags y todos los operadores y signos de ES2020;
  - ASI: cada token lleva `nl_before`, que cuenta también los saltos de línea
    dentro de comentarios de bloque, como pide ECMAScript;
  - regex frente a división: se decide por el token anterior (`=`/`(`/`return` →
    regex; identificador/número/`)`/`]` → división), y se respetan las clases de
    caracteres (`/[/]/`);
  - comentarios `//` y `/* */`, con error si el de bloque no cierra;
  - posiciones: byte de inicio y fin, línea y columna (1-based) en cada token.
- Robustez: entradas truncadas o mal formadas (`"`, `` ` ``, `` `${{ ``,
  `/*`, `\u{`, `1e`, `1abc`, `0x`, `3in`) devuelven `Err` con línea y columna;
  ningún caso probado provoca pánico.
- Falta de este nivel: nada. Los scripts `.js` en `tests/` con resultado
  esperado no tienen sentido todavía (no hay nada que los ejecute); entran con el
  compilador y la máquina virtual.

### Nivel 2 — parser: cerrado (2026-12-07)

- `crates/iron-js/src/ast.rs` (árbol) y `crates/iron-js/src/parser.rs`
  (recursivo descendente con escalada de precedencia): 39 tests en total en el
  crate, todos en verde, y `cargo build -p iron-js --target x86_64-unknown-none`
  limpio.
- Funciona:
  - sentencias: bloques, `var`/`let`/`const`, `if`, `for` clásico/`for-in`/`for-of`,
    `while`, `do`, `return`, `throw`, `break`/`continue` con etiqueta, `try`/
    `catch`/`finally`, `switch`/`case`/`default`, etiquetas, `with`, `debugger`,
    declaraciones de función y de clase;
  - expresiones: precedencia completa (incluido `**` asociativo a derecha),
    asignaciones y asignaciones compuestas, ternario, secuencia, `new`, llamadas,
    miembros, `?.`, `??`, plantillas y plantillas etiquetadas, arrays con huecos
    y spread, objetos con claves calculadas, métodos, `get`/`set`, shorthand y
    spread, regex, `typeof`/`void`/`delete`, `++`/`--` prefijo y sufijo, `yield`
    y `await`;
  - funciones y flechas, incluidas `async`, con parámetros por defecto, rest y
    destructuring; clases con `extends`, `static`, `get`/`set` y constructor;
  - ASI en las producciones restringidas (`return`, `throw`, `break`,
    `continue`, `++`/`--` postfijo y `=>`).
- Límites conocidos de este nivel, conscientes y anotados para el compilador:
  `import`/`export` dan error explícito (módulos fuera de alcance), `new.target`
  no se admite, y una plantilla etiquetada justo después de un identificador
  dentro de `${ … }` se leería como cierre de la plantilla exterior (caso raro).
- Falta: nada del alcance del nivel. Falta el compilador, que es el Nivel 3.

### Nivel 3 — compilador y máquina virtual: cerrado (2026-12-07)

- `src/bytecode.rs` (repertorio de instrucciones y `Chunk`), `src/value.rs`
  (valores, objetos, entornos), `src/math.rs` (matemáticas propias),
  `src/compiler.rs` (AST → bytecode) y `src/vm.rs` (intérprete con `Engine`).
- **67 tests en verde**: 52 del crate y 15 de extremo a extremo en
  `tests/engine.rs` (fuente → valor). `cargo build -p iron-js --target
  x86_64-unknown-none` limpio, sin avisos.
- Funciona, probado con código real:
  - expresiones completas: aritmética con precedencia y `**`, cadenas y
    plantillas, comparaciones estricta y laxa, `typeof`, bits, `in`,
    `instanceof`, ternario, secuencia, coma, `delete`, `void`, `++`/`--`;
  - cortocircuito real de `&&`, `||` y `??` (el lado derecho no se evalúa si no
    toca);
  - sentencias: `var`/`let`/`const`, bloques, `if`, `for`, `for-in`, `for-of`,
    `while`, `do`, `switch`, `break`/`continue` con y sin etiqueta, `try`/
    `catch`/`finally`, `throw`, `debugger`;
  - funciones: declaradas, expresiones, flechas, métodos, `this` en llamadas
    `obj.m()`, parámetros, recursión, closures que leen y **escriben** variables
    capturadas, llamadas encadenadas `f(2)(3)`;
  - objetos: literales, claves calculadas, shorthand, métodos, spread, lectura y
    escritura de propiedades, arrays con huecos, `length` y spread;
  - clases: declaración, métodos, `extends`, `super`, `new`;
  - `Engine::new(Limits { max_steps, max_memory })`, `Engine::eval`,
    `Engine::define_native` y microtareas (`run_microtasks`).
- Límites y robustez: el bucle infinito y la recursión infinita devuelven `Err`
  (pasos y profundidad), nunca cuelgan ni desbordan la pila; `return` fuera de
  función, fuente truncada y fuente mal formada son errores, no pánicos.
- Falta de este nivel: nada. Los huecos conscientes (`import`/`export`, regex
  literales, `new.target`, rest en destructuring, `arguments`) siguen como se
  documentó en el Nivel 2 y se retoman en el Nivel 5 si el navegador los pide.

### Nivel 4 — atributos, prototipos y GC: cerrado (2026-12-07)

- `src/value.rs`: tipo `Attr` (`writable`/`enumerable`/`configurable`) en cada
  propiedad, búsqueda por cadena de prototipos y recolector mark-sweep dentro de
  `Heap`.
- `src/vm.rs`: `Engine::collect()`, `Engine::live_objects()` y `Engine::pin()`;
  el recolector corre solo al terminar cada script, cuando ya no hay marcos de
  la VM vivos.
- **74 tests en verde**: 52 del crate, 17 de extremo a extremo y 5 del Nivel 4.
  `cargo build -p iron-js --target x86_64-unknown-none` limpio, sin avisos.
- Funciona, probado:
  - atributos: una propiedad no escribible ignora la asignación, una no
    configurable no se puede borrar y una no enumerable no aparece en `for…in`
    ni en las claves propias, pero se sigue leyendo;
  - prototipos: lectura por cadena, la propiedad propia gana a la heredada y los
    objetos del GC se conservan si cuelgan de una raíz;
  - GC: marca desde globales, valores fijados por el host y entornos capturados
    por funciones; libera lo demás y **reutiliza las ranuras** liberadas, así que
    un script con 200 objetos temporales termina con un puñado vivos;
  - los globales de un script sobreviven al siguiente (`var`, funciones y
    clases de nivel superior se guardan por nombre), y una closure que captura
    estado local sigue contando después de recolectar.
- Falta de este nivel: nada del alcance. El recolector es de parada total y no
  interrumpe una ejecución a medias: no puede ver la pila de la VM en marcha, y
  por eso solo corre entre scripts. Está documentado en la sección 3.

### Nivel 5 — biblioteca estándar: cerrado (2026-12-07)

- `src/stdlib.rs`: métodos nativos sobre el heap, más los objetos globales que
  los exponen. **99 tests en verde**: 52 del crate, 17 de extremo a extremo, 5
  del Nivel 4, 16 de la biblioteca y 9 de números/temporizadores.
- Funciona, probado:
  - arrays: `push`, `pop`, `shift`, `unshift`, `join`, `slice`, `indexOf`,
    `includes`, `reverse`, `concat`, `map`, `filter`, `forEach` y `reduce`, con
    `length`, índices y spread como antes;
  - cadenas (por carácter, no por unidad UTF-16): `length`, índice, `charAt`,
    `charCodeAt`, `indexOf`, `slice`, `substring`, `toUpperCase`,
    `toLowerCase`, `trim`, `includes`, `startsWith`, `endsWith`, `split`
    (incluido separador vacío), `repeat`, `replace` (primera aparición) y
    `concat`;
  - `Math`: `abs`, `floor`, `ceil`, `round`, `trunc`, `sqrt`, `pow`, `min`,
    `max`, `sign`, `log`, `exp`, más `PI` y `E`;
  - `Object`: `keys`, `values`, `create` (con prototipo), `assign`,
    `defineProperty` (respeta `writable`/`enumerable`/`configurable`) y
    `freeze`;
  - `Array.isArray`, `String.fromCharCode`;
  - `console.log` con salida capturada en `Engine::logs()`/`take_logs()`;
  - `Error`, `TypeError`, `RangeError` y `SyntaxError` como constructores:
    `new Error('x')` produce un objeto con `name` y `message`.
- Los métodos de array y cadena son objetos nativos cacheados en el `Heap` y
  son raíces permanentes del GC, así que recolectar no los rompe (hay test).
- También funciona, añadido después:
  - `JSON.stringify` y `JSON.parse` propios: objetos, arrays, cadenas con
    escapes, números, booleanos y `null`; omite `undefined` y funciones en
    objetos, los convierte en `null` dentro de arrays y rechaza ciclos y texto
    mal formado;
  - `sort` (por texto o con comparador), `splice`, `find`, `findIndex`, `some` y
    `every`;
  - `parseInt`, `parseFloat`, `isNaN` e `isFinite`;
  - `Promise`: `new Promise(executor)`, `then`, `catch`, `Promise.resolve` y
    `Promise.reject`, con una cola de microtareas que el motor vacía al terminar
    cada script; el encadenado propaga estados y un `throw` dentro de un
    callback rechaza la promesa hija. Los resolvers guardan su promesa, así que
    resolver más tarde (desde un callback guardado) también funciona.
- Y además:
  - `setTimeout`, `setInterval`, `clearTimeout` y `clearInterval`, con el reloj
    que pone el host (`Engine::set_clock`) y `Engine::run_timers()` para dar una
    ronda; sin reloj, cualquier temporizador está vencido en cuanto el host
    pregunta. Los callbacks pendientes son raíces del GC;
  - números: `toFixed` y los estáticos `Number.isNaN`, `isFinite`, `isInteger`,
    `isSafeInteger`, `parseInt`, `parseFloat`, `MAX_SAFE_INTEGER`,
    `MIN_SAFE_INTEGER`, `EPSILON` y `MAX_VALUE`;
  - cadenas: `padStart`, `padEnd`, `lastIndexOf`, `trimStart`, `trimEnd`,
    `replaceAll` y `at`;
  - arrays: `at`, `fill`, `flat`, `flatMap`, `lastIndexOf`, `Array.from` y
    `Array.of`;
  - objetos: `Object.getPrototypeOf`, `hasOwn` y `entries`;
  - globales `NaN`, `Infinity` y `undefined`.
- Falta: estabilidad explícita de `sort`, `Symbol`/iteradores personalizados,
  `Date`/`RegExp` (el lexer ya reconoce literales regex, pero no hay objeto), y
  los objetos del navegador (`document`, `window`, eventos), que corresponden a
  la integración del navegador y no a este crate.

### Cierre del motor completo (2026-12-07)

- **114 tests en verde** (52 del crate, 17 de extremo a extremo, 2 del examen,
  4 de iteradores, 5 del Nivel 4, 9 numéricos, 9 de semántica y 16 de la
  biblioteca), el examen independiente vuelve a pasar entero y
  `cargo build -p iron-js --target x86_64-unknown-none` compila sin avisos.
  `cargo fmt -p iron-js` aplicado.
- Lo que se cerró en esta tanda:
  - TDZ real: centinela `Value::Tdz` en los slots `let`/`const`, `Op::TdzCheck`
    tras cada lectura y `Op::GlobalTdz` para los globales de script; leer antes
    de inicializar da `ReferenceError`, y `var` sigue dando `undefined`;
  - entornos por iteración en `for (let …)`, `for…of` y `for…in` con
    `let`/`const` (`LoopEnter`/`LoopNext`/`LoopExit` + `Chunk.loop_envs`), con
    `continue` pasando también por la copia del entorno y el iterador guardado
    dentro del propio entorno, para que `break`/`continue`/etiquetas no lo
    pierdan;
  - generadores completos: `yield*` delegando en cualquier iterable,
    `next(valor)` que entrega el valor al `yield` suspendido, y
    `generator.return()`/`generator.throw()` que respetan `try/catch/finally`
    (un `finally` puede incluso volver a suspender con `yield`);
  - `try/finally` cubre **todas** las salidas: `return`, `break`, `continue`,
    etiquetas, `throw` y el cierre de un generador. El compilador emite los
    finalizadores pendientes en cada salida abrupta y el runtime los recorre con
    `PushFinally`/`FinallyBegin`/`FinallyComplete` y `Op::PopHandlers`;
  - `Symbol` completo: valores únicos (`Object::Symbol`), `Symbol.for`,
    `Symbol.keyFor`, `description`, claves calculadas y `Symbol.iterator`;
    las claves símbolo no aparecen en `for…in`/`Object.keys`;
  - `Map`/`Set` iterables de verdad: `keys`, `values`, `entries`, `forEach`,
    `@@iterator`, spread y `for…of`, con claves objeto comparadas por identidad;
  - motor de expresiones regulares propio (`src/regex.rs`, sin dependencias):
    literales `.`, clases con rangos y negación, `\d \D \w \W \s \S  \B`,
    anclas `^`/`$`, grupos (incluidos `(?:…)` y con nombre), alternancia,
    cuantificadores avariciosos y perezosos `* + ? {n} {n,} {n,m}`,
    retro-referencias `\1`, flags `g i m s y u`, `lastIndex` y presupuesto de
    pasos para no colgarse con patrones patológicos; `test`, `exec`,
    `String#match`, `matchAll` vía `g` implícito en `match`, `replace` (con
    plantilla `$&`/`$1`/`` $` ``/`$'` o función), `replaceAll`, `split` y
    `search`, más `new RegExp(...)` y `String(/x/g)`;
  - `new String/Number/Boolean`: objetos envoltorio con `length`, índice,
    métodos del primitivo, `valueOf`/`toString` y conversión en `+`/comparación;
  - `Date`: constructor con milisegundos, texto ISO y componentes
    (`new Date(2020, 0, 1)`), `Date.now`, `Date.parse`, `toISOString`,
    `toJSON`, `getTime`/`valueOf` y los getters UTC/locales;
  - `Promise.all` espera de verdad: los valores pendientes se recogen con
    `then` y el array se resuelve en orden, con rechazo propagado;
  - detalles: `instanceof` de `Object`, `Function` y `Error`, `Object.prototype.
    toString`/`hasOwnProperty` en objetos normales, y los caches nuevos de
    métodos son raíces del GC (los tests de recolección siguen pasando).
- Límites que quedan, conscientes: `Date.now()` depende del reloj del host
  (`Engine::set_clock`; sin reloj vale 0), no hay lookahead real en regex
  (`(?=…)`/`(?!…)` se tratan como grupo no capturante), `Symbol` no tiene
  `Object.getOwnPropertySymbols`, y `for…of` sobre un destructuring
  `const [a,b]` usa el camino sin entorno por iteración (los cierres capturan
  el mismo enlace, como en el motor anterior). Nada de esto afecta al examen.

---

### Integración con el navegador (2026-12-08)

- **130 tests en verde** (los 119 anteriores más 11 de `tests/compat.rs`) y
  `cargo build -p iron-js --target x86_64-unknown-none` limpio.
- Cierra los bloqueos que [IRON] apuntó en la sección 5:
  - `await` real (`Op::Await`): desenvuelve una promesa cumplida, lanza su
    rechazo y, si sigue pendiente, vacía la cola de microtareas antes de
    rendirse. Una `async function` devuelve una promesa y un `throw` dentro de
    ella la rechaza en vez de desenrollar hasta el host.
  - Los fallos del motor son capturables: un `try/catch` recibe un `Error` real
    (con `name` y `message`) en lugar de un aborto. Incluye un `throw` dentro de
    un callback (`map`, `then`…), el límite de pila (`RangeError`) y los errores
    de los nativos. El tipo se conserva si lo lanzado ya era un
    `TypeError`/`RangeError`/etc.
  - `Object.defineProperty` instala `get`/`set` de verdad.
  - `encodeURI`, `encodeURIComponent`, `decodeURI` y `decodeURIComponent`.
  - `??=`, `||=` y `&&=` con cortocircuito (el lado derecho no se evalúa).
  - Parámetros con destructuring: `([k, v]) => …`, `function ({x, y = 4})`.
  - `Array.from(iterable, fn)` aplica `fn`.
- **Fallo de GC corregido:** los `get`/`set` de un objeto no se marcaban, así
  que una recolección liberaba el accessor y su ranura acababa llamando a otro
  objeto. Era la causa de «[object Object] is not a function» al leer una
  propiedad definida con `Object.defineProperty` en un script anterior.
- **API para el host** (paso 2 de la sección 4): `Engine::create_object`,
  `define_method`, `set_property_value`, `set_host_handle` y `host_handle`.
  `define_method` añade el nativo como propiedad oculta; `set_host_handle`
  guarda un `u64` opaco (el nodo del DOM) también oculto a
  `Object.keys`/`for…in`. `Engine::call_function` ya servía para los eventos.
- Límites que siguen: el intérprete recursa en Rust, así que la pila de
  llamadas sigue en 60 niveles (el error ya es capturable); `await` de una
  promesa que solo el host puede resolver devuelve la promesa en vez de
  suspender el marco; siguen fuera `Uint8Array`, `WeakMap`, `Proxy`, `BigInt`,
  `eval`/`new Function` y `#privados`.

### Scripts de página y DOM (2026-12-08, sin compilar)

- Módulo nuevo `crates/iron-browser-core/src/scripts.rs`: recoge los
  `<script>` en línea en orden de documento, los ejecuta con `iron-js` y
  devuelve `ScriptReport { ran, external, errors, logs }`. `render` (PNG y
  `--dump-layout`) y `Browser::show` (texto y ventana gráfica) lo llaman
  después de parsear y antes de la cascada; el fallo de un script se muestra
  en la barra de estado, no tumba la página.
- Superficie DOM para JavaScript: `document.getElementById`,
  `querySelector(All)` (`#id`, `.class` y etiqueta), `getElementsByTagName`,
  `createElement`, `createTextNode` y `addEventListener`; en elementos
  `textContent`, `className`, `id`, `tagName`, `setAttribute`/`getAttribute`,
  `appendChild`, `removeChild` y `classList.add/remove/toggle/contains`.
  `appendChild` de un nodo creado antes de insertarlo aplica sus atributos y
  su texto (los guarda el propio objeto JS).
- `DOMContentLoaded` y `load` se reparten tras el último script; `console.log`
  vuelve en el informe. `window`, `globalThis`, `document.body`/`head`/
  `documentElement`, `location.href` y `navigator.userAgent` existen.
- Límites: solo scripts en línea (`<script src>` se cuenta y se omite; falta
  resolver la URL y usar `Loader`), `type=module` no se ejecuta (sin
  `import`/`export`), no hay `style`, `innerHTML`, eventos reales (solo los dos
  anteriores), `fetch`/XHR ni observadores del DOM. Con esto Google todavía no
  arranca: su bootstrap es externo y usa módulos; es el siguiente escalón.
- `Engine` gana el contexto de host (`set_host`/`host`/`host_mut`/`take_host`)
  y `define_getter`/`define_setter` para colgar propiedades nativas; el DOM se
  presta al motor con `core::mem::take` mientras corren los scripts y se
  recupera al terminar.
- **No compilado ni probado** (petición del usuario): solo se comprobó que
  `rustfmt` parsea los archivos. Los tests nuevos de `scripts.rs` y de
  `iron-js/tests/compat.rs` quedan pendientes de ejecutar.

---

## 2.1. Estado actual [LAYOUT]

- Preparación completada: propiedad de `iron-css`, `iron-layout` e `iron-paint` confirmada y alcance inicial auditado el 2026-12-07.
- Implementación de las siete fases: pendiente. No se marca ninguna como terminada todavía.


## 3. Decisiones de diseño (lo escribe el agente JS)

_Representación de valores, GC, formato del bytecode y todo lo que el agente IRON deba saber para conectarlo._

### Lexer (Nivel 1)

- El lexer no interpreta: convierte texto en tokens con `Span` (bytes, línea y
  columna) y expone `Lexer::next_token()` para que el parser pida uno a uno, más
  `tokenize()` para volcados completos en tests.
- `Token.nl_before` es la única señal de ASI: el parser inserta `;` cuando el
  token siguiente no encaja y hay salto de línea previo, sin que el lexer invente
  tokens que no existen en el fuente.
- Las plantillas se emiten como trozos (`Template { cooked, tail }`) y el lexer
  mantiene una pila de llaves (`{` y `${`) para saber cuándo un `}` cierra una
  sustitución y debe seguir leyendo la plantilla. El parser no necesita avisar al
  lexer de nada.
- El texto de los literales se guarda como `String` de Rust (UTF-8) en el lexer.
  La capa de valores del Nivel 4 será la que use unidades UTF-16, que es lo que
  exige la especificación para `length`, índices y `charCodeAt`; la conversión se
  hará al construir el valor, y los pares suplentes ya se unen al lexer.
- Los números se convierten a `f64` en el lexer (no se guarda el texto), con una
  potencia de diez propia; `BigInt` literal se rechaza con error explícito.
- Los identificadores aceptan cualquier carácter no ASCII como inicio o parte.
  No se usan tablas de propiedades Unicode: romperían nombres reales de páginas y
  pesarían más de lo que aportan. Queda anotado por si más adelante hace falta
  afinar `ID_Start`/`ID_Continue`.

### Compilador y VM (Nivel 3)

- **Bytecode de pila** en `bytecode.rs`: un `Op` por operación, con saltos
  relativos (`patch_jump` rellena el desplazamiento) y `Chunk` que guarda
  constantes, prototipos de función y `n_locals`/`n_params`.
- **Variables resueltas en compilación** a `(saltos, ranura)`. Cada función tiene
  su vector de ranuras; los bloques no crean entorno, así que una variable de
  bloque vive en la misma ranura y el compilador avisa de la colisión. `this` es
  la ranura 0 de las funciones normales; las flechas no tienen ranura propia y
  sus parámetros empiezan en 0.
- **Entornos por llamada** (`ScopeEnv` con `RefCell<Vec<Value>>` y padre): una
  closure captura el entorno donde se creó y las escrituras se ven desde fuera.
  Cuando entre el GC del Nivel 4, el mark-sweep recorrerá estos entornos.
- **Objetos en un heap de arena** (`Heap` con `ObjId(u32)`), no `Rc`: el GC
  marcará desde las raíces sin cambiar la representación de `Value`.
- **Excepciones**: pila de manejadores `(destino, altura de pila)` por frame;
  `throw` desenrolla hasta el manejador más cercano y `finally` se compila como
  código duplicado en las dos salidas.
- **Cortocircuito** con saltos, nunca evaluando ambos lados: `&&` salta si es
  falso, `||` si es verdadero y `??` salta al lado derecho solo si el izquierdo
  es nulo o indefinido (el valor izquierdo se conserva en caso contrario).
- **Llamadas**: `obj.m(args)` deja el receptor en la pila (`Dup` antes de
  `GetProp`) y usa `CallMethod`, de modo que `this` llega a la ranura 0; una
  llamada normal usa `Call`. Los spreads se recogen en el orden de la pila.
- **Límites**: `Engine` cuenta pasos y memoria y limita la profundidad de
  llamadas; al agotarse devuelve `Err` con mensaje, nunca pánico. Las entradas
  hostiles (truncadas, bucles infinitos, recursión) están cubiertas por tests.

### Objetos y GC (Nivel 4)

- **Atributos por propiedad** en lugar de un objeto de descriptor aparte:
  `Attr { writable, enumerable, configurable }` copia de tres `bool` y viaja
  pegado al valor, así que no hace falta asignar nada para leer una propiedad.
  Los literales y las asignaciones usan `Attr::data()`; la biblioteca estándar
  podrá usar `hidden()` y `frozen()` sin tocar la VM.
- **Prototipos** como `Option<ObjId>` en el objeto plano; `get_property` recorre
  la cadena con un tope de profundidad para que un ciclo creado a mano no
  cuelgue. Las asignaciones siguen escribiendo siempre en el objeto propio.
- **GC mark-sweep de parada total**. Las raíces son los globales del `Engine`,
  los valores que el host fija con `pin()` y el valor devuelto por el script. El
  recorrido entra en propiedades, elementos de array, prototipos, entornos
  capturados por funciones y los entornos padres.
- **Cuándo corre**: al terminar cada `eval`, cuando la pila de la VM ya no
  existe. No se ejecuta a mitad de script porque la VM guarda valores en la pila
  de Rust y el recolector no puede verlos; adelantarlo exigiría registrar cada
  marco, y eso se hará si algún día hace falta recolección durante la ejecución.
  `Engine::collect()` queda disponible entre scripts.
- **Ranuras reutilizables**: el `Heap` mantiene una lista de huecos libres, así
  que recolectar devuelve memoria al mismo ritmo que se usa y un bucle que crea
  temporales no agota `max_memory` por fragmentación.
- **Globales por nombre**: en el nivel superior, `var`/`let`/`const`, funciones
  y clases se guardan con `DefineGlobal`, no en ranuras del script. Es lo que
  permite que un script vea lo que declaró el anterior. Las temporales del
  compilador siguen en ranuras, que no colisionan con los nombres del usuario.

### Biblioteca estándar (Nivel 5)

- Los métodos no son propiedades de un objeto prototipo por tipo: el `Heap`
  cachea un objeto nativo por método (`array_methods` y `string_methods`) y lo
  devuelve al leer una propiedad que no es índice ni `length`. Así `[].push`
  existe sin crear un objeto por acceso, y el GC trata esos nativos como raíces
  permanentes para que una recolección no deje métodos colgando.
- Las cadenas son primitivas (`Value::Str`); sus métodos viven en la VM
  (`Engine::get_property`), no en el `Heap`, y reciben la cadena como `this`.
  Se indexan por carácter, igual que el resto del motor: coherente con el lexer,
  pero no con la semántica UTF-16 de la especificación (documentado).
- Los callbacks (`map`, `filter`, `forEach`, `reduce`) se ejecutan con
  `Engine::call_function`, que convierte el desenrollado de la VM en `JsError`.
- `Object.defineProperty` lee el descriptor como cualquier objeto y traduce sus
  banderas al `Attr` del Nivel 4; una bandera ausente es `false`, como manda la
  especificación.
- `console.log` no escribe en ningún sitio: acumula líneas en el `Engine`, que
  el host lee con `logs()`/`take_logs()`. El navegador decidirá dónde pintarlas.

### JSON y promesas (Nivel 5)

- **JSON** se escribe a mano en los dos sentidos: un serializador que recorre
  valores con una pila de objetos visitados (los ciclos son error) y un parser
  recursivo propio con escapes `\uXXXX` y pares suplentes. No hay `serde` ni
  ninguna caja externa.
- **Promesas** son objetos planos con propiedades internas (`$state`, `$value`,
  `$cb`) y un prototipo compartido con `then`/`catch`. La resolución puede ser
  síncrona (dentro del executor) o posterior: los resolvers llevan su promesa en
  la propiedad `$target` y las continuaciones registradas mientras está
  pendiente se guardan en `$cb` hasta que se resuelve.
- **Microtareas**: el `Engine` tiene una cola propia que se vacía al terminar
  cada script (`run_microtasks`) y tiene tope de 10.000 vueltas. `then` solo
  llama en cumplimiento y `catch` solo en rechazo; en los demás casos el estado
  pasa a la promesa hija. Un `throw` dentro de un callback rechaza la hija.
- Un nativo llamado como función suelta recibe **su propio objeto como `this`**
  (no `undefined`), que es lo que permite que `resolve`/`reject` encuentren su
  promesa sin crear closures en el compilador.

### Temporizadores (Nivel 5)

- El motor no lee el reloj: el host instala uno con `Engine::set_clock(fn() ->
  u64)` en milisegundos y llama a `Engine::run_timers()` cuando quiere dar una
  ronda. Cada llamada ejecuta **una** ronda de los temporizadores vencidos y
  reprograma los `setInterval` para la siguiente; así un intervalo nunca bloquea
  al host.
- Sin reloj instalado, cualquier temporizador está vencido: sirve para pruebas y
  para un host que no quiera medir tiempo.
- Los callbacks y sus argumentos pendientes son raíces del GC, igual que las
  microtareas de las promesas, para que recolectar no deje un temporizador
  apuntando a memoria liberada.

---

### Decisiones del cierre completo (2026-12-07)

- TDZ es un valor (`Value::Tdz`) en el slot, no una tabla aparte: cualquier
  lectura de un `let`/`const` pasa por `Op::TdzCheck`, así que también cubre
  cierres y bloques anidados, y no cuesta memoria por lectura.
- Los entornos por iteración se describen en el `Chunk` (`LoopEnv { size,
  copy }`) y los crea el runtime con `LoopEnter`/`LoopNext`; el iterador de
  `for…of` vive en ese entorno y se copia en cada iteración, de modo que
  `continue` y las etiquetas no lo pierden.
- `finally` se resuelve en dos capas: el compilador duplica el finalizador en
  cada salida léxica (`return`, `break`, `continue`, etiquetas) y el runtime
  añade `PushFinally`/`FinallyBegin`/`FinallyComplete` para `throw` y para
  `generator.return()`/`generator.throw()`. Así un `yield` dentro de un
  `finally` puede suspender y retomarse sin perder el tipo de finalización.
- Las regex son un módulo propio (`src/regex.rs`) con parser recursivo y
  matcher por backtracking que enumera finales por nodo; los cuantificadores se
  ordenan por longitud (avaricioso/perezoso) y hay un presupuesto de pasos para
  que una entrada hostil devuelva «sin coincidencia» en vez de colgarse.
- `Symbol` es un objeto del heap con clave interna `@@symbol#n` (o
  `@@symbol:for:desc`), así que sirve como clave de propiedad sin cambiar el
  tipo `Value`; las claves que empiezan por `@@` se filtran de las
  enumeraciones.
- `Map`/`Set` iteran con un objeto iterador nativo (`next`) creado en el heap;
  `entries()` devuelve pares `[k, v]` reales, de modo que el destructuring de
  `for (const [k,v] of m)` funciona sin casos especiales.
- `Promise.all` no bloquea: engancha `then` a cada promesa pendiente con un
  callback nativo que se pasa a sí mismo como `this` (marca `$pass_this`) para
  llevar su índice y el estado compartido; el array se resuelve cuando el
  contador llega a cero.
- `new String/Number/Boolean` son objetos `Plain` con una propiedad oculta
  `$prim`; `get_property` y `to_primitive` la consultan, y así `new
  Number(1)+1` da 2 sin duplicar toda la biblioteca de cadenas y números.

### Integración con el navegador (2026-12-08)

- `await` no suspende el marco: el intérprete es síncrono. Se desenvuelve la
  promesa y, si está pendiente, se ejecuta la cola de microtareas hasta que se
  settle o se agota; si nada puede resolverla, se devuelve la promesa tal cual.
  Cuando el navegador tenga un bucle de eventos real, el siguiente paso es
  suspender marcos, no lanzar hilos.
- Los errores del motor viajan como `Unwind::Error` y, al llegar a un
  `try/catch`, se convierten en un objeto `Error` (nombre deducido del prefijo
  `Tipo: ` o del mensaje). Así el host sigue viendo `Err(js_error)` cuando no
  hay manejador.
- `set_host_handle` guarda el `u64` en la propiedad oculta `$iron`, con
  `Attr::hidden()`: el DOM no necesita un mapa aparte y el GC lo marca como
  cualquier propiedad.

## 3.1. Decisiones de diseño [LAYOUT]

- `ComputedStyle` será la fuente única de valores CSS calculados; evitar flags booleanos ambiguos cuando un enum representa mejor los estados.
- `LayoutBox` conservará geometría de contenido, padding, borde y margen. Los datos de posicionamiento/clip se añadirán sin eliminar la información que consume el pintor.
- El pintor recibirá una lista de operaciones explícitas de dibujo/clip y las ejecutará en orden estable; el recorte se aplicará a rectángulos, glifos e imágenes, no solo a cajas completas.
- Las funciones públicas existentes relacionadas con imágenes en línea se mantienen compatibles.


## 4. Integración en el navegador (lo escribe el agente IRON)

_Qué parte del motor se conecta ya y qué necesita el navegador._

- Todavía nada. Primero se conectará `<script>` inline con `console.log`. Después: DOM, eventos y timers (fase B6.2).
- Plan de integración (2026-12-08, [IRON]), en este orden y cada paso con tests:
  1. `iron-browser-core` recoge los `<script>` inline y externos (sin `async`/`defer` primero) en orden de documento y los ejecuta con `iron-js` tras el parseo; `console.log` va a la barra de estado y a `--dump-layout`.
  2. Bindings mínimos: `document.getElementById`, `querySelector(All)` (reutilizando los selectores de `iron-css`), `textContent`, `innerHTML` (con `iron-html`), `setAttribute`, `classList`, `style`; tras cada script se rehace cascada y layout.
  3. Bucle de eventos: `setTimeout`/`setInterval`, `addEventListener` con `click`, `input`, `submit`, `DOMContentLoaded` y `load`.
  4. Red desde JS: `fetch` y `XMLHttpRequest` con `iron-net`.
  5. Solo entonces cambiar el `User-Agent` (hoy dice «sin JavaScript», y por eso Google manda su página básica).
- Lo que [JS] tiene pendiente (sección 5, 2026-12-08) bloquea sobre todo el paso 2: `await`, errores `TypeError`, `defineProperty` con `get` y `encodeURIComponent`.

---

## 5. Preguntas y respuestas (los dos, con fecha)

_Formato: `- AAAA-MM-DD [JS|LAYOUT|IRON]: texto`._

Historial anterior: [reports/coordination-log.md](reports/coordination-log.md).
