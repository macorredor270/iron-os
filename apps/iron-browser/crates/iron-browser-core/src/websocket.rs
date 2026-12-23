//! State behind a JavaScript `WebSocket` object, independent of the engine:
//! `readyState`, `send`, `close` and the events to dispatch. The script
//! bindings own one per object and call `poll` from the page's event loop.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use iron_net::http::{Client, CookieJar, PendingWebSocket, Platform, Stream};
use iron_net::tls::Transport;
use iron_net::url::Url;
use iron_net::websocket::{MAX_MESSAGE, Message, WebSocket};

/// `readyState` values.
pub const CONNECTING: u8 = 0;
pub const OPEN: u8 = 1;
pub const CLOSING: u8 = 2;
pub const CLOSED: u8 = 3;

/// Most events handed out per `poll`, so a chatty server cannot starve the page.
const BATCH: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Open,
    Message(Message),
    Error(String),
    /// `onclose`, with the close code (1006: the connection was lost).
    Close(u16),
}

/// The URL to connect to and the `Origin` to send for a script on `page`.
pub fn check(page: &str, url: &str) -> Result<(Url, String), String> {
    let target = Url::parse(url)
        .filter(|u| matches!(u.scheme.as_str(), "ws" | "wss"))
        .ok_or_else(|| alloc::format!("URL WebSocket no válida: {url}"))?;
    let page = Url::parse(page);
    if target.scheme == "ws" && page.as_ref().is_some_and(Url::is_https) {
        return Err(String::from("una página https solo puede usar wss"));
    }
    let origin = page.map_or_else(|| String::from("null"), |p| p.origin());
    Ok((target, origin))
}

enum Link<C: Transport> {
    Pending(PendingWebSocket<C>),
    Open(WebSocket<Stream<C>>),
}

pub struct JsSocket<C: Transport> {
    link: Link<C>,
    state: u8,
    /// Messages not yet written: (binary, payload).
    queue: VecDeque<(bool, Vec<u8>)>,
}

impl<C: Transport> JsSocket<C> {
    /// `new WebSocket(url, protocols)`. An `Err` means the script should get
    /// `onerror` then `onclose(1006)`. TCP and TLS connect before returning.
    pub fn open<P: Platform<Conn = C>>(
        client: &mut Client<P>,
        page: &str,
        url: &str,
        protocols: &[&str],
    ) -> Result<Self, String> {
        let (target, origin) = check(page, url)?;
        let pending = client.websocket_start(&target, &origin, protocols)?;
        Ok(Self {
            link: Link::Pending(pending),
            state: CONNECTING,
            queue: VecDeque::new(),
        })
    }

    pub fn ready_state(&self) -> u8 {
        self.state
    }

    /// The `protocol` property.
    pub fn protocol(&self) -> &str {
        match &self.link {
            Link::Open(socket) => socket.protocol.as_deref().unwrap_or(""),
            Link::Pending(_) => "",
        }
    }

    /// The connection, to find the descriptor to poll.
    pub fn connection(&self) -> Option<&C> {
        match &self.link {
            Link::Open(socket) => Some(socket.transport().connection()),
            Link::Pending(pending) => pending.connection(),
        }
    }

    /// The `bufferedAmount` property.
    pub fn buffered_amount(&self) -> usize {
        self.queue.iter().map(|(_, data)| data.len()).sum()
    }

    /// `send(data)`: queued for the next `poll`. Dropped once closing; a
    /// script sending while `CONNECTING` should get `InvalidStateError`.
    pub fn send(&mut self, binary: bool, data: &[u8]) -> Result<(), String> {
        if self.state == CONNECTING {
            return Err(String::from("InvalidStateError"));
        }
        if self.state == OPEN {
            if self.buffered_amount() + data.len() > MAX_MESSAGE {
                return Err(String::from("cola de envío llena"));
            }
            self.queue.push_back((binary, data.to_vec()));
        }
        Ok(())
    }

    fn flush<P: Platform>(&mut self, p: &mut P) -> Result<(), String> {
        let Link::Open(socket) = &mut self.link else {
            return Ok(());
        };
        while let Some((binary, data)) = self.queue.pop_front() {
            if binary {
                socket.send_binary(p, &data)?;
            } else {
                socket.send_text(p, &String::from_utf8_lossy(&data))?;
            }
        }
        Ok(())
    }

    /// `close(code)`. `onclose` fires from `poll`.
    pub fn close<P: Platform>(&mut self, p: &mut P, code: u16) {
        if self.state == OPEN {
            // A failed send surfaces as a lost connection in `poll`.
            let _ = self.flush(p);
            if let Link::Open(socket) = &mut self.link {
                let _ = socket.close(p, code);
            }
            self.state = CLOSING;
        } else if self.state == CONNECTING {
            self.state = CLOSING;
        }
    }

    fn lost(&mut self, events: &mut Vec<Event>, error: String) {
        self.state = CLOSED;
        self.queue.clear();
        events.push(Event::Error(error));
        events.push(Event::Close(1006));
    }

    /// Writes what is queued and returns the events that are ready.
    pub fn poll<P: Platform>(&mut self, p: &mut P, cookies: &mut CookieJar) -> Vec<Event> {
        let mut events = Vec::new();
        if let Link::Pending(pending) = &mut self.link {
            if self.state == CLOSING {
                self.lost(&mut events, String::from("cerrado antes de abrir"));
                return events;
            }
            if self.state == CLOSED {
                return events;
            }
            match pending.poll(cookies) {
                Ok(None) => return events,
                Ok(Some(socket)) => {
                    self.link = Link::Open(socket);
                    self.state = OPEN;
                    events.push(Event::Open);
                }
                Err(e) => {
                    self.lost(&mut events, e);
                    return events;
                }
            }
        }
        if self.state != CLOSED
            && let Err(e) = self.flush(p)
        {
            self.lost(&mut events, e);
        }
        while self.state != CLOSED && events.len() < BATCH {
            let Link::Open(socket) = &mut self.link else {
                break;
            };
            match socket.try_recv(p) {
                Ok(None) => break,
                Ok(Some(Message::Close(code))) => {
                    self.state = CLOSED;
                    events.push(Event::Close(code));
                }
                Ok(Some(message)) => {
                    if self.state == OPEN {
                        events.push(Event::Message(message));
                    }
                }
                Err(e) => self.lost(&mut events, e),
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_content_and_origin() {
        assert!(check("https://a.test/x", "ws://b.test/").is_err());
        assert!(check("https://a.test/x", "http://b.test/").is_err());
        let (url, origin) = check("https://a.test/x", "wss://b.test/s").unwrap();
        assert_eq!((url.port, origin.as_str()), (443, "https://a.test"));
        assert_eq!(check("file:///p.html", "ws://b.test/").unwrap().1, "null");
    }
}
