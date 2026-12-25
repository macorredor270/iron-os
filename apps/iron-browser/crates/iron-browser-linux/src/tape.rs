//! A page load that can be repeated: `--tape DIR` keeps the answers of the
//! network in `DIR` the first time and plays them back afterwards, with a clock
//! and a random source that are the same every time. For comparing builds.

use super::LinuxLoader;
use iron_browser_core::browser::{Fetched, Loader, Post};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Eighths of a millisecond: every look at the clock takes one.
static CLOCK: AtomicU64 = AtomicU64::new(0);

fn clock() -> u64 {
    CLOCK.fetch_add(1, Relaxed) / 8
}

pub struct Tape {
    dir: PathBuf,
    recording: bool,
    /// How often each request was made: a page may ask twice.
    seen: HashMap<u64, u32>,
    inner: LinuxLoader,
}

impl Tape {
    pub fn new(dir: &str, inner: LinuxLoader) -> std::io::Result<Self> {
        let recording = !std::path::Path::new(dir).exists();
        if recording {
            std::fs::create_dir_all(dir)?;
        }
        Ok(Self {
            dir: dir.into(),
            recording,
            seen: HashMap::new(),
            inner,
        })
    }

    fn answer(&mut self, url: &str, post: Option<&Post>) -> Result<Fetched, String> {
        let mut key = DefaultHasher::new();
        (url, post.map(|p| (&p.method, &p.body))).hash(&mut key);
        let key = key.finish();
        let times = self.seen.entry(key).or_default();
        *times += 1;
        let file = self.dir.join(format!("{key:016x}-{times}"));
        if self.recording {
            let result = self.inner.fetch(url, post);
            std::fs::write(&file, pack(&result)).map_err(|e| e.to_string())?;
            return result;
        }
        let Some(result) = std::fs::read(&file).ok().and_then(|bytes| unpack(&bytes)) else {
            eprintln!("tape: not recorded: {url}");
            return Err(String::from("not on the tape"));
        };
        if let Ok(answer) = &result {
            for (_, cookie) in answer.headers.iter().filter(|h| h.0 == "set-cookie") {
                self.inner.set_cookie(&answer.url, cookie);
            }
        }
        result
    }
}

/// The fields one after the other, each behind its length.
fn pack(result: &Result<Fetched, String>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut put = |field: &[u8]| {
        out.extend((field.len() as u64).to_le_bytes());
        out.extend(field);
    };
    match result {
        Err(error) => put(error.as_bytes()),
        Ok(answer) => {
            put(answer.url.as_bytes());
            put(&answer.status.to_le_bytes());
            put(answer.content_type.as_bytes());
            put(answer.security.as_bytes());
            put(&answer.body);
            for (name, value) in &answer.headers {
                put(name.as_bytes());
                put(value.as_bytes());
            }
        }
    }
    out
}

fn unpack(mut bytes: &[u8]) -> Option<Result<Fetched, String>> {
    let mut fields = Vec::new();
    while let Some((length, rest)) = bytes.split_first_chunk::<8>() {
        let (field, rest) = rest.split_at_checked(u64::from_le_bytes(*length) as usize)?;
        fields.push(field.to_vec());
        bytes = rest;
    }
    let mut fields = fields.into_iter();
    let first = String::from_utf8(fields.next()?).ok()?;
    let Some(status) = fields.next() else {
        return Some(Err(first));
    };
    let mut text = || String::from_utf8(fields.next()?).ok();
    let (content_type, security) = (text()?, text()?);
    let body = fields.next()?;
    let mut headers = Vec::new();
    while let (Some(name), Some(value)) = (fields.next(), fields.next()) {
        headers.push((
            String::from_utf8(name).ok()?,
            String::from_utf8(value).ok()?,
        ));
    }
    Some(Ok(Fetched {
        url: first,
        status: u16::from_le_bytes(status.try_into().ok()?),
        content_type,
        body,
        security,
        headers,
    }))
}

impl Loader for Tape {
    fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
        self.inner.load(path)
    }
    fn fetch(&mut self, url: &str, post: Option<&Post>) -> Result<Fetched, String> {
        self.answer(url, post)
    }
    fn random(&mut self, buffer: &mut [u8]) -> bool {
        for (i, byte) in buffer.iter_mut().enumerate() {
            *byte = (i * 37 + 11) as u8;
        }
        true
    }
    fn cookies(&mut self, url: &str) -> String {
        self.inner.cookies(url)
    }
    fn set_cookie(&mut self, url: &str, cookie: &str) {
        self.inner.set_cookie(url, cookie);
    }
    fn top_level(&mut self, url: &str) {
        self.inner.top_level(url);
    }
    fn wall_clock(&self) -> Option<fn() -> u64> {
        Some(|| 1_766_620_800_000 + clock())
    }
    fn stack_bytes(&self) -> Option<usize> {
        self.inner.stack_bytes()
    }
    fn now_ms(&mut self) -> Option<u64> {
        Some(clock())
    }
    fn wait_fetch(&mut self) {
        CLOCK.fetch_add(80, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_survives_the_tape() {
        let answer = Fetched {
            url: "https://a.test/".into(),
            status: 404,
            content_type: "text/html".into(),
            body: vec![0, 255, 7],
            security: String::new(),
            headers: vec![("set-cookie".into(), "a=1".into())],
        };
        let back = unpack(&pack(&Ok(answer.clone()))).unwrap().unwrap();
        assert_eq!(format!("{back:?}"), format!("{answer:?}"));
        assert_eq!(unpack(&pack(&Err("no".into()))).unwrap().unwrap_err(), "no");
        assert!(unpack(&[1, 0, 0]).is_none());
    }
}
