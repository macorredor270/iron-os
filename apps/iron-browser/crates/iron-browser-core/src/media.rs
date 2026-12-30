//! The `media` native behind `media.js`: the sample buffers of the page, the
//! decoder of each video element and the pictures they show.

use crate::browser::{self, Fetched, Loader};
use crate::page_dom::{self, Host, node_of, text_arg};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use iron_dom::NodeId;
use iron_image::Image;
use iron_js::{Engine, Object, Value};
use iron_media::{Buffer, Container, Picture, Player, TrackKind, VideoDecoder};

/// Bytes of samples all the buffers of a page hold together.
const QUOTA: usize = 96 << 20;
/// The largest file `<video src>` downloads.
// shortcut: the whole file at once; ask by ranges when longer ones matter.
const MAX_FILE: usize = 64 << 20;
const MAX_BUFFERS: usize = 16;
/// Sides of a picture.
const MAX_SIDE: u32 = 4096;

/// The one place where the browser gets a decoder for a codec; what it
/// returns decides what pages are told can be played.
fn video_decoder(codec: &str) -> Option<Box<dyn VideoDecoder>> {
    if codec != "vp9" && !codec.starts_with("vp09.00.") {
        return None;
    }
    #[cfg(test)]
    return Some(Box::new(tests::Fake(0)));
    #[cfg(not(test))]
    Some(Box::new(Vp9(iron_video::Decoder::new())))
}

#[cfg_attr(test, allow(dead_code))]
struct Vp9(iron_video::Decoder);

impl VideoDecoder for Vp9 {
    fn decode(&mut self, packet: &[u8]) -> Result<Vec<Picture>, ()> {
        let frames = self.0.decode(packet).map_err(|_| ())?;
        Ok(frames
            .iter()
            .map(|frame| {
                let mut rgba = Vec::new();
                frame.to_rgba(&mut rgba);
                Picture {
                    width: frame.width as u32,
                    height: frame.height as u32,
                    rgba,
                }
            })
            .collect())
    }

