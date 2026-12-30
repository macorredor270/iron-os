# Equipo PANTALLA

## Cómo arrancar cada resolución (QEMU)

Añadir a la orden de QEMU:

```sh
-fw_cfg name=opt/iron/resolution,string=1280x720
-fw_cfg name=opt/iron/resolution,string=1280x800
-fw_cfg name=opt/iron/resolution,string=1920x1080
-fw_cfg name=opt/iron/resolution,string=1920x1200
-fw_cfg name=opt/iron/resolution,string=auto   # modo preferido del EDID (x86, -vga std: 1280x800)
```

Sin opción: 1024x768. Se acepta cualquier `WxH` entre 640x480 y 4096x2160 con ancho múltiplo de 8 que quepa en la memoria de vídeo; si no, 1024x768 y un aviso por serie. AArch64 (ramfb) no tiene EDID: `auto` da 1024x768.

Con el framebuffer del cargador (UEFI/GRUB) la opción no se aplica: el modo lo fija el cargador.

## Hecho

- Paso 1 (resoluciones): x86-64, x86-32 y AArch64. `bash tools/tests/test-display.sh`: 7 casos por arquitectura, 21/21 PASS. El escritorio sigue el tamaño sin cambios en userland.
- Pruebas unitarias de `fb.rs` (`cargo test --manifest-path kernel/Cargo.toml --features alloc --lib fb::`): 3/3.

## Comandos que pidieron aprobación (no se rodearon)

- `qemu-system-x86_64 -device VGA,help` y `--version`: no ejecutados.
- `chmod +x tools/tests/test-display.sh`: no ejecutado. El script se lanza con `bash` (queda sin bit de ejecución).

## Peticiones a otros equipos / coordinador

- `chmod +x tools/tests/test-display.sh` y añadirlo a `tools/test-all.sh`.
- [KERNEL] `tools/run-desktop.sh`: pasar `-fw_cfg name=opt/iron/resolution,string=${IRON_RESOLUTION:-auto}`. Sin esto el usuario sigue viendo 1024x768. No puse `auto` por defecto porque `test-iron-desktop.sh` y `test-iron-gui.sh` pulsan en coordenadas de 1024x768.
- [KERNEL] `tools/multiboot2-gfx.py` pide 1024x768 a GRUB (UEFI): con ancho y alto 0 el cargador elegiría el modo de la pantalla del portátil. No probado.

## Siguiente

Paso 2: medir copia de fotograma y rectángulo a `/dev/fb0` y latencia del ratón con CPU cargada.
