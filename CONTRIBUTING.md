# Contribuir a IRON OS

¡Gracias por querer ayudar!

## Reglas del código
- **Todo propio.** No copies código de otros proyectos, ni aunque su licencia lo permita. Los estándares (protocolos, formatos, ABI de Linux) se implementan desde su especificación.
- **Sin dependencias de terceros** dentro del sistema, salvo `core`/`alloc` de Rust.
- **Con pruebas.** Cada cambio debe pasar `./scripts/test-all.sh`. Si añades una función, añade su test unitario o de QEMU, y que pase en las tres arquitecturas activas (x86-64, x86-32 y AArch64).
- **Formato:** `cargo fmt` en cada crate.

## Licencia de las contribuciones
Al enviar una contribución (pull request, parche o similar) declaras que:
1. **Es obra tuya** y tienes derecho a aportarla.
2. **La aportas bajo la licencia GPL-3.0** del proyecto.
3. **Concedes al titular del proyecto una licencia perpetua, mundial, gratuita e irrevocable** para usar, modificar, sublicenciar y redistribuir tu contribución **también bajo otras licencias**. Así el proyecto puede cambiar de licencia en el futuro sin tener que localizar a cada colaborador.

Indícalo añadiendo esta línea al final de cada commit:

```
Signed-off-by: Tu Nombre <tu@email>
```

(`git commit -s` la añade sola.)

---

*English summary:* write original code only (no copied code, no third-party dependencies), add tests that pass on all three active architectures, and sign off your commits. By contributing you license your work under GPL-3.0 **and** grant the project owner a perpetual, worldwide, royalty-free, irrevocable license to use and relicense it, so the project can change its license in the future.
