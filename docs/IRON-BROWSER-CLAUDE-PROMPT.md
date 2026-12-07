# Prompt de trabajo para Claude Code — IRON Browser

Copia este encargo en Claude Code desde la raíz del repositorio `/home/m1ke/IRON64-agent-work`.

---

Estás trabajando en IRON OS. Tu tarea es desarrollar el proyecto extra **IRON Browser**, un navegador web y motor web propio, escrito en Rust y construido desde cero.

## Lee primero

1. `CLAUDE.md` — reglas obligatorias del repositorio.
2. `docs/PLAN.md` — roadmap general de IRON OS.
3. `docs/IRON-BROWSER.md` — especificación y fases del navegador. Este documento gobierna el alcance del navegador.

## Restricciones absolutas

- No uses Chromium/Blink, WebKit, Gecko, Servo, Electron ni WebView.
- No uses V8, SpiderMonkey, JavaScriptCore, Boa, QuickJS ni otro motor JavaScript externo.
- No copies ni adaptes código de motores existentes.
- HTML, DOM, CSS, layout, rasterizador y, en su fase, JavaScript VM deben ser implementaciones nuestras.
- No modifiques el kernel, `crates/iron-core`, syscalls ni el scheduler para hacer avanzar el navegador.
- No des por existentes APIs de IRON OS que no estén implementadas y documentadas.
- No introduzcas dependencias sin explicar para qué sirven, licencia, mantenimiento y por qué no sustituyen un componente que debemos escribir nosotros.
- No ejecutes `scripts/test-all.sh` en cada iteración. Usa pruebas focalizadas.

## Primera tarea: B1 solamente

Antes de escribir código:

1. Inspecciona la estructura actual del repositorio y las convenciones Cargo.
2. Propón dónde ubicar el workspace del navegador sin mezclarlo con el kernel.
3. Identifica riesgos de dependencias y compatibilidad futura con `no_std`/`alloc` en IRON OS.
4. Presenta un plan breve y los archivos que crearás.

Después implementa B1 según `docs/IRON-BROWSER.md`:

- parser/tokenizador HTML;
- DOM;
- parser CSS básico;
- selectores básicos y cascada;
- box model y layout block/inline;
- display list;
- rasterizador por software;
- herramienta CLI que lea HTML local y genere PNG en Linux.

No empieces B2, JavaScript, red, GPU ni integración con IRON OS hasta que B1 cumpla sus criterios de aceptación.

## Forma de trabajar

- Mantén crates pequeños, APIs explícitas y errores tipados.
- Evita `unsafe` salvo necesidad demostrada y documentada.
- Escribe tests junto a cada módulo.
- Añade fixtures HTML/CSS y una prueba de renderizado reproducible.
- Documenta exactamente qué subconjunto HTML/CSS soportas y qué no.
- No afirmes compatibilidad con webs modernas.
- No alteres trabajo ajeno ni archivos fuera del alcance sin justificarlo.
- Al finalizar, muestra resumen, arquitectura, dependencias, comandos ejecutados, resultados de tests, limitaciones y lista de archivos modificados.
- No hagas push ni cambies remotos. Deja los cambios preparados para revisión y commit.

Empieza inspeccionando el repositorio. Si detectas un conflicto entre esta instrucción y las reglas de `CLAUDE.md`, detente y explica el conflicto antes de modificar archivos.
