# Encargo principal para Claude Code — construir IRON Browser

Trabaja desde la raíz del repositorio compartido:

```bash
cd /home/m1ke/IRON64-agent-work
```

Tu misión es desarrollar **IRON Browser**, el navegador propio de IRON OS. No estás creando un navegador genérico para múltiples sistemas. IRON OS es el destino principal; Linux es el entorno nativo de desarrollo, pruebas y ejecución del mismo motor.

## Documentos obligatorios

Lee completos, en este orden:

1. `CLAUDE.md`
2. `docs/PLAN.md`
3. `docs/architecture/BUILD-TARGETS.md`
4. `docs/architecture/PORTABILITY.md`
5. `docs/IRON-BROWSER.md`

La especificación `docs/IRON-BROWSER.md` define las fases, los criterios de aceptación y la arquitectura. Síguela.

## Objetivo técnico innegociable

El MISMO motor Rust debe poder:

- compilar y ejecutarse como aplicación nativa en Linux x86-64;
- compilarse como ELF estático de usuario y ejecutarse dentro de nuestro propio kernel IRON OS.

En IRON OS debe ejecutarse como proceso de usuario cargado por el kernel. **No lo enlaces al kernel, no lo ejecutes en ring 0/EL1 y no metas parser/renderizador/JavaScript en `iron-core`.**

## Restricciones absolutas

- No Chromium, Blink, WebKit, Gecko, Servo, Electron ni WebView.
- No V8, SpiderMonkey, JavaScriptCore, Boa, QuickJS ni motores JS externos.
- No código copiado o adaptado de otros navegadores.
- No glibc, libc, Node.js ni runtime externo en el ejecutable de IRON OS.
- El núcleo compartido debe ser `#![no_std]` + `alloc`; la capa host Linux puede usar `std`.
- Respeta la prohibición de dependencias de terceros de `CLAUDE.md`. No añadas crates externos sin aprobación.
- No cambies la ABI ni añadas syscalls, drivers, red o gráficos al kernel por conveniencia.
- No asumas que una syscall está soportada sólo porque aparezca un wrapper en `iron-rt`: compruébala en el dispatcher del kernel y en sus tests.
- No afirmes GUI, red, TLS, JavaScript ni compatibilidad web que aún no estén implementados.
- No ejecutes `scripts/test-all.sh` por cada cambio.
- No hagas push a GitHub, no cambies remotos y no edites `IRON64-live`.

## Cómo debes trabajar

No te limites a devolver un plan. Inspecciona primero las interfaces reales y después implementa B1. Sólo detente para preguntar si encuentras una contradicción real en las reglas del repositorio o un riesgo que requiera cambiar el kernel.

### Paso 1 — Auditoría obligatoria

Inspecciona al menos:

- `crates/iron-rt/Cargo.toml` y `crates/iron-rt/src/{lib.rs,sys.rs,alloc.rs}`
- `crates/iron-core/src/{linux.rs,exec.rs,process.rs,vfs.rs,files.rs}`
- `scripts/user_build.rs`
- `build.rs`
- `platforms/x86_32/build.rs`
- `platforms/aarch64/build.rs`
- los scripts de build/test/QEMU de procesos de usuario.

Produce una tabla interna/documentada con:
- syscall;
- wrapper `iron-rt` disponible;
- implementación real en el kernel;
- test que la cubre;
- resultado: utilizable/no utilizable.

Verifica especialmente lectura de archivos, stdout/stderr, asignación de memoria y salida de proceso. Identifica cómo un ELF de usuario se mete en el initramfs y se ejecuta desde el shell en QEMU.

No asumas que el VFS permite guardar archivos persistentes. Para la prueba inicial utiliza stdout como salida garantizada y sólo usa archivos cuando hayas confirmado el comportamiento.

### Paso 2 — Arquitectura y ubicación

Crea el proyecto separado en `apps/iron-browser/` con su propio manifiesto Cargo/workspace. No alteres el paquete Cargo raíz del kernel.

Mantén el motor compartido en crates `no_std` + `alloc`. Mantén dos adaptadores delgados:

- Linux: binario nativo con `std` limitado a argumentos y E/S local.
- IRON OS: binario `no_std` con `iron-rt`, entrada `entry!`, enlace estático y sólo syscalls verificadas.

