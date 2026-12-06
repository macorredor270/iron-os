# Identidad de marca

## Nombres

| Elemento | Nombre |
|---|---|
| Marca | **IRON** |
| Sistema | **IRON OS** |
| Kernel | **IRON Core** |
| Seguridad | **IRON Shield** |
| Recuperación | **IRON Guardian** |
| Terminal | **IRON Shell** |

- **IRON Core:** el kernel (`crates/kernel-core` más la capa de cada arquitectura).
- **IRON Shield:** todo lo que protege el sistema: aislamiento de procesos, sandbox por programa (nivel 2), permisos y la protección de la zona del Guardian.
- **IRON Guardian:** el entorno de rescate que arranca antes que el sistema (`guardian/`).
- **IRON Shell:** la terminal; en H7 pasa a ser un programa de usuario propio.

## Idea

Un sistema **seguro, ultraeficaz y rápido**. «Iron» por la solidez, y porque Rust es óxido de hierro: el sistema está escrito en Rust.

## Logo

Escudo y rayo fundidos en un solo símbolo: el rayo atraviesa el escudo y forma su hueco. Significa seguridad y velocidad a la vez.

- Diseño: **pendiente de recibir** (imagen del logo).
- Versión para la terminal: el mismo símbolo hecho con bloques de texto, visible por puerto serie y en la pantalla VGA de un PC (sólo caracteres de la página de códigos 437).

## Colores

| Uso | Color |
|---|---|
| Principal | Cian eléctrico `#00E5FF` |
| Fondo | Grafito `#111418` |
| Acento (rayo) | Amarillo eléctrico |

En la pantalla de texto (16 colores) se aproximan con cian claro, negro y amarillo.

## Notas

- El nombre «IronOS» lo usa también el firmware libre de los soldadores Pinecil. Es otro ámbito, pero conviene escribir siempre **IRON OS**, con el espacio, y acompañarlo del logo.
- El renombrado del código y los textos (hoy «IRON64») se hará de una vez, junto con el logo.
