#!/usr/bin/env python3
"""Packs a Linux program, its loader and its libraries for `instalar`.

The result is third-party software: keep it out of the repository and images.
ldd may run code from the program, so use it only on programs you trust.
"""
import argparse, hashlib, io, os, subprocess, tarfile

ARCHES = {62: "x86_64", 3: "i686", 183: "aarch64"}


def dependencies(program):
    """(loader path or None, {name: path}) as ldd reports them."""
    run = subprocess.run(["ldd", program], capture_output=True, text=True)
    loader, libraries = None, {}
    if run.returncode:
        if "not a dynamic executable" in run.stdout + run.stderr:
            return loader, libraries
        raise SystemExit(f"ldd failed: {run.stderr.strip()}")
    for line in run.stdout.splitlines():
        words = line.split()
        if "not found" in line:
            raise SystemExit(f"missing library: {line.strip()}")
        name = words[0]
        path = words[2] if "=>" in words else name
        if not path.startswith("/"):
            continue  # the vDSO
        if os.path.basename(name).startswith(("ld-linux", "ld-musl")):
            loader = path
        else:
            libraries[os.path.basename(name)] = path
    return loader, libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("program")
    parser.add_argument("--name")
    parser.add_argument("--command", help="name in /usr/local/bin")
    parser.add_argument("--version", required=True)
    parser.add_argument("--description", default="")
    parser.add_argument("--output", default="/tmp")
    parser.add_argument("--needs", action="append", default=[], help="package needed first")
    args = parser.parse_args()
    program = os.path.realpath(args.program)
    command = args.command or os.path.basename(args.program)
    name = args.name or command
    with open(program, "rb") as f:
        header = f.read(20)
    if header[:4] != b"\x7fELF":
        raise SystemExit("not an ELF program")
    arch = ARCHES.get(int.from_bytes(header[18:20], "little"))
    if not arch:
        raise SystemExit("unsupported architecture")

    def read(path):
        with open(path, "rb") as f:
            return f.read()

    loader, libraries = dependencies(program)
    files = []  # (path below /usr/local, mode, data)
    if loader is None:
        files.append((f"bin/{command}", 0o755, read(program)))
    else:
        files.append((f"lib/{name}/ld.so", 0o755, read(loader)))
        files.append((f"lib/{name}/{command}.bin", 0o755, read(program)))
        files += [(f"lib/{name}/{n}", 0o644, read(p)) for n, p in sorted(libraries.items())]
        # Relative to the launcher: the prefix is on the disk or in memory.
        launcher = (f"#!/bin/sh\nd=${{0%/*}}/../lib/{name}\n"
                    f'$d/ld.so --library-path $d $d/{command}.bin "$@"\n')
        files.append((f"bin/{command}", 0o755, launcher.encode()))

    description = " ".join(args.description.split())
    manifest = f"nombre {name}\nversion {args.version}\narch {arch}\ndescripcion {description}\n"
    if args.needs:
        manifest += f"necesita {' '.join(args.needs)}\n"
    for path, mode, data in files:
        manifest += f"fichero {hashlib.sha256(data).hexdigest()} {mode:o} {path}\n"
    output = os.path.join(args.output, f"{name}-{args.version}-{arch}.tar.gz")
    with tarfile.open(output, "w:gz", format=tarfile.USTAR_FORMAT) as tar:
        for path, mode, data in [("PAQUETE", 0o644, manifest.encode())] + files:
            info = tarfile.TarInfo(path)
            info.size, info.mode = len(data), mode
            tar.addfile(info, io.BytesIO(data))
    print(output)


if __name__ == "__main__":
    main()
