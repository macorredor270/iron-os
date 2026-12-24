//! `traer`: curl-style arguments and HTTP/1.1 over `Transport`, with the
//! body streamed to the caller.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_net::tls::Transport;
use iron_net::url::Url;

use crate::sshfiles::base64_encode;

/// curl exit code and message.
pub type Failure = (i32, String);

fn fail<T>(code: i32, message: impl Into<String>) -> Result<T, Failure> {
    Err((code, message.into()))
}

#[derive(Debug, PartialEq)]
pub enum Data {
    /// `-d`: a file loses its line breaks.
    Text(String),
    /// `--data-binary`: sent as is.
    Binary(String),
}

#[derive(Debug, Default)]
pub struct Opts {
    pub urls: Vec<String>,
    pub output: Option<String>,
    pub remote_name: bool,
    pub follow: bool,
    pub head: bool,
    pub include: bool,
    pub silent: bool,
    pub show_error: bool,
    pub fail: bool,
    pub insecure: bool,
    pub verbose: bool,
    pub method: Option<String>,
    pub headers: Vec<String>,
    pub data: Vec<Data>,
    pub agent: Option<String>,
    pub user: Option<String>,
    pub max_time: Option<u64>,
    /// `-T`: the file to PUT.
    pub upload: Option<String>,
    /// `-C`: where to resume; `None` in the inner value means the file's size.
    pub resume: Option<Option<u64>>,
    pub compressed: bool,
}

fn parse_resume(text: &str) -> Result<Option<u64>, Failure> {
    match text {
        "-" => Ok(None),
        n => n
            .parse()
            .map(Some)
            .map_err(|_| (2, "-C: se espera - o un número".to_string())),
    }
}

pub const USAGE: &str = "uso: traer [-o fichero|-O] [-LIisSfkv] [-T fichero] [-C -|n] [--compressed] [-X método] [-H cabecera] [-d datos] [--data-binary datos] [-A agente] [-u usuario:clave] [--max-time s] URL...";

pub fn parse_args(args: &[&str]) -> Result<Opts, Failure> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(&a) = it.next() {
        let mut value = |inline: &str| -> Result<String, Failure> {
            if !inline.is_empty() {
                return Ok(inline.to_string());
            }
            it.next()
                .map(|v| v.to_string())
                .ok_or((2, format!("{a}: falta el valor")))
        };
        if let Some(long) = a.strip_prefix("--") {
            match long {
                "output" => o.output = Some(value("")?),
                "remote-name" => o.remote_name = true,
                "location" => o.follow = true,
                "head" => o.head = true,
                "include" => o.include = true,
                "silent" => o.silent = true,
                "show-error" => o.show_error = true,
                "fail" => o.fail = true,
                "insecure" => o.insecure = true,
                "verbose" => o.verbose = true,
                "request" => o.method = Some(value("")?),
                "header" => o.headers.push(value("")?),
                "data" => o.data.push(Data::Text(value("")?)),
                "data-binary" => o.data.push(Data::Binary(value("")?)),
                "user-agent" => o.agent = Some(value("")?),
                "user" => o.user = Some(value("")?),
                "upload-file" => o.upload = Some(value("")?),
                "continue-at" => o.resume = Some(parse_resume(&value("")?)?),
                "compressed" => o.compressed = true,
                "max-time" => {
                    let v = value("")?;
                    let seconds: f64 = v
                        .parse()
                        .map_err(|_| (2, "--max-time no válido".to_string()))?;
                    o.max_time = Some((seconds.max(0.0) * 1000.0) as u64);
                }
                _ => return fail(2, format!("opción desconocida {a}")),
            }
            continue;
        }
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) else {
            o.urls.push(a.to_string());
            continue;
        };
        for (i, c) in flags.char_indices() {
            let rest = &flags[i + c.len_utf8()..];
            match c {
                'O' => o.remote_name = true,
                'L' => o.follow = true,
                'I' => o.head = true,
                'i' => o.include = true,
                's' => o.silent = true,
                'S' => o.show_error = true,
                'f' => o.fail = true,
                'k' => o.insecure = true,
                'v' => o.verbose = true,
                'o' => o.output = Some(value(rest)?),
                'X' => o.method = Some(value(rest)?),
                'H' => o.headers.push(value(rest)?),
                'd' => o.data.push(Data::Text(value(rest)?)),
                'A' => o.agent = Some(value(rest)?),
                'u' => o.user = Some(value(rest)?),
                'T' => o.upload = Some(value(rest)?),
                'C' => o.resume = Some(parse_resume(&value(rest)?)?),
                _ => return fail(2, format!("opción desconocida -{c}")),
            }
            if "oXHdAuTC".contains(c) {
                break;
            }
        }
    }
    if o.urls.is_empty() {
        return fail(2, USAGE);
    }
    Ok(o)
}