    fn skip(&mut self, packet: &[u8]) -> Result<(), ()> {
        self.0.decode(packet).map(|_| ()).map_err(|_| ())
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}

struct Slot {
    /// `None` until the first bytes of a file tell its container.
    buffer: Option<Buffer>,
    /// Its bytes came from another origin: canvases may show, not read, them.
    foreign: bool,
}

/// A download for an element, out of the engine.
struct Flight {
    wire: u32,
    node: usize,
    /// The buffer it fills; 0 for a poster.
    buffer: u32,
    foreign: bool,
}

#[derive(Default)]
pub(crate) struct Media {
    slots: BTreeMap<u32, Slot>,
    last: u32,
    players: BTreeMap<usize, Player>,
    /// Elements whose entry of `Host::images` is what they show.
    showing: BTreeSet<usize>,
    flights: Vec<Flight>,
    /// A picture changed size: the page lays out again.
    resized: bool,
    /// Another tab is on screen.
    hidden: bool,
}

impl Media {
    pub(crate) fn shows(&self, node: usize) -> bool {
        self.showing.contains(&node)
    }
}

pub(crate) fn take_resized(engine: &mut Engine) -> bool {
    engine
        .host_mut::<Host>()
        .is_some_and(|host| core::mem::take(&mut host.media.resized))
}

pub(crate) fn set_hidden(engine: &mut Engine, hidden: bool) {
    if let Some(host) = engine.host_mut::<Host>() {
        host.media.hidden = hidden;
    }
}

fn number(args: &[Value], at: usize) -> f64 {
    match args.get(at) {
        Some(Value::Number(n)) => *n,
        _ => 0.0,
    }
}

fn micros(seconds: f64) -> i64 {
    (seconds * 1e6) as i64
}

fn seconds(micros: i64) -> f64 {
    micros as f64 / 1e6
}

fn array(engine: &mut Engine, list: Vec<Value>) -> Value {
    Value::Object(engine.heap_mut().alloc_array(list))
}

fn numbers(engine: &mut Engine, list: &[f64]) -> Value {
    let list = list.iter().map(|&n| Value::Number(n)).collect();
    array(engine, list)
}

/// The bytes of a typed array or `ArrayBuffer`.
fn bytes(engine: &Engine, value: &Value) -> Option<Vec<u8>> {
    let Value::Object(id) = value else {
        return None;
    };
    let Some(Object::Typed(view)) = engine.heap().get(*id) else {
        return None;
    };
    let data = view.data.borrow();
    let end = view.offset + view.len * view.kind.size();
    data.get(view.offset..end).map(<[u8]>::to_vec)
}

/// `media(operation, ...)`; element operations have the element as `this`.
pub(crate) fn call(engine: &mut Engine, this: &Value, args: &[Value]) -> Value {
    let op = text_arg(engine, args, 0);
    let id = number(args, 1) as u32;
    let node = node_of(engine, this).map(|n| n.0);
    let data = match op.as_str() {
        "append" => args.get(2).and_then(|v| bytes(engine, v)),
        _ => None,
    };
    let text = text_arg(engine, args, 1);
    let text_of_type = text_arg(engine, args, 2);
    let Some(host) = engine.host_mut::<Host>() else {
        return Value::Null;
    };
    match op.as_str() {
        "supported" => Value::Bool(video_decoder(&text).is_some()),
        "hidden" => Value::Bool(host.media.hidden),
        "new" => {
            if host.media.slots.len() >= MAX_BUFFERS {
                return Value::Number(0.0);
            }
            host.media.last += 1;
            let buffer = match text.as_str() {
                "webm" => Some(Buffer::new(Container::WebM)),
                "mp4" => Some(Buffer::new(Container::Mp4)),
                _ => None,
            };
            let slot = Slot {
                buffer,
                foreign: false,
            };
            host.media.slots.insert(host.media.last, slot);
            Value::Number(f64::from(host.media.last))
        }
        "free" => {
            host.media.slots.remove(&id);
            Value::Null
        }
        "append" => {
            let (code, init) = append(host, id, &data.unwrap_or_default(), number(args, 3));
            describe(engine, id, code, init)
        }
        "detach" => {
            if let Some(node) = node {
                host.media.players.remove(&node);
                host.media.flights.retain(|f| f.node != node);
                if host.media.showing.remove(&node) {
                    host.images.remove(&node);
                    host.media.resized = true;
                    host.drawn = true;
                }
            }
            Value::Null
        }
        "seek" => {
            if let Some(player) = node.and_then(|n| host.media.players.get_mut(&n)) {
                player.seek();
            }
            Value::Null
        }
        "frame" => match node {
            Some(node) => {
                let out = frame(host, node, id, micros(number(args, 2)), number(args, 3));
                numbers(engine, &out)
            }
            None => Value::Null,
        },
        _ => {
            let Some(buffer) = host
                .media
                .slots
                .get_mut(&id)
                .and_then(|s| s.buffer.as_mut())
            else {
                return numbers(engine, &[]);
            };
            match op.as_str() {
                // offset, sequence, window start and end.
                "set" => {
                    buffer.offset = micros(number(args, 2));
                    let sequence = number(args, 3) != 0.0;
                    if sequence != buffer.sequence {
                        buffer.set_sequence(sequence);
                    }
                    if sequence && number(args, 6) != 0.0 {
                        buffer.group = Some(buffer.offset);
                    }
                    buffer.window = (micros(number(args, 4)), micros(number(args, 5)));
                    Value::Null
                }
                "offset" => Value::Number(seconds(buffer.offset)),
                "type" => {
                    buffer.set_container(match text_of_type.as_str() {
                        "mp4" => Container::Mp4,
                        _ => Container::WebM,
                    });
                    Value::Null
                }
                "abort" => {
                    buffer.abort();
                    Value::Null
                }
                "remove" => {
                    buffer.remove(micros(number(args, 2)), micros(number(args, 3)));
                    Value::Null
                }
                "buffered" => {
                    let ranges = buffer.buffered(number(args, 2) != 0.0);
                    let flat: Vec<f64> = ranges
                        .iter()
                        .flat_map(|r| [seconds(r.0), seconds(r.1)])
                        .collect();
                    numbers(engine, &flat)
                }
                _ => Value::Null,
            }
        }
    }
}

/// 0 is success, 1 a stream that cannot be read and 2 no room.
fn append(host: &mut Host, id: u32, data: &[u8], now: f64) -> (u8, bool) {
    let used: usize = host
        .media
        .slots
        .values()
        .filter_map(|s| s.buffer.as_ref().map(|b| b.bytes))
        .sum();
    let Some(slot) = host.media.slots.get_mut(&id) else {
        return (1, false);
    };
    if slot.buffer.is_none() {
        slot.buffer = Container::sniff(data).map(Buffer::new);
    }
    let Some(buffer) = slot.buffer.as_mut() else {
        return (1, false);
    };
    let over = (used + data.len()).saturating_sub(QUOTA);
    if over > 0 {
        let before = buffer.bytes;
        buffer.evict(micros(now), over);
        if before - buffer.bytes < over {
            return (2, false);
        }
    }
    match buffer.append(data) {
        Ok(init) => (0, init),
        Err(_) => (1, false),
    }
}

/// `[code, init, duration or -1, highest end, [kind, codec, width, height]...]`
fn describe(engine: &mut Engine, id: u32, code: u8, init: bool) -> Value {
    let mut out = [f64::from(code), f64::from(u8::from(init)), -1.0, 0.0];
    let mut tracks = Vec::new();
    if let Some(buffer) = engine
        .host::<Host>()
        .and_then(|h| h.media.slots.get(&id)?.buffer.as_ref())
    {
        out[2] = buffer.duration.map_or(-1.0, seconds);
        out[3] = buffer.buffered(false).last().map_or(0.0, |r| seconds(r.1));
        if init {
            tracks = buffer.tracks.clone();
        }
    }
    let mut list: Vec<Value> = out.iter().map(|&n| Value::Number(n)).collect();
    for track in tracks {
        let kind = match track.kind {
            TrackKind::Video => 1.0,
            TrackKind::Audio => 2.0,
            TrackKind::Other => continue,
        };
        let fields = alloc::vec![
            Value::Number(kind),
            Value::str(&track.codec),
            Value::Number(f64::from(track.width)),
            Value::Number(f64::from(track.height)),
        ];
        list.push(array(engine, fields));
    }
    array(engine, list)
}

/// Shows `image` for the element `node`.
fn show(host: &mut Host, node: usize, image: Image, foreign: bool) {
    let shown = host.media.showing.contains(&node);
    let old = host.images.insert(node, (Rc::new(image), foreign));
    let size = host.images.get(&node).map(|(i, _)| (i.width, i.height));
    if !shown || old.map(|(i, _)| (i.width, i.height)) != size {
        host.media.resized = true;
    }
    host.media.showing.insert(node);
    host.drawn = true;
}

/// `[flags, time of the picture, width, height, next packet or -1]`; flags:
/// 1 a new picture, 2 more is due now, 4 it cannot be decoded.
fn frame(host: &mut Host, node: usize, id: u32, now: i64, budget: f64) -> [f64; 5] {
    let mut out = [0.0, 0.0, 0.0, 0.0, -1.0];
    let Some(slot) = host.media.slots.get(&id) else {
        return out;
    };
    let foreign = slot.foreign;
    let Some((track, samples)) = slot.buffer.as_ref().and_then(Buffer::video) else {
        return out;
    };
    let player = match host.media.players.entry(node) {
        alloc::collections::btree_map::Entry::Occupied(player) => player.into_mut(),
        alloc::collections::btree_map::Entry::Vacant(free) => {
            let Some(decoder) = video_decoder(&track.codec) else {
                out[0] = 4.0;
                return out;
            };
            free.insert(Player::new(decoder))
        }
    };
    let step = player.step(samples, now, budget.clamp(1.0, 60.0) as usize);
    let mut flags = u8::from(step.more) * 2 + u8::from(player.errors > 30) * 4;
    out[4] = step.next.map_or(-1.0, seconds);
    if let Some((picture, at)) = step.picture {
        let (w, h) = (picture.width, picture.height);
        if (1..=MAX_SIDE).contains(&w)
            && (1..=MAX_SIDE).contains(&h)
            && picture.rgba.len() == w as usize * h as usize * 4
        {
            flags |= 1;
            out[1] = seconds(at);
            out[2] = f64::from(w);
            out[3] = f64::from(h);
            let image = Image {
                width: w as usize,
                height: h as usize,
                rgba: picture.rgba,
                density: 1,
                vector: None,
                kept: None,
            };
            show(host, node, image, foreign);
        }
    }
    out[0] = f64::from(flags);
    out
}

/// Downloads for elements: media files straight into their buffer, so that
/// another origin's bytes never pass through the page's scripts, and posters.
pub(crate) fn pump(
    engine: &mut Engine,
    page_url: &str,
    loader: &mut dyn Loader,
    wire: impl Fn() -> u32,
) -> Vec<(NodeId, u32, bool)> {
    let mut done = Vec::new();
    loop {
        let next = engine.global_value("$iron_next_media");
        let Ok(Value::Object(wanted)) = engine.call_function(next, Value::Undefined, Vec::new())
        else {
            break;
        };
        let wanted = engine.heap().array_elements(wanted).unwrap_or_default();
        let [element, url, buffer] = wanted.as_slice() else {
            break;
        };
        let Some(node) = node_of(engine, element) else {
            continue;
        };
        let url = url.to_js_string(engine.heap());
        let buffer = number(core::slice::from_ref(buffer), 0) as u32;
        let mut flight = Flight {
            wire: wire(),
            node: node.0,
            buffer,
            foreign: false,
        };
        let now = match browser::resolve_href(page_url, &url) {
            browser::Target::Network(target) => {
                flight.foreign = browser::origin(&target) != browser::origin(page_url);
                loader.start_fetch(flight.wire, &target)
            }
            // Only a local page may read local files.
            browser::Target::File(path)
                if page_url.starts_with("file://") || page_url.starts_with('/') =>
            {
                Some(loader.load(&path).map(|body| Fetched {
                    url: path,
                    status: 200,
                    content_type: String::new(),
                    body,
                    security: String::new(),
                    headers: Vec::new(),
                }))
            }
            _ => Some(Err(String::new())),
        };
        match now {
            Some(result) => done.push(arrived(engine, page_url, flight, result)),
            None => {
                if let Some(host) = engine.host_mut::<Host>() {
                    host.media.flights.push(flight);
                }
            }
        }
    }
    let flights = engine
        .host_mut::<Host>()
        .map(|h| core::mem::take(&mut h.media.flights))
        .unwrap_or_default();
    for flight in flights {
        match loader.poll_fetch(flight.wire) {
            Some(result) => done.push(arrived(engine, page_url, flight, result)),
            None => {
                if let Some(host) = engine.host_mut::<Host>() {
                    host.media.flights.push(flight);
                }
            }
        }
    }
    done
}

/// The element, its buffer (0 for a poster) and whether it worked.
fn arrived(
    engine: &mut Engine,
    page_url: &str,
    flight: Flight,
    result: Result<Fetched, String>,
) -> (NodeId, u32, bool) {
    let node = NodeId(flight.node);
    let foreign = |f: &Fetched| {
        flight.foreign
            || (f.url.starts_with("http") && browser::origin(&f.url) != browser::origin(page_url))
    };
    let body = result
        .ok()
        .filter(|f| f.status < 400 && f.body.len() <= MAX_FILE);
    let mut ok = false;
    if let Some(f) = body {
        let foreign = foreign(&f);
        if flight.buffer == 0 {
            if let Ok(image) = iron_image::decode(&f.body)
                && page_dom::picture_fits(engine, &Rc::new(image.clone()))
                && let Some(host) = engine.host_mut::<Host>()
            {
                // A frame that is already there stays.
                if !host.media.showing.contains(&flight.node) {
                    show(host, flight.node, image, foreign);
                }
                ok = true;
            }
        } else if let Some(host) = engine.host_mut::<Host>() {
            if let Some(slot) = host.media.slots.get_mut(&flight.buffer) {
                slot.foreign = foreign;
            }
            ok = append(host, flight.buffer, &f.body, 0.0).0 == 0;
        }
    }
    (node, flight.buffer, ok)
}

/// What `$iron_media_done` gets after a download into `buffer`.
pub(crate) fn outcome(engine: &mut Engine, buffer: u32, ok: bool) -> Value {
    describe(engine, buffer, u8::from(!ok), ok)
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::browser::{Fetched, Loader, Post};
    use alloc::string::String;
    use alloc::vec::Vec;
    use iron_media::{Picture, VideoDecoder};

    /// A 4x2 picture for every packet, red counting them.
    pub(crate) struct Fake(pub(crate) u8);

    impl VideoDecoder for Fake {
        fn decode(&mut self, _: &[u8]) -> Result<Vec<Picture>, ()> {
            self.0 = self.0.wrapping_add(1);
            Ok(alloc::vec![Picture {
                width: 4,
                height: 2,
                rgba: [self.0, 0, 0, 255].repeat(8),
            }])
        }

        fn reset(&mut self) {}
    }

    struct Files;

    impl Loader for Files {
        fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
            Err(String::from("no files"))
        }
        fn fetch(&mut self, url: &str, _: Option<&Post>) -> Result<Fetched, String> {
            let body: &[u8] = match url.rsplit('/').next() {
                Some("av.webm") => include_bytes!("../../iron-media/tests/data/av.webm"),
                Some("video.mp4") => include_bytes!("../../iron-media/tests/data/video.mp4"),
                _ => return Err(String::from("not found")),
            };
            Ok(Fetched {
                url: String::from(url),
                status: 200,
                content_type: String::new(),
                body: body.to_vec(),
                security: String::new(),
                headers: Vec::new(),
            })
        }
    }

