//! In-memory HTTP cache for GET responses (RFC 9111, private cache): freshness
//! by `max-age`, revalidation by `ETag` / `Last-Modified`, `Vary`, and least
//! recently used eviction under a byte limit.

use crate::der;
use crate::http::Response;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Total bytes of bodies and headers kept.
const MAX_BYTES: usize = 16 << 20;
/// Larger responses are not worth evicting everything else for.
const MAX_ENTRY: usize = 4 << 20;

struct Entry {
    /// Site that asked: entries are never shared between partitions.
    partition: String,
    url: String,
    /// `Vary` header names and the request values they had.
    vary: Vec<(String, Option<String>)>,
    response: Response,
    stored: Option<i64>,
    size: usize,
}

/// Longest a response without explicit lifetime is assumed fresh.
const HEURISTIC_MAX: i64 = 300;

/// What the cache holds for a request.
pub enum Lookup {
    Miss,
    Fresh(Response),
    /// Send these conditional header lines; a 304 means the entry still holds.
    Stale(String),
}

#[derive(Default)]
pub struct HttpCache {
    /// Least recently used first.
    entries: Vec<Entry>,
    bytes: usize,
}

/// The value of `name` in a `Cache-Control` header: `Some("")` without one.
fn directive<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response.header("cache-control")?.split(',').find_map(|d| {
        let (k, v) = d.trim().split_once('=').unwrap_or((d.trim(), ""));
        k.eq_ignore_ascii_case(name).then(|| v.trim_matches('"'))
    })
}

/// Seconds since 1970 of an HTTP date ("Sun, 06 Nov 1994 08:49:37 GMT").
fn http_date(value: &str) -> Option<i64> {
    let mut p = value.split_ascii_whitespace().skip(1);
    let (day, month, year, time) = (p.next()?, p.next()?, p.next()?, p.next()?);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.iter().position(|m| *m == month)? + 1;
    let day: u8 = day.parse().ok()?;
    let text = alloc::format!("{year}{month:02}{day:02}{}Z", time.replace(':', ""));
    der::parse_time(der::GENERALIZED_TIME, text.as_bytes()).ok()
}

/// How long `response`, received at `stored`, stays fresh: `max-age`, else
/// `Expires`, else a tenth of its age since `Last-Modified`, capped.
fn lifetime(response: &Response, stored: i64) -> i64 {
    if let Some(v) = directive(response, "max-age") {
        return v.parse().unwrap_or(0);
    }
    let date = response
        .header("date")
        .and_then(http_date)
        .unwrap_or(stored);
    if let Some(v) = response.header("expires") {
        // An unreadable date means already expired.
        return http_date(v).map_or(0, |e| e.saturating_sub(date));
    }
    response
        .header("last-modified")
        .and_then(http_date)
        .map_or(0, |m| (date.saturating_sub(m) / 10).clamp(0, HEURISTIC_MAX))
}

fn request_value(headers: &[(String, String)], name: &str) -> Option<String> {
    let values: Vec<&str> = headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// Requests the cache neither answers nor records.
pub fn bypass(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(n, _)| {
        let n = n.to_ascii_lowercase();
        matches!(
            n.as_str(),
            "authorization" | "range" | "cache-control" | "pragma"
        ) || n.starts_with("if-")
    })
}