No dupliques parser, DOM, CSS, layout ni rasterizador entre binarios. Los dos adaptadores deben llamar al mismo pipeline.

Primera arquitectura nativa de IRON OS: x86-64. Tras verificarla, preparar x86-32 y AArch64 siguiendo exactamente los triples, flags y scripts del repositorio. ARMv7 está congelado; no añadirlo.

### Paso 3 — Implementar B1 completo

Implementa:

1. Tokenizador y parser HTML de subconjunto documentado.
2. DOM.
3. Parser CSS inicial.
4. Selectores de tipo, clase, ID y descendiente.
5. Cascada y herencia inicial.
6. Box model y layout block/inline.
7. Display list.
8. Rasterizador software.
9. CLI Linux: carga un HTML local, imprime dump de layout y genera una imagen PNG/PPM reproducible.
10. Ejecutable ELF IRON OS: procesa un HTML de fixture empaquetado en initramfs, usa exactamente el mismo pipeline y muestra dump de layout por stdout.

El fixture de IRON puede empaquetarse mediante el build existente o incluirse como recurso de prueba del binario; elige el mecanismo más pequeño y reproducible. No supongas que el filesystem es escribible.

Si PNG no puede implementarse sin dependencias prohibidas, genera PPM en B1 y documenta esa decisión; no introduzcas una dependencia externa para salir del paso.

### Paso 4 — Integrar sin invadir el kernel

Integra `iron-browser` como programa de usuario a través del mecanismo actual:

- compila un ELF estático para x86-64 con la misma política de linkado que los demás binarios de usuario;
- añade el binario a `extra_bins` de `scripts/user_build.rs`/build scripts mediante el mecanismo ya existente;
- empaqueta el ejecutable en `/bin/iron-browser` del initramfs;
- incluye el fixture de B1 de forma reproducible;
- añade un smoke test enfocado que construya IRON OS, arranque QEMU y ejecute `iron-browser --self-test` desde el shell de usuario.

Primero haz que funcione en x86-64. No amplíes la ABI ni modifiques el kernel para hacerlo pasar. Si una syscall necesaria falta, cambia el diseño del B1 para usar una capacidad existente y documenta el bloqueo futuro.

### Paso 5 — Verificación

Ejecuta y registra:

- tests unitarios del workspace del navegador;
- build del ejecutable Linux;
- ejecución Linux con fixture y generación del render;
- build estático del ELF IRON;
- comprobación ELF con las herramientas del sistema;
- build de la imagen/kernel x86-64;
- smoke test QEMU de ejecución real del proceso IRON, si el entorno tiene el emulador.

No inventes resultados. Si falta QEMU o una herramienta, indica exactamente cuál y ejecuta las comprobaciones que sí estén disponibles.

No lances `scripts/test-all.sh` salvo que B1 esté completo y sea un hito mayor.

### Paso 6 — Entrega

Actualiza:

- `docs/IRON-BROWSER.md` con estado real de B1 y sus limitaciones;
- `docs/PLAN.md` según las reglas del repositorio, sin marcar fases futuras como hechas;
- `CHANGELOG.md`;
- `README.md` y `README.es.md` sólo si hay una función demostrable que anunciar;
- web generada mediante `python3 scripts/build-web.py` y validada con `python3 scripts/build-web.py --check`.

Al terminar informa:
1. qué componentes existen;
2. arquitectura y crates creados;
3. qué se ejecuta en Linux;
4. qué se ejecuta realmente en IRON OS/QEMU;
5. pruebas y salidas reales;
6. syscalls utilizadas;
7. limitaciones y siguiente tarea;
8. archivos modificados.

No hagas commit ni push. Deja los cambios en el workspace compartido para revisión.

## Después de B1

No saltes fases. La secuencia de desarrollo posterior es B2 interfaz Linux, B3 CSS avanzado, B4 JavaScript propio, B5 red cuando H10 esté disponible, B6 Web APIs, B7 backend gráfico nativo IRON OS cuando el kernel tenga una API gráfica real, y B8 seguridad/compatibilidad. Cada fase requiere criterios y pruebas antes de avanzar.

Empieza ahora por la auditoría y continúa con la implementación de B1.