    /// The text a page leaves in `<p>` once it has run.
    fn run(body: &str) -> String {
        let html = alloc::format!(
            "<video></video><p></p><script>var log = [], v = document.querySelector('video');\
             function say(x) {{ log.push(x); document.querySelector('p').textContent = log.join(' ') }}\
             'loadedmetadata loadeddata canplay play playing waiting seeking seeked ended'.split(' ')\
             .forEach(n => v.addEventListener(n, () => say(n)));{body}</script>"
        );
        let mut dom = iron_html::parse(&html).unwrap();
        let report = crate::scripts::run_page(&mut dom, "http://iron.test/", &mut Files);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        dom.dump()
    }

    fn has(dump: &str, text: &str) {
        assert!(dump.contains(text), "no {text:?} in {dump}");
    }

    #[test]
    fn media_source_from_append_to_ended() {
        let dump = run(
            "var ms = new MediaSource(); v.src = URL.createObjectURL(ms);\
             ms.onsourceopen = async () => {\
               var sb = ms.addSourceBuffer('video/webm; codecs=\"vp09.00.10.08,opus\"');\
               ['updatestart', 'update', 'updateend'].forEach(n => sb.addEventListener(n, () => say(n)));\
               sb.onupdateend = () => { sb.onupdateend = null;\
                 say('buffered=' + sb.buffered.start(0).toFixed(0) + '-' + sb.buffered.end(0).toFixed(0));\
                 ms.endOfStream(); v.play().then(() => say('resolved')) };\
               sb.appendBuffer(await (await fetch('av.webm')).arrayBuffer());\
             };\
             v.onended = () => { var c = document.createElement('canvas').getContext('2d');\
               c.drawImage(v, 0, 0);\
               say('at=' + v.currentTime.toFixed(0) + ' ' + v.videoWidth + 'x' + v.videoHeight\
                 + ' red=' + (c.getImageData(0, 0, 1, 1).data[0] > 0)) };",
        );
        // The order of the specification.
        has(
            &dump,
            "updatestart loadedmetadata update buffered=0-1 updateend",
        );
        has(&dump, "loadeddata canplay");
        has(&dump, "playing");
        has(&dump, "resolved");
        has(&dump, "ended at=1 4x2 red=true");
    }