/// Accepts `host/path` as `http://host/path`.
pub fn parse_url(text: &str) -> Result<Url, Failure> {
    let full = if text.contains("://") {
        text.to_string()
    } else {
        format!("http://{text}")
    };
    let scheme = full
        .split("://")
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return fail(1, format!("protocolo no admitido: {scheme}"));
    }
    match Url::parse(&full) {
        Some(u) if !u.host.is_empty() && !full.contains(['\r', '\n']) => Ok(u),
        _ => fail(3, format!("URL no válida: {text}")),
    }
}

/// The request as it goes on the wire. `auth` is false after a redirect to
/// another origin: credentials stay with the server they were given for.
pub fn request(
    o: &Opts,
    url: &Url,
    method: &str,
    body: Option<&[u8]>,
    auth: bool,
) -> Result<Vec<u8>, Failure> {
    let mut headers: Vec<(String, String)> = Vec::from([
        ("Host".to_string(), url.authority()),
        (
            "User-Agent".to_string(),
            o.agent
                .clone()
                .unwrap_or_else(|| "traer/1.0 (IRON OS)".to_string()),
        ),
        ("Accept".to_string(), "*/*".to_string()),
        ("Connection".to_string(), "close".to_string()),
    ]);
    if let (Some(user), true) = (&o.user, auth) {
        headers.push((
            "Authorization".to_string(),
            format!("Basic {}", base64_encode(user.as_bytes())),
        ));
    }
    if o.compressed {
        headers.push(("Accept-Encoding".to_string(), "gzip, deflate".to_string()));
    }
    if let Some(body) = body {
        if o.upload.is_none() {
            headers.push((
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ));
        }
        headers.push(("Content-Length".to_string(), body.len().to_string()));
    }
    for h in &o.headers {
        let Some((name, value)) = h.split_once(':') else {
            return fail(2, format!("cabecera no válida: {h}"));
        };
        let secret = ["authorization", "cookie"]
            .iter()
            .any(|s| name.eq_ignore_ascii_case(s));
        if secret && !auth {
            continue;
        }
        headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        if !value.trim().is_empty() {
            headers.push((name.to_string(), value.trim().to_string()));
        }
    }
    let line = format!("{method} {} HTTP/1.1", url.path);
    let mut out = String::new();
    for part in core::iter::once(line).chain(headers.iter().map(|(n, v)| format!("{n}: {v}"))) {
        if part.contains(['\r', '\n']) {
            return fail(2, "salto de línea en la petición");
        }
        out.push_str(&part);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    Ok(out.into_bytes())
}

pub struct Head {
    pub status: u16,
    /// The header block as received, with its empty line.
    pub text: Vec<u8>,
    headers: Vec<(String, String)>,
}

impl Head {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A buffered view of the response.
pub struct Response<'a, T: Transport> {
    io: &'a mut T,
    buf: Vec<u8>,
}

impl<'a, T: Transport> Response<'a, T> {
    pub fn new(io: &'a mut T) -> Self {
        Self {
            io,
            buf: Vec::new(),
        }
    }

    fn more(&mut self) -> Result<usize, Failure> {
        let mut chunk = [0u8; 16 * 1024];
        let n = self.io.read(&mut chunk).map_err(|e| (56, e))?;
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(n)
    }

    fn line(&mut self) -> Result<Vec<u8>, Failure> {
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                return Ok(self.buf.drain(..=i).collect());
            }
            if self.buf.len() > 64 * 1024 {
                return fail(56, "línea de respuesta demasiado larga");
            }
            if self.more()? == 0 {
                return fail(
                    if self.buf.is_empty() { 52 } else { 18 },
                    "respuesta incompleta del servidor",
                );
            }
        }
    }

    pub fn head(&mut self) -> Result<Head, Failure> {
        loop {
            let mut text = self.line()?;
            let first = String::from_utf8_lossy(&text).to_string();
            let status = first
                .strip_prefix("HTTP/")
                .and_then(|r| r.split_ascii_whitespace().nth(1))
                .and_then(|s| s.parse::<u16>().ok())
                .ok_or((8, "respuesta HTTP no válida".to_string()))?;
            let mut headers = Vec::new();
            loop {
                let line = self.line()?;
                text.extend_from_slice(&line);
                if text.len() > 64 * 1024 {
                    return fail(56, "cabeceras demasiado grandes");
                }
                let line = String::from_utf8_lossy(&line);
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some((n, v)) = line.split_once(':') {
                    headers.push((n.to_string(), v.trim().to_string()));
                }
            }
            // Interim responses (100 Continue) are followed by the real one.
            if status >= 200 {
                return Ok(Head {
                    status,
                    text,
                    headers,
                });
            }
        }
    }

    fn copy(
        &mut self,
        mut left: u64,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        while left > 0 {
            if self.buf.is_empty() && self.more()? == 0 {
                return fail(18, "transferencia cortada");
            }
            let n = (self.buf.len() as u64).min(left) as usize;
            sink(&self.buf[..n])?;
            self.buf.drain(..n);
            left -= n as u64;
        }
        Ok(())
    }

    pub fn body(
        &mut self,
        head: &Head,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        if head.status == 204 || head.status == 304 {
            return Ok(());
        }
        if head
            .header("transfer-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
        {
            loop {
                let line = self.line()?;
                let size = core::str::from_utf8(&line)
                    .ok()
                    .and_then(|l| {
                        u64::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).ok()
                    })
                    .ok_or((56, "fragmento no válido".to_string()))?;
                if size == 0 {
                    return Ok(());
                }
                self.copy(size, sink)?;
                if !matches!(self.line()?.as_slice(), b"\r\n" | b"\n") {
                    return fail(56, "fragmento no válido");
                }
            }
        }
        if let Some(length) = head.header("content-length") {
            let length = length
                .parse()
                .map_err(|_| (8, "Content-Length no válido".to_string()))?;
            return self.copy(length, sink);
        }
        loop {
            if !self.buf.is_empty() {
                sink(&self.buf)?;
                self.buf.clear();
            }
            if self.more()? == 0 {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Vec<u8>);
    impl Transport for Fake {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            let n = self.0.len().min(3).min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0.drain(..n);
            Ok(n)
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    fn fetch(wire: &str) -> Result<(u16, Vec<u8>), i32> {
        let mut io = Fake(wire.into());
        let mut r = Response::new(&mut io);
        let head = r.head().map_err(|e| e.0)?;
        let mut body = Vec::new();
        r.body(&head, &mut |b| {
            body.extend_from_slice(b);
            Ok(())
        })
        .map_err(|e| e.0)?;
        Ok((head.status, body))
    }

    #[test]
    fn responses() {
        let chunked = "HTTP/1.1 100 C\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n";
        assert_eq!(fetch(chunked), Ok((200, b"abc".to_vec())));
        assert_eq!(
            fetch("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc"),
            Err(18)
        );
        assert_eq!(fetch("HTTP/1.0 404 No\r\n\r\nx"), Ok((404, b"x".to_vec())));
        assert_eq!(fetch(""), Err(52));
        assert_eq!(fetch("nonsense\r\n\r\n"), Err(8));
        assert_eq!(
            fetch("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"),
            Err(56)
        );
    }

    #[test]
    fn arguments_and_credentials() {
        let o = parse_args(&[
            "-sSfL",
            "-ofile",
            "-H",
            "Authorization: t",
            "-u",
            "a:b",
            "--max-time",
            "2",
            "h/x",
        ])
        .unwrap();
        assert!(o.silent && o.follow && o.fail);
        assert_eq!(
            (o.output.as_deref(), o.max_time),
            (Some("file"), Some(2000))
        );
        let url = parse_url(&o.urls[0]).unwrap();
        let with = String::from_utf8(request(&o, &url, "GET", None, true).unwrap()).unwrap();
        let without = String::from_utf8(request(&o, &url, "GET", None, false).unwrap()).unwrap();
        assert!(with.contains("Authorization: t") && !without.contains("Authorization"));
        for bad in [&[][..], &["-o"], &["--nope", "h"], &["-Z", "h"]] {
            assert_eq!(parse_args(bad).unwrap_err().0, 2);
        }
        assert_eq!(parse_url("ftp://h").unwrap_err().0, 1);
        assert_eq!(parse_url("http://h/\r\nX: y").unwrap_err().0, 3);
    }

    #[test]
    fn upload_resume_compressed() {
        let o = parse_args(&["-C", "-", "-Tf", "--compressed", "h/d/"]).unwrap();
        assert_eq!(
            (o.upload.as_deref(), o.resume, o.compressed),
            (Some("f"), Some(None), true)
        );
        assert_eq!(parse_args(&["-C100", "h"]).unwrap().resume, Some(Some(100)));
        assert_eq!(parse_args(&["-C", "x", "h"]).unwrap_err().0, 2);
        let url = parse_url(&o.urls[0]).unwrap();
        let sent = String::from_utf8(request(&o, &url, "PUT", Some(b"ab"), true).unwrap()).unwrap();
        assert!(sent.contains("Accept-Encoding: gzip") && sent.contains("Content-Length: 2"));
        assert!(!sent.contains("Content-Type"));
    }
}
