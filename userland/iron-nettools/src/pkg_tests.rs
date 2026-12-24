use super::*;
use alloc::collections::BTreeMap;
use alloc::vec;

/// `None` is a directory. `fail_on` makes one rename target fail.
#[derive(Default)]
struct Mem {
    nodes: BTreeMap<String, Option<Vec<u8>>>,
    fail_on: Option<String>,
}

impl Fs for Mem {
    fn kind(&mut self, p: &str) -> Result<Option<Kind>> {
        Ok(self.nodes.get(p).map(|n| match n {
            Some(_) => Kind::File,
            None => Kind::Dir,
        }))
    }
    fn read(&mut self, p: &str) -> Result<Vec<u8>> {
        self.nodes.get(p).cloned().flatten().ok_or("no".into())
    }
    fn create(&mut self, p: &str, d: &[u8], _: u32) -> Result<()> {
        match self.nodes.insert(p.into(), Some(d.into())) {
            Some(_) => Err("existe".into()),
            None => Ok(()),
        }
    }
    fn mkdir(&mut self, p: &str) -> Result<()> {
        self.nodes.insert(p.into(), None);
        Ok(())
    }
    fn rename(&mut self, a: &str, b: &str) -> Result<()> {
        if self.fail_on.as_deref() == Some(b) {
            self.fail_on = None;
            return Err("fallo".into());
        }
        let n = self.nodes.remove(a).ok_or("no")?;
        self.nodes.insert(b.into(), n);
        Ok(())
    }
    fn unlink(&mut self, p: &str) -> Result<()> {
        self.nodes.remove(p).map(|_| ()).ok_or("no".into())
    }
    fn rmdir(&mut self, p: &str) -> Result<()> {
        if !self.list(p)?.is_empty() {
            return Err("no vacío".into());
        }
        self.unlink(p)
    }
    fn list(&mut self, p: &str) -> Result<Vec<String>> {
        let dir = format!("{p}/");
        Ok(self
            .nodes
            .keys()
            .filter_map(|k| k.strip_prefix(&dir))
            .filter(|k| !k.contains('/'))
            .map(String::from)
            .collect())
    }
}

fn tar(members: &[(&str, u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, kind, data) in members {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
        h[156] = *kind;
        h[257..262].copy_from_slice(b"ustar");
        h[148..156].fill(32);
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn package(name: &str, files: &[(&str, &str, &[u8])]) -> Vec<u8> {
    let mut m = format!("nombre {name}\nversion 1\narch any\n");
    for (path, mode, data) in files {
        m.push_str(&format!(
            "fichero {} {mode} {path}\n",
            hex(&Sha256::digest(data))
        ));
    }
    let mut members = vec![("PAQUETE", b'0', m.as_bytes())];
    members.extend(files.iter().map(|(p, _, d)| (*p, b'0', *d)));
    tar(&members)
}

fn put(fs: &mut Mem, tar: &[u8]) -> Result<()> {
    let (m, data) = parse_package(tar, "x86_64")?;
    install(fs, "", &m, &data)
}

#[test]
fn hostile_packages() {
    for path in ["../x", "/etc/passwd", "a/../../x", "a//b", "a/.", "PAQUETE"] {
        assert!(
            parse_package(&package("p", &[(path, "644", b"x")]), "x").is_err(),
            "{path}"
        );
    }
    for mode in ["4755", "2755"] {
        assert!(parse_package(&package("p", &[("a", mode, b"x")]), "x").is_err());
    }
    assert!(parse_package(&package("../p", &[]), "x").is_err());
    let good = package("p", &[("a", "644", b"hola")]);
    let mut bad = good.clone();
    let at = bad.windows(4).rposition(|w| w == b"hola").unwrap();
    bad[at] ^= 1;
    assert!(parse_package(&bad, "x").unwrap_err().contains("sha256"));
    assert!(parse_package(&good[..700], "x").is_err());
    for link in *b"125" {
        assert!(untar(&tar(&[("a", link, b"")])).is_err());
    }
    // Truncated gzip, and one that would expand past the limit.
    assert!(unpack(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 0x4b]).is_err());
    assert!(
        inflate_gzip(
            &[
                0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 1, 2, 0, 0xfd, 0xff, 1, 2, 0, 0, 0, 0, 2, 0, 0,
                0
            ],
            1
        )
        .is_err()
    );
}

#[test]
fn install_collision_rollback_remove() {
    let mut fs = Mem::default();
    fs.create("/usr/local/bin/system", b"s", 0o755).unwrap();
    assert!(put(&mut fs, &package("p", &[("bin/system", "755", b"x")])).is_err());
    put(
        &mut fs,
        &package("a", &[("bin/a", "755", b"1"), ("lib/a/so", "644", b"2")]),
    )
    .unwrap();
    let err = put(&mut fs, &package("b", &[("bin/a", "755", b"x")])).unwrap_err();
    assert!(err.contains("paquete a"));

    // A failed upgrade restores the previous files.
    let before = fs.nodes.clone();
    fs.fail_on = Some("/usr/local/bin/new".into());
    assert!(
        put(
            &mut fs,
            &package("a", &[("bin/a", "755", b"9"), ("bin/new", "755", b"n")])
        )
        .is_err()
    );
    assert_eq!(
        fs.nodes.get("/usr/local/bin/a"),
        before.get("/usr/local/bin/a")
    );
    assert!(!fs.nodes.contains_key("/usr/local/bin/new"));
    assert!(!fs.nodes.keys().any(|k| k.contains("instalar-tmp")));

    put(&mut fs, &package("a", &[("bin/a", "755", b"9")])).unwrap();
    assert!(!fs.nodes.contains_key("/usr/local/lib/a"));
    remove(&mut fs, "", "a").unwrap();
    assert!(!fs.nodes.contains_key("/usr/local/bin/a"));
    assert!(installed(&mut fs, "").unwrap().is_empty());
}

#[test]
fn signed_index() {
    let seed = [5; 32];
    let keys = [ed25519::public_key(&seed)];
    let line = b"paquete a 1 any 2 00 a.tar.gz\n";
    let sig = ed25519::sign(&seed, line);
    assert_eq!(parse_index(line, &sig, &keys).unwrap().len(), 1);
    assert!(parse_index(line, &sig, &[]).is_err());
    assert!(parse_index(line, &[0; 64], &keys).is_err());
    assert!(parse_index(b"paquete a 2 any 2 00 a.tar.gz\n", &sig, &keys).is_err());
    let evil = b"paquete a 1 any 2 00 ../a\n";
    assert!(parse_index(evil, &ed25519::sign(&seed, evil), &keys).is_err());
    assert!(newer("8.10.1", "8.9") && !newer("1.0", "1.0"));
}
