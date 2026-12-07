# IRON Browser — especificación y roadmap

**Tipo:** proyecto extra e independiente de IRON OS  
**Lenguaje del motor:** Rust  
**Objetivo:** construir desde cero un navegador web propio, cuyo motor pueda ejecutarse primero en Linux y, cuando IRON OS tenga las capacidades necesarias, también como programa de usuario en IRON OS.

## 1. Reglas no negociables

- No integrar ni reutilizar Chromium/Blink, WebKit, Gecko, Servo, Electron ni WebView.
- No integrar motores JavaScript existentes: V8, SpiderMonkey, JavaScriptCore, Boa, QuickJS u otros.
- El parser HTML, DOM, CSS, layout, motor JavaScript y renderizador serán implementaciones propias.
- No copiar ni adaptar código de otros motores de navegador.
- El navegador es una aplicación de usuario. No añadir código específico del navegador al kernel ni a `crates/iron-core`.
- No fingir compatibilidad: cada función se marca como implementada sólo cuando tiene pruebas reproducibles.
- El desarrollo del navegador no bloquea H9 (Node.js), H10 (red), H12 (Claude Code) ni otros hitos de IRON OS.
- Toda dependencia nueva requiere justificar su necesidad, licencia, mantenimiento y compatibilidad futura. Las dependencias no pueden sustituir ninguno de los motores que hemos decidido implementar nosotros.

## 2. Arquitectura

El motor se organiza en crates Rust independientes, agrupados en un workspace separado del kernel. Los nombres son una propuesta inicial y pueden ajustarse tras inspeccionar las convenciones del repositorio.

| Crate | Responsabilidad |
|---|---|
| `iron-browser` | Aplicación, navegación y gestión de pestañas (en fases posteriores) |
| `iron-html` | Tokenización y parsing HTML |
| `iron-dom` | Nodos, árbol DOM, atributos y eventos |
| `iron-css` | Tokenización, parsing, selectores y cascada CSS |
| `iron-layout` | Box model, flujo, geometría y layout |
| `iron-paint` | Display list y rasterización por software |
| `iron-js` | Lenguaje, parser, bytecode/VM, runtime y GC propios |
| `iron-net` | URLs, HTTP/HTTPS y carga de recursos |
| `iron-platform` | Interfaces para archivos, memoria, reloj, entrada, pantalla y red |

La estructura exacta debe seguir las convenciones del repositorio, pero mantenerse fuera de `crates/iron-core`.

## 3. Separación de plataformas

El motor no debe depender directamente de syscalls de Linux ni de IRON OS. La capa `iron-platform` define contratos pequeños y explícitos.

Backends previstos:

- **Linux:** entorno inicial para compilar, depurar, probar archivos locales y renderizar a PNG; más adelante ventana y entrada.
- **IRON OS:** backend futuro, implementado sólo contra APIs/syscalls que existan realmente y estén documentadas.

No asumir que IRON OS dispone ya de sockets, TLS, threads, ventanas, GPU, ratón, fuentes del sistema o aceleración gráfica. Si una capacidad falta, el backend debe devolver un error explícito o dejar esa función deshabilitada.

## 4. Roadmap B1–B8

### B1 — HTML y renderizado inicial

- Tokenizador y parser HTML para un subconjunto documentado.
- Árbol DOM con nodos de documento, elemento, texto y comentario.
- Parser CSS inicial.
- Selectores básicos: tipo, clase, ID y descendiente.
- Cascada, herencia inicial y valores por defecto.
- Box model y layout block/inline inicial.
- Display list independiente del backend.
- Rasterizador por software.
- Cargar un HTML local y producir un PNG determinista en Linux.

**Criterio de aceptación B1:** los tests del workspace pasan; una colección de fixtures HTML/CSS se convierte en PNG; tests verifican tokens, DOM, selectores, cascada, geometría y primitivas de rasterización. Se documentan las limitaciones del subconjunto.

Fuera de B1: JavaScript, HTTP, HTTPS, pestañas, GPU, flexbox/grid y compatibilidad general con webs modernas.

### B2 — Plataforma gráfica

- Ventana, superficie de dibujo y ciclo de eventos en Linux.
- Entrada de teclado y ratón mediante interfaces de plataforma.
- Fuentes e imágenes con decodificación propia o dependencias auxiliares justificadas que no sean motores web.
- Mantener rasterizador por software como backend de referencia.

### B3 — CSS avanzado

- Flexbox y luego Grid.
- Posicionamiento, overflow, unidades y media queries.
- Tipografía, wrapping, pseudo-clases y recálculo de estilos/layout.
- Pruebas visuales y fixtures de regresión.

### B4 — Motor JavaScript propio

- Lexer, parser y representación intermedia.
- Intérprete/VM y bytecode.
- Tipos, objetos, prototipos, funciones, excepciones y módulos progresivamente.
- Gestión de memoria y garbage collector.
- Event loop y bindings DOM.
- Tests de conformidad del subconjunto ECMAScript implementado.

No se declara compatible con JavaScript moderno completo hasta superar una suite de conformidad amplia.

### B5 — Red

- Parser y normalización de URLs.
- HTTP y HTTPS.
- Carga de documentos y recursos.
- Certificados, validación TLS, timeouts, límites y cancelación.
- Integración sólo mediante la interfaz de red de la plataforma.

### B6 — Web APIs

- Eventos, timers, promesas y módulos.
- Formularios y navegación.
- Canvas 2D.
- Almacenamiento y políticas de origen.

### B7 — Integración con IRON OS

- Backend de archivos y memoria.
- Backend de pantalla, teclado y ratón.
- Backend de red y TLS.
- Proceso de usuario, límites de memoria y aislamiento.
- Pruebas en QEMU y hardware cuando el sistema disponga de los servicios requeridos.

### B8 — Seguridad y compatibilidad

- Aislamiento entre orígenes y pestañas.
- Límites de CPU, memoria, recursos y profundidad de parsing.
- Protección frente a documentos malformados y cargas hostiles.
- Pruebas de regresión, compatibilidad progresiva y estabilidad prolongada.

## 5. Política de calidad

- Cada crate incluye tests unitarios y fixtures.
- Las pruebas visuales deben ser reproducibles; documentar resolución, fuentes y cualquier variación esperada.
- No ejecutar `scripts/test-all.sh` por cada cambio del navegador. Ejecutar tests focalizados del workspace y las comprobaciones pertinentes.
- No modificar archivos generados manualmente.
- No afirmar que una página web arbitraria funciona si sólo se soporta el subconjunto de B1.
- Toda fase se cierra con documentación de APIs, limitaciones, dependencias, tests y comandos para reproducir resultados.

## 6. Relación con el roadmap de IRON OS

IRON Browser es un extra paralelo. Su desarrollo puede comenzar en Linux antes de que IRON OS tenga interfaz gráfica o red. La integración B7 depende de que los hitos del sistema operativo proporcionen las APIs necesarias. El navegador no debe desviar recursos de H9/H10 ni retrasar Node.js y npm.