    #[test]
    fn a_plain_source_plays_and_seeks() {
        let dump = run(
            "v.src = 'video.mp4'; v.requestVideoFrameCallback((t, m) => say('frame=' + m.width));\
             v.onloadedmetadata = () => say(v.videoWidth + 'x' + v.videoHeight + ' ' + v.duration.toFixed(0));\
             v.oncanplay = () => { v.oncanplay = null; v.currentTime = 0.7 };\
             v.onseeked = () => say('now=' + v.currentTime.toFixed(1) + ' ' + v.paused);",
        );
        // The fake decoder's size has replaced the declared one already.
        has(&dump, "loadedmetadata 4x2 1");
        has(&dump, "frame=4");
        has(&dump, "seeked now=0.7 true");
    }

    #[test]
    fn only_what_can_be_decoded_is_claimed() {
        let dump = run("var t = MediaSource.isTypeSupported;\
             say([t('video/webm; codecs=\"vp9\"'), t('video/mp4; codecs=\"avc1.64001f\"'), t('video/mp4'),\
               t('audio/mp4; codecs=\"mp4a.40.2\"'), t('video/webm; codecs=\"vp09.02.10.10\"')].join());\
             say(v.canPlayType('video/webm; codecs=vp9') + ',' + v.canPlayType('video/ogg'));\
             v.src = 'missing.mp4'; v.play().catch(e => say(e.name + ' ' + v.error.code));");
        has(&dump, "true,false,false,true,false probably,");
        has(&dump, "NotSupportedError 4");
    }
}
