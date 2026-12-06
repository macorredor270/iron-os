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

Fichero: `assets/logo/iron-logo.png` (definitivo).

La palabra **IRON** en mayúsculas gruesas, inclinadas hacia delante. La **I es un rayo**: velocidad y energía dentro del propio nombre. Las letras sólidas y redondeadas transmiten robustez y seguridad.

- Monocromo: blanco sobre negro, o negro sobre blanco.
- Versión para la terminal: la misma palabra con bloques de texto, visible por puerto serie y en la pantalla VGA de un PC (sólo caracteres de la página de códigos 437).

## Colores

| Uso | Color |
|---|---|
| Logo | Blanco `#FFFFFF` sobre negro `#000000` |
| Acento (terminal, enlaces) | Cian eléctrico `#00E5FF` |
| Acento (rayo, avisos) | Amarillo eléctrico `#FFD400` |
| Fondo de interfaz | Grafito `#111418` |

En la pantalla de texto (16 colores) se aproximan con blanco brillante, cian claro y amarillo.

## Notas

- El nombre «IronOS» lo usa también el firmware libre de los soldadores Pinecil. Es otro ámbito, pero conviene escribir siempre **IRON OS**, con el espacio, y acompañarlo del logo.
- El renombrado del código y los textos (hoy «IRON64») está en curso.