impl HttpCache {
    fn find(&self, partition: &str, url: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.partition == partition && e.url == url)
    }

    pub fn remove(&mut self, partition: &str, url: &str) {
        if let Some(i) = self.find(partition, url) {
            self.bytes -= self.entries.remove(i).size;
        }
    }

    /// `headers` are the request headers, `Cookie` included.
    pub fn lookup(
        &mut self,
        partition: &str,
        url: &str,
        headers: &[(String, String)],
        now: Option<i64>,
    ) -> Lookup {
        let Some(i) = self.find(partition, url) else {
            return Lookup::Miss;
        };
        if self.entries[i]
            .vary
            .iter()
            .any(|(name, value)| request_value(headers, name) != *value)
        {
            return Lookup::Miss;
        }
        let entry = self.entries.remove(i);
        let age: i64 = entry
            .response
            .header("age")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        // Without a clock nothing is fresh.
        let fresh = directive(&entry.response, "no-cache").is_none()
            && now.zip(entry.stored).is_some_and(|(n, s)| {
                n >= s && (n - s).saturating_add(age) < lifetime(&entry.response, s)
            });
        let result = if fresh {
            Lookup::Fresh(entry.response.clone())
        } else {
            let mut lines = String::new();
            for (from, to) in [
                ("etag", "If-None-Match"),
                ("last-modified", "If-Modified-Since"),
            ] {
                if let Some(v) = entry.response.header(from) {
                    lines.push_str(&alloc::format!("{to}: {v}\r\n"));
                }
            }
            if lines.is_empty() {
                Lookup::Miss
            } else {
                Lookup::Stale(lines)
            }
        };
        self.entries.push(entry);
        result
    }

    /// Records a response to a GET, replacing what was there.
    pub fn store(
        &mut self,
        partition: &str,
        url: &str,
        headers: &[(String, String)],
        response: &Response,
        now: Option<i64>,
    ) {
        self.remove(partition, url);
        let names: Vec<String> = response
            .headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case("vary"))
            .flat_map(|(_, v)| v.split(','))
            .map(|v| v.trim().to_ascii_lowercase())
            .collect();
        let reusable = response.header("etag").is_some()
            || response.header("last-modified").is_some()
            || directive(response, "max-age").is_some()
            || response.header("expires").is_some();
        if response.status != 200
            || !reusable
            || directive(response, "no-store").is_some()
            || response.header("set-cookie").is_some()
            || names.iter().any(|n| n == "*")
        {
            return;
        }
        let size = response.body.len()
            + response
                .headers
                .iter()
                .map(|(n, v)| n.len() + v.len())
                .sum::<usize>();
        if size > MAX_ENTRY {
            return;
        }
        while self.bytes + size > MAX_BYTES && !self.entries.is_empty() {
            self.bytes -= self.entries.remove(0).size;
        }
        self.bytes += size;
        self.entries.push(Entry {
            partition: partition.to_string(),
            url: url.to_string(),
            vary: names
                .into_iter()
                .map(|n| {
                    let value = request_value(headers, &n);
                    (n, value)
                })
                .collect(),
            response: response.clone(),
            stored: now,
            size,
        });
    }

    /// Applies a 304 to the stale entry and returns the refreshed response.
    pub fn revalidated(
        &mut self,
        partition: &str,
        url: &str,
        headers: &[(String, String)],
        not_modified: &Response,
        now: Option<i64>,
    ) -> Option<Response> {
        let i = self.find(partition, url)?;
        let mut response = self.entries[i].response.clone();
        for (name, _) in &not_modified.headers {
            if !name.eq_ignore_ascii_case("content-length") {
                response
                    .headers
                    .retain(|(n, _)| !n.eq_ignore_ascii_case(name));
            }
        }
        response.headers.extend(
            not_modified
                .headers
                .iter()
                .filter(|(n, _)| !n.eq_ignore_ascii_case("content-length"))
                .cloned(),
        );
        self.store(partition, url, headers, &response, now);
        Some(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::url::Url;

    fn response(headers: &[(&str, &str)]) -> Response {
        Response {
            url: Url::parse("http://a.test/").unwrap(),
            status: 200,
            reason: String::from("OK"),
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            body: b"x".to_vec(),
            security: String::new(),
        }
    }

    #[test]
    fn expires_and_heuristic_lifetimes() {
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        assert_eq!(http_date(date), Some(784111777));
        let r = response(&[("Date", date), ("Expires", "Sun, 06 Nov 1994 08:50:37 GMT")]);
        assert_eq!(lifetime(&r, 0), 60);
        assert_eq!(lifetime(&response(&[("Expires", "0")]), 0), 0);
        let old = response(&[
            ("Date", date),
            ("Last-Modified", "Sat, 01 Jan 1994 00:00:00 GMT"),
        ]);
        assert_eq!(lifetime(&old, 0), HEURISTIC_MAX);
    }

    #[test]
    fn freshness_partition_vary_and_no_store() {
        let mut c = HttpCache::default();
        let r = response(&[
            ("Cache-Control", "max-age=10"),
            ("ETag", "\"1\""),
            ("Vary", "Cookie"),
        ]);
        c.store("a", "u", &[], &r, Some(0));
        assert!(matches!(c.lookup("a", "u", &[], Some(9)), Lookup::Fresh(_)));
        assert!(matches!(
            c.lookup("a", "u", &[], Some(10)),
            Lookup::Stale(_)
        ));
        assert!(matches!(c.lookup("b", "u", &[], Some(1)), Lookup::Miss));
        let cookie = [(String::from("Cookie"), String::from("s=1"))];
        assert!(matches!(c.lookup("a", "u", &cookie, Some(1)), Lookup::Miss));
        c.store(
            "a",
            "u",
            &[],
            &response(&[("Cache-Control", "no-store")]),
            Some(0),
        );
        assert!(matches!(c.lookup("a", "u", &[], Some(1)), Lookup::Miss));
        assert!(bypass(&[(String::from("Authorization"), String::new())]));
    }
}
