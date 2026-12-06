# Security policy

IRON OS is in early development and **must not be used in production** yet. Security still matters from day one.

## Reporting a vulnerability

Please **do not open a public issue**. Report it privately through GitHub:
**Security → Report a vulnerability** on this repository.

Include:
- the affected component (IRON Core, IRON Guardian, a platform layer...);
- the architecture (x86-64, x86-32, AArch64);
- steps to reproduce (a QEMU command line is ideal) and the impact.

You will get an answer as soon as possible. Once fixed, the report is published with credit to you, unless you prefer to stay anonymous.

## Scope

Especially interesting: escaping process isolation, reading or writing kernel memory from user mode, bypassing IRON Guardian's integrity checks or password, and crashes the kernel should survive.

---

**Español:** no publiques fallos de seguridad en issues públicos. Repórtalos en privado desde **Security → Report a vulnerability** de este repositorio.
