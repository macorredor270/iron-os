//! State behind a JavaScript `WebSocket` object, independent of the engine:
//! `readyState`, `send`, `close` and the events to dispatch. The script
//! bindings own one per object and call `poll` from the page's event loop.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_net::http::{Client, Platform, Stream};
use iron_net::tls::Transport;
use iron_net::url::Url;
use iron_net::websocket::{Message, WebSocket};

/// `readyState` values. There is no `CONNECTING` (0) after `open` returns:
/// the handshake is synchronous.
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

pub struct JsSocket<C: Transport> {
    socket: WebSocket<C>,
    state: u8,
    opened: bool,
}

impl<C: Transport> JsSocket<Stream<C>> {
    /// `new WebSocket(url, protocols)`. An `Err` means the script should get
    /// `onerror` then `onclose(1006)`.
    pub fn open<P: Platform<Conn = C>>(
        client: &mut Client<P>,
        page: &str,
        url: &str,
        protocols: &[&str],
    ) -> Result<Self, String> {
        let (target, origin) = check(page, url)?;
        client.websocket(&target, &origin, protocols).map(Self::new)
    }
}

impl<C: Transport> JsSocket<C> {
    pub fn new(socket: WebSocket<C>) -> Self {
        Self {
            socket,
            state: OPEN,
            opened: false,
        }
    }

    pub fn ready_state(&self) -> u8 {
        self.state
    }

    /// The `protocol` property.
    pub fn protocol(&self) -> &str {
        self.socket.protocol.as_deref().unwrap_or("")
    }

    /// The connection, to find the descriptor to poll.
    pub fn transport(&self) -> &C {
        self.socket.transport()
    }

    /// `send(text)`; dropped once closing, as browsers do.
    pub fn send<P: Platform>(&mut self, p: &mut P, text: &str) -> Result<(), String> {
        if self.state != OPEN {
            return Ok(());
        }
        self.socket.send_text(p, text)
    }

    /// `close(code)`. `onclose` fires when the server answers.
    pub fn close<P: Platform>(&mut self, p: &mut P, code: u16) {
        if self.state == OPEN {
            // A failed send surfaces as a lost connection in `poll`.
            let _ = self.socket.close(p, code);
            self.state = CLOSING;
        }
    }

    /// Events that are ready, without blocking.
    pub fn poll<P: Platform>(&mut self, p: &mut P) -> Vec<Event> {
        let mut events = Vec::new();
        if !core::mem::replace(&mut self.opened, true) {
            events.push(Event::Open);
        }
        while self.state != CLOSED && events.len() < BATCH {
            match self.socket.try_recv(p) {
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
                Err(e) => {
                    self.state = CLOSED;
                    events.push(Event::Error(e.to_string()));
                    events.push(Event::Close(1006));
                }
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
