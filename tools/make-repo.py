#!/usr/bin/env python3
"""Writes and signs the `indice` of a directory of `instalar` packages.

Make a key outside the repository with:
    openssl genpkey -algorithm ed25519 -out ~/iron-repo.key
    openssl pkey -in ~/iron-repo.key -pubout -out iron-repo.pub
The public file goes to /etc/iron/claves/ in IRON OS.
"""
import argparse, hashlib, pathlib, subprocess, tarfile, time


def entry(path):
    with tarfile.open(path, "r:gz") as tar:
        first = tar.next()
        if first is None or first.name != "PAQUETE":
            raise SystemExit(f"{path}: not a package")
        lines = tar.extractfile(first).read().decode().splitlines()
    fields = dict(line.split(" ", 1) for line in lines if " " in line)
    needs = fields.get("necesita", "").split()
    data = path.read_bytes()
    values = [fields["nombre"], fields["version"], fields["arch"], str(len(data)),
              hashlib.sha256(data).hexdigest(), path.name]
    if any(len(v.split()) != 1 for v in values):
        raise SystemExit(f"{path}: names and versions cannot hold spaces")
    if needs:
        values.append(",".join(needs))
    return "paquete " + " ".join(values) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("directory", type=pathlib.Path)
    parser.add_argument("--key", required=True, help="Ed25519 private key (PEM)")
    parser.add_argument("--days", type=int, default=30, help="how long the index is valid")
    args = parser.parse_args()
    index = args.directory / "indice"
    expires = f"caduca {int(time.time()) + args.days * 86400}\n"
    index.write_text(expires + "".join(entry(p) for p in sorted(args.directory.glob("*.tar.gz"))))
    subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", args.key,
                    "-in", index, "-out", args.directory / "indice.firma"], check=True)
    print(index)


if __name__ == "__main__":
    main()
