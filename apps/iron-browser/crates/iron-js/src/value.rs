//! Values, objects and conversions.
//!
//! Objects live in a [`Heap`] and are referenced by a small integer handle, not
//! by `Rc` cycles. That is deliberate: the mark-sweep collector of the next
//! level walks these handles, and nothing in this module needs to change when
//! it arrives.
//!
//! Closures keep their defining scope alive through [`ScopeEnv`], an environment
//! chain. Every function call creates one, so an inner function can write to an
//! outer variable and the change survives the return of the outer function.

use self::layout::flag;
use crate::slots::Slots;
use crate::units::{Text, hash_of};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::sync::atomic::{AtomicU32, Ordering};

use crate::JsError;
use crate::bytecode::FunctionProto;

/// Handle of an object in the heap.
pub type ObjId = u32;

/// A JavaScript value. Machine code reads it: see [`layout`].
#[derive(Clone, Debug, PartialEq)]
#[repr(C, u8)]
pub enum Value {
    /// Slot of a `let`/`const` that has not been initialised yet (TDZ). Among
    /// the elements of an array, a hole; only this file and `array.rs` see it.
    Tdz = 0,
    Number(f64) = 1,
    Object(ObjId) = 2,
    Bool(bool) = 3,
    Undefined = 4,
    Null = 5,
    /// From here on, values that count their references.
    Str(Text) = 6,
    BigInt(Rc<crate::bigint::Big>) = 7,
}

/// Environment of one function activation, or of one iteration of a loop.
#[derive(Debug)]
pub struct ScopeEnv {
    /// Number of the first slot: a loop's environment only holds its own.
    start: usize,
    pub values: RefCell<Vec<Value>>,
    pub parent: Option<Rc<ScopeEnv>>,
    /// Set in the frame of a method: the object `super` starts from.
    pub home: Cell<Option<ObjId>>,
    /// The last collection that walked this environment.
    seen: Cell<u32>,
}

impl ScopeEnv {
    /// Holds the slots `start..end`; those in `tdz` are not initialised yet.
    pub fn new(start: u16, end: u16, parent: Option<Rc<ScopeEnv>>, tdz: &[u16]) -> Rc<ScopeEnv> {
        let mut values = alloc::vec![Value::Undefined; end.saturating_sub(start) as usize];
        for slot in tdz {
            if let Some(value) = slot
                .checked_sub(start)
                .and_then(|slot| values.get_mut(slot as usize))
            {
                *value = Value::Tdz;
            }
        }
        Rc::new(ScopeEnv {
            start: start as usize,
            values: RefCell::new(values),
            parent,
            home: Cell::new(None),
            seen: Cell::new(0),
        })
    }

    /// Lets go of everything, keeping the room for the slots.
    pub(crate) fn release(&mut self) {
        self.values.get_mut().clear();
        self.parent = None;
    }

    /// [`ScopeEnv::new`] over a released environment.
    pub(crate) fn reuse(&mut self, end: u16, parent: Option<Rc<ScopeEnv>>, tdz: &[u16]) {
        let values = self.values.get_mut();
        values.resize_with(end as usize, || Value::Undefined);
        for &slot in tdz {
            if let Some(value) = values.get_mut(slot as usize) {
                *value = Value::Tdz;
            }
        }
        self.start = 0;
        self.parent = parent;
        self.home.set(None);
        self.seen.set(0);
    }

    /// The environment of the whole call, from one of a loop in it.
    #[cfg(jit)]
    pub(crate) fn of_call(&self) -> &ScopeEnv {
        let mut env = self;
        while env.start != 0
            && let Some(parent) = env.parent.as_deref()
        {
            env = parent;
        }
        env
    }

    pub fn get(&self, slot: u16) -> Value {
        (slot as usize)
            .checked_sub(self.start)
            .and_then(|slot| self.values.borrow().get(slot).cloned())
            .unwrap_or(Value::Undefined)
    }

    pub fn set(&self, slot: u16, value: Value) {
        if let Some(slot) = (slot as usize).checked_sub(self.start)
            && let Some(target) = self.values.borrow_mut().get_mut(slot)
        {
            *target = value;
        }
    }
}

/// Whether an own property can be written, listed or removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attr {
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

impl Attr {
    /// What an ordinary assignment or object literal produces.
    pub const fn data() -> Attr {
        Attr {
            writable: true,
            enumerable: true,
            configurable: true,
        }
    }

    /// A property that is reachable but does not show up in `for…in` or keys.
    pub const fn hidden() -> Attr {
        Attr {
            writable: true,
            enumerable: false,
            configurable: true,
        }
    }

    /// A read-only property that cannot be removed.
    const fn bits(self) -> u8 {
        self.writable as u8 | (self.enumerable as u8) << 1 | (self.configurable as u8) << 2
    }

    pub const fn frozen() -> Attr {
        Attr {
            writable: false,
            enumerable: true,
            configurable: false,
        }
    }
}

/// Properties past this count get an index; a scan wins below it.
const INDEXED: usize = 12;
/// Objects with more properties than this stop sharing their shape.
const SHARED: usize = 48;
/// Most ways out of a shared shape: past it, objects are being used as maps.
/// The empty one is where every kind of object starts, so it takes many more.
const FAN_OUT: usize = 64;
const ROOT_FAN_OUT: usize = 4096;
/// Size of the property cache, a power of two.
const CACHE: usize = 4096;
/// Prototypes a cached lookup checks: DOM elements sit six or seven deep.
const MAX_HOPS: usize = 8;

/// Never reused (short of four billion changes), so an id names one layout.
static SHAPE_IDS: AtomicU32 = AtomicU32::new(1);

fn new_shape_id() -> u32 {
    SHAPE_IDS.fetch_add(1, Ordering::Relaxed)
}

/// A name to look for, with its hash.
#[derive(Clone, Copy)]
struct Name<'a> {
    text: &'a str,
    hash: u32,
}

impl<'a> From<&'a str> for Name<'a> {
    fn from(text: &'a str) -> Name<'a> {
        Name {
            text,
            hash: hash_of(text),
        }
    }
}

impl<'a> From<&'a Text> for Name<'a> {
    #[inline]
    fn from(text: &'a Text) -> Name<'a> {
        Name {
            hash: text.hash(),
            text,
        }
    }
}

/// The keys of an object and their attributes, in insertion order. Shared by
/// every object built the same way; a dictionary owns its own.
#[derive(Debug)]
struct Shape {
    /// Changes whenever the keys or attributes do: what the cache checks.
    id: u32,
    keys: Vec<(Text, Attr)>,
    /// Those of the keys: what a search looks at first.
    hashes: Vec<u32>,
    /// Where each key is in `keys`; empty while the list is short.
    index: Index,
    /// Whether some key may be a symbol.
    symbols: bool,
    shared: bool,
    /// Shared shapes with one key more: their last one.
    next: RefCell<Vec<Rc<Shape>>>,
}

impl Clone for Shape {
    fn clone(&self) -> Shape {
        Shape::new(self.keys.clone(), self.hashes.clone(), false)
    }
}

impl Shape {
    fn new(keys: Vec<(Text, Attr)>, hashes: Vec<u32>, shared: bool) -> Shape {
        let mut shape = Shape {
            id: new_shape_id(),
            symbols: keys.iter().any(|(key, _)| key.starts_with("@@")),
            keys,
            hashes,
            index: Index::default(),
            shared,
            next: RefCell::default(),
        };
        if shape.keys.len() > INDEXED {
            shape.reindex();
        }
        shape
    }

    fn position(&self, key: Name) -> Option<usize> {
        if !self.index.places.is_empty() {
            return self.index.find(key, self).map(|(_, found)| found);
        }
        let mut from = 0;
        // Another key with the same hash is one in four billion.
        while let Some(at) = self.hashes[from..]
            .iter()
            .position(|hash| *hash == key.hash)
        {
            if *self.keys[from + at].0 == *key.text {
                return Some(from + at);
            }
            from += at + 1;
        }
        None
    }

    fn reindex(&mut self) {
        let size = (self.keys.len() * 4).next_power_of_two();
        self.index = Index {
            places: alloc::vec![0; size],
            used: 0,
        };
        for (position, hash) in self.hashes.iter().enumerate() {
            self.index.add(*hash, position);
        }
    }

    /// Adds a key to a shape nobody shares.
    fn push(&mut self, key: &Text, attr: Attr) {
        self.id = new_shape_id();
        self.keys.push((key.clone(), attr));
        self.hashes.push(key.hash());
        self.symbols |= key.starts_with("@@");
        if self.keys.len() <= INDEXED && self.index.places.is_empty() {
            return;
        }
        // Half of the table stays free, so a search ends soon.
        if (self.index.used + 1) * 2 > self.index.places.len() {
            self.reindex();
        } else {
            self.index.add(key.hash(), self.keys.len() - 1);
        }
    }

    /// The shared shape with `key` added, if this one may still grow.
    fn child(&self, key: &Text, attr: Attr) -> Option<Rc<Shape>> {
        if !self.shared || self.keys.len() >= SHARED {
            return None;
        }
        let mut next = self.next.borrow_mut();
        // In order of the key each adds, to be found by halves.
        let hash = key.hash();
        let found = next.binary_search_by(|shape| {
            let last = shape.hashes.last().cmp(&Some(&hash));
            last.then_with(|| match shape.keys.last() {
                Some((name, a)) => name.cmp(key).then(a.bits().cmp(&attr.bits())),
                None => core::cmp::Ordering::Less,
            })
        });
        let at = match found {
            Ok(at) => return Some(next[at].clone()),
            Err(at) => at,
        };
        let most = if self.keys.is_empty() {
            ROOT_FAN_OUT
        } else {
            FAN_OUT
        };
        if next.len() >= most {
            return None;
        }
        let mut keys = Vec::with_capacity(self.keys.len() + 1);
        keys.extend_from_slice(&self.keys);
        keys.push((key.clone(), attr));
        let mut hashes = Vec::with_capacity(keys.len());
        hashes.extend_from_slice(&self.hashes);
        hashes.push(hash);
        let shape = Rc::new(Shape::new(keys, hashes, true));
        next.insert(at, shape.clone());
        Some(shape)
    }

    /// Forgets the shapes no object has, nor leads to one that has.
    fn prune(&self) {
        self.next.borrow_mut().retain(|shape| {
            shape.prune();
            Rc::strong_count(shape) > 1 || !shape.next.borrow().is_empty()
        });
    }
}

/// Additions remembered, a power of two.
const GROWN: usize = 1024;

/// The shared shapes of a heap.
#[derive(Debug)]
struct Shapes {
    /// The empty one, where every other starts.
    root: Rc<Shape>,
    /// The last addition of each kind: to the shape with this id, which gave
    /// this other. Without it each would be a search among the children.
    grown: RefCell<Vec<Option<(u32, Rc<Shape>)>>>,
}

impl Shapes {
    fn new() -> Shapes {
        Shapes {
            root: Rc::new(Shape::new(Vec::new(), Vec::new(), true)),
            grown: RefCell::new(alloc::vec![None; GROWN]),
        }
    }

    fn place(from: u32, hash: u32) -> usize {
        (from.wrapping_mul(0x9E37_79B1).rotate_left(12) ^ hash) as usize & (GROWN - 1)
    }

    /// What adding `key` to an object of shape `from`, which has it not,
    /// gave the last time.
    #[inline]
    fn grown(&self, from: u32, key: &Text, attr: Attr) -> Option<Rc<Shape>> {
        let grown = self.grown.borrow();
        let (before, shape) = grown[Shapes::place(from, key.hash())].as_ref()?;
        let (last, with) = shape.keys.last()?;
        (*before == from && *with == attr && last == key).then(|| shape.clone())
    }

    fn remember(&self, from: u32, shape: &Rc<Shape>) {
        if let Some(hash) = shape.hashes.last() {
            self.grown.borrow_mut()[Shapes::place(from, *hash)] = Some((from, shape.clone()));
        }
    }

    fn prune(&self) {
        self.grown.borrow_mut().fill(None);
        self.root.prune();
    }
}

/// A hash table of positions, probed one after another: 0 is a free place and
/// [`GONE`] a removed one. Its length is a power of two.
#[derive(Debug, Clone, Default)]
struct Index {
    places: Vec<u32>,
    /// Places that are not free.
    used: usize,
}

const GONE: u32 = u32::MAX;

impl Index {
    /// The places a key with this hash may be in, in order.
    fn probe(&self, hash: u32) -> impl Iterator<Item = usize> + use<> {
        let mask = self.places.len().wrapping_sub(1);
        let start = hash as usize;
        (0..=mask).map(move |step| start.wrapping_add(step) & mask)
    }

    /// The place of `key` and its position in the list of `shape`.
    fn find(&self, key: Name, shape: &Shape) -> Option<(usize, usize)> {
        if self.places.is_empty() {
            return None;
        }
        for place in self.probe(key.hash) {
            match self.places[place] {
                0 => return None,
                GONE => {}
                found => {
                    let position = found as usize - 1;
                    if shape.hashes[position] == key.hash && *shape.keys[position].0 == *key.text {
                        return Some((place, position));
                    }
                }
            }
        }
        None
    }

    /// Adds a key that is not in the table, which has a free place.
    fn add(&mut self, hash: u32, position: usize) {
        if let Some(place) = self.probe(hash).find(|place| self.places[*place] == 0) {
            self.places[place] = position as u32 + 1;
            self.used += 1;
        }
    }
}

impl PlainObject {
    fn writable(&self, slot: usize) -> bool {
        let shape = self.shape.as_ref();
        shape.is_some_and(|shape| shape.keys.get(slot).is_some_and(|key| key.1.writable))
    }

    /// Number of the layout: 0 before the first property.
    #[inline(always)]
    fn id(&self) -> u32 {
        self.shape_id
    }

    #[inline]
    fn position<'a>(&self, key: impl Into<Name<'a>>) -> Option<usize> {
        self.shape.as_ref()?.position(key.into())
    }

    fn at(&self, position: usize) -> Option<(&Text, &Value, Attr)> {
        let (name, attr) = self.shape.as_ref()?.keys.get(position)?;
        Some((name, self.values.get(position)?, *attr))
    }

    pub fn get(&self, key: &str) -> Option<(&Text, &Value, Attr)> {
        self.at(self.position(key)?)
    }

    fn get_mut(&mut self, key: &str) -> Option<(&mut Value, Attr)> {
        let position = self.position(key)?;
        let attr = self.shape.as_ref()?.keys[position].1;
        Some((&mut self.values[position], attr))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Text, &Value, Attr)> {
        let keys = self.shape.as_ref().map_or(&[][..], |shape| &shape.keys);
        keys.iter()
            .zip(self.values.iter())
            .map(|((name, attr), value)| (name, value, *attr))
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    fn take_shape(&mut self, shape: Rc<Shape>) {
        self.shape_id = shape.id;
        self.shape = Some(shape);
    }

    /// Changes the shape, made this object's own first.
    fn reshape(&mut self, change: impl FnOnce(&mut Shape)) {
        let Some(shape) = self.shape.as_mut() else {
            return;
        };
        if shape.shared {
            *shape = Rc::new(Shape::clone(shape));
        }
        let own = Rc::make_mut(shape);
        change(own);
        self.shape_id = own.id;
    }

    fn set_attr(&mut self, position: usize, attr: Attr) {
        if self.at(position).is_some_and(|slot| slot.2 != attr) {
            self.reshape(|shape| {
                shape.id = new_shape_id();
                shape.keys[position].1 = attr;
            });
        }
    }

    /// Adds or replaces a property.
    fn put(&mut self, key: &Text, value: Value, attr: Attr, shapes: &Shapes) {
        let from = self.shape_id;
        if let Some(shape) = shapes.grown(from, key, attr) {
            self.take_shape(shape);
            self.values.push(value);
            return;
        }
        if let Some(position) = self.position(key) {
            self.values[position] = value;
            self.set_attr(position, attr);
            return;
        }
        let shape = self.shape.get_or_insert_with(|| shapes.root.clone());
        match shape.child(key, attr) {
            Some(child) => {
                shapes.remember(from, &child);
                self.take_shape(child);
            }
            None => self.reshape(|shape| shape.push(key, attr)),
        }
        self.values.push(value);
    }

    fn remove_value(&mut self, key: &str) {
        let Some(position) = self.position(key) else {
            return;
        };
        self.values.remove(position);
        self.reshape(|shape| {
            shape.id = new_shape_id();
            // The last one removed (a stack, a cache) needs no new index.
            let is_last = position + 1 == shape.keys.len();
            if is_last && let Some((place, _)) = shape.index.find(key.into(), shape) {
                shape.index.places[place] = GONE;
            }
            shape.keys.remove(position);
            shape.hashes.remove(position);
            if !is_last && !shape.index.places.is_empty() {
                shape.reindex();
            }
        });
    }
}

/// Where a property was last found, for objects of one shape.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Hit {
    pub(crate) shape: u32,
    pub(crate) slot: u32,
    /// The prototypes walked to the owner, each with its shape.
    pub(crate) hops: [Hop; 2],
    pub(crate) depth: u32,
    /// For a global: how many `let`/`const` names there were.
    pub(crate) stamp: u32,
    /// Its own, and assignments keep.
    pub(crate) writable: bool,
}

/// A prototype on the way to a property, and the shape it had.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub(crate) struct Hop {
    pub(crate) id: ObjId,
    pub(crate) shape: u32,
}

/// What one instruction remembers about the property it names.
#[derive(Clone, Debug, Default)]
#[repr(C)]
pub struct Site {
    pub(crate) hit: Cell<Hit>,
    /// The shape a read found before that, for an instruction two shapes pass.
    other: OnceCell<Box<Cell<Hit>>>,
    added: RefCell<Option<Box<Added>>>,
}

impl PartialEq for Site {
    fn eq(&self, other: &Site) -> bool {
        self.hit == other.hit
    }
}

/// A write that adds the property: from which shape, past which prototypes,
/// none of which has it, to which shape.
#[derive(Clone, Debug)]
struct Added {
    from: u32,
    protos: [(ObjId, u32); MAX_HOPS],
    depth: u8,
    to: Rc<Shape>,
}

/// Where two properties of an object of one shape are.
#[derive(Clone, Copy, Debug, Default)]
struct Twin {
    shape: u32,
    slots: [usize; 2],
}

/// What a lookup found, for any receiver of one shape whose chain is as it
/// was: each use checks the prototypes and their shapes again, so nothing has
/// to be told of a change, and no entry keeps an object alive.
#[derive(Debug, Default)]
struct Cached {
    key: Option<Text>,
    /// The receiver's.
    shape: u32,
    /// The prototypes walked, each with its shape.
    hops: [Hop; MAX_HOPS],
    depth: u8,
    found: Found,
    /// Where it is in the last object walked.
    slot: u32,
}

#[derive(Clone, Copy, Debug, Default)]
enum Found {
    #[default]
    Data,
    Accessor,
    /// The chain ends without it.
    Absent,
}

/// Whether an object may answer for `key` with something its shape and chain
/// do not tell: what `built_in` makes up, a `prototype` not made yet, and the
/// private names, whose absence is an error.
fn exotic(key: &str) -> bool {
    beyond_shape(key)
        || matches!(
            key,
            "name" | "prototype" | "lastIndex" | "byteLength" | "description"
        )
        || key.starts_with("@@#")
}

/// Whether a plain or array object may have `key` without listing it.
fn beyond_shape(key: &str) -> bool {
    key == "length" || key.starts_with(|c: char| c.is_ascii_digit())
}

fn cache_place(shape: u32, key: &Text) -> usize {
    (shape.wrapping_mul(0x9E37_79B1).rotate_left(12) ^ key.hash()) as usize & (CACHE - 1)
}

/// Named properties and prototype of any object. Machine code reads it: see
/// [`layout`].
#[derive(Debug, Clone)]
#[repr(C)]
pub struct PlainObject {
    /// `shape.id`, or 0 without a shape.
    shape_id: u32,
    /// None is `null` for a plain object, and the prototype of its kind for
    /// the others.
    pub prototype: Link,
    /// `None` until there is a property.
    shape: Option<Rc<Shape>>,
    /// One for each key of the shape. An accessor keeps its place here with
    /// [`Value::Tdz`]; its functions are behind [`Slots::extra`].
    values: Slots<Accessors>,
}

impl Default for PlainObject {
    fn default() -> PlainObject {
        PlainObject::new(Link::NONE)
    }
}

/// What an object without named properties of its own answers with.
const NO_FIELDS: &PlainObject = &PlainObject::new(Link::NONE);

/// An object, or none, in four bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Link(ObjId);

impl Link {
    pub const NONE: Link = Link(ObjId::MAX);

    #[inline(always)]
    pub fn get(self) -> Option<ObjId> {
        (self.0 != ObjId::MAX).then_some(self.0)
    }

    pub fn is_none(self) -> bool {
        self == Link::NONE
    }

    pub fn is_some(self) -> bool {
        self != Link::NONE
    }
}

impl From<ObjId> for Link {
    fn from(id: ObjId) -> Link {
        Link(id)
    }
}

impl From<Option<ObjId>> for Link {
    fn from(id: Option<ObjId>) -> Link {
        id.map_or(Link::NONE, Link)
    }
}

impl core::fmt::Debug for Link {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.get().fmt(f)
    }
}

/// The named properties of a function, made when it gets the first.
#[derive(Debug, Clone, Default)]
#[repr(transparent)]
pub struct Fields(Option<Box<PlainObject>>);

impl Fields {
    fn make(&mut self) -> &mut PlainObject {
        self.0.get_or_insert_default()
    }
}

impl core::ops::Deref for Fields {
    type Target = PlainObject;

    #[inline]
    fn deref(&self) -> &PlainObject {
        self.0.as_deref().unwrap_or(NO_FIELDS)
    }
}

/// The functions of the accessors, in order of the hash of their names.
#[derive(Debug, Clone, Default)]
struct Accessors(Vec<Accessor>);

#[derive(Debug, Clone)]
struct Accessor {
    hash: u32,
    name: Text,
    /// `get name()`, called when the property is read.
    getter: Option<Value>,
    /// `set name(v)`, called when the property is written.
    setter: Option<Value>,
}

impl Accessors {
    /// Where the accessor `key` is, or would be.
    fn place(&self, key: Name) -> Result<usize, usize> {
        self.0
            .binary_search_by(|a| a.hash.cmp(&key.hash).then_with(|| (*a.name).cmp(key.text)))
    }

    fn find<'a>(&self, key: impl Into<Name<'a>>) -> Option<&Accessor> {
        self.place(key.into()).ok().map(|at| &self.0[at])
    }

    fn make(&mut self, key: &Text) -> &mut Accessor {
        let at = match self.place(key.into()) {
            Ok(at) => at,
            Err(at) => {
                let new = Accessor {
                    hash: key.hash(),
                    name: key.clone(),
                    getter: None,
                    setter: None,
                };
                self.0.insert(at, new);
                at
            }
        };
        &mut self.0[at]
    }
}

impl PlainObject {
    const fn new(prototype: Link) -> PlainObject {
        PlainObject {
            shape_id: 0,
            prototype,
            shape: None,
            values: Slots::new(),
        }
    }

    fn getter<'a>(&self, key: impl Into<Name<'a>>) -> Option<Value> {
        self.values.extra()?.find(key)?.getter.clone()
    }

    fn setter<'a>(&self, key: impl Into<Name<'a>>) -> Option<Value> {
        self.values.extra()?.find(key)?.setter.clone()
    }

    fn drop_accessor(&mut self, key: &str) {
        if let Some(accessors) = self.values.extra_mut()
            && let Ok(at) = accessors.place(key.into())
        {
            accessors.0.remove(at);
        }
    }

    fn remove(&mut self, key: &str) {
        self.remove_value(key);
        self.drop_accessor(key);
    }
}

/// What a property holds.
pub enum Slot {
    Data(Value),
    /// The getter, when there is one.
    Accessor(Option<Value>),
}

/// The named properties of the objects that are not plain, by the object: asked
/// for each time an array or a node is read, so finding out takes no search.
#[derive(Debug, Clone, Default)]
struct Extras(Vec<Option<Box<PlainObject>>>);

impl Extras {
    #[inline]
    fn get(&self, id: ObjId) -> Option<&PlainObject> {
        self.0.get(id as usize)?.as_deref()
    }

    fn get_mut(&mut self, id: ObjId) -> Option<&mut PlainObject> {
        self.0.get_mut(id as usize)?.as_deref_mut()
    }
}

/// The built-in prototypes, always the first objects of a heap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Proto {
    Object,
    Function,
    Array,
    String,
    Number,
    Boolean,
    Symbol,
    BigInt,
    Date,
    RegExp,
    Iterator,
    Generator,
    AsyncGenerator,
    Map,
    Set,
    WeakMap,
    WeakSet,
    Promise,
    /// What arrays and collections iterate with: between their iterators and
    /// `%IteratorPrototype%`.
    ListIterator,
    /// `%GeneratorFunction.prototype%`, which every `function*` has.
    GeneratorFunction,
    AsyncGeneratorFunction,
}

/// The object `document.all` is: it passes for `undefined` in tests, `typeof`
/// and `==`. Its place is fixed so that [`Value::truthy`] needs no heap.
pub(crate) const ALL: ObjId = Proto::COUNT;

impl Proto {
    const COUNT: ObjId = 21;

    pub const fn id(self) -> ObjId {
        self as ObjId
    }
}

pub use crate::table::Entries;

/// What an iteration over a collection gives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Keys,
    Values,
    Pairs,
}

/// Where an iteration is.
#[derive(Debug)]
pub enum IterState {
    /// An array, read as it goes, the next index and what to hand out.
    Array(ObjId, usize, Part),
    /// A `Map` or `Set`, and the place to go on from.
    Entries(ObjId, u64, Part),
    Items(Box<alloc::vec::IntoIter<Value>>),
    /// A generator nobody has given a `next` of its own.
    Generator(ObjId),
    /// Anything else, with its `next`.
    Object(Box<(Value, Value)>),
    Done,
}

/// A heap object, 32 bytes long where a pointer has 8: what is bigger or rare
/// goes in a box. Machine code reads it: see [`layout`].
#[derive(Debug)]
#[repr(u8)]
pub enum Object {
    Plain(PlainObject) = 1,
    Array(Vec<Value>) = 2,
    /// Compilation unit plus the environment it closed over.
    Function {
        /// The object a method was written in: where `super` starts.
        home: Link,
        proto: Rc<FunctionProto>,
        env: Option<Rc<ScopeEnv>>,
        props: Fields,
    } = 3,
    Native {
        function: crate::vm::NativeFn,
        name: Text,
        /// Own properties, e.g. `Promise.resolve`.
        props: Fields,
    } = 4,
    /// An `ArrayBuffer`.
    Buffer {
        proto: ObjId,
        data: crate::typed::Bytes,
    } = 5,
    /// A typed array or `DataView` over a buffer.
    Typed(Box<crate::typed::Typed>) = 6,
    /// A `Map`, `Set`, `WeakMap` or `WeakSet`, named by its prototype.
    Collection {
        kind: Proto,
        entries: Box<Entries>,
    } = 7,
    /// A `Date`, holding milliseconds since the epoch.
    Date {
        time: f64,
    } = 8,
    /// A compiled regular expression, with its `lastIndex`.
    RegExp {
        /// `lastIndex` was made read-only by `Object.defineProperty`.
        fixed: bool,
        regex: alloc::rc::Rc<crate::regex::Regex>,
        last_index: Value,
    } = 9,
    /// A `Symbol`: a unique property key, optionally registered with
    /// `Symbol.for`.
    Symbol {
        key: Text,
        description: Option<Text>,
    } = 10,
    /// `new Proxy(target, handler)`; a revoked one has no handler.
    Proxy {
        depth: u8,
        target: ObjId,
        handler: Option<ObjId>,
    } = 11,
    /// The state of a `for…of`, and what `values()` and the like return.
    Iterator(IterState) = 12,
    /// A generator, or an async function that is waiting.
    Coroutine {
        proto: ObjId,
        state: Box<crate::vm::Coroutine>,
    } = 13,
}

/// Longest array an assignment may grow, so a stray index cannot exhaust memory.
pub const MAX_ARRAY: usize = 50_000_000;

/// The `length` the standard gives a built-in function of this name.
#[cold]
fn native_length(name: &str) -> usize {
    match name {
        "Date" | "UTC" => 7,
        "setHours" | "setUTCHours" | "compareExchange" => 4,
        "setFullYear" | "setUTCFullYear" | "setMinutes" | "setUTCMinutes" | "defineProperty"
        | "stringify" | "Uint8Array" | "Int8Array" | "Uint8ClampedArray" | "Uint16Array"
        | "Int16Array" | "Uint32Array" | "Int32Array" | "Float16Array" | "Float32Array"
        | "Float64Array" | "BigInt64Array" | "BigUint64Array" => 3,
        "apply"
        | "assign"
        | "atan2"
        | "construct"
        | "copyWithin"
        | "create"
        | "defineProperties"
        | "getOwnPropertyDescriptor"
        | "hypot"
        | "imul"
        | "is"
        | "max"
        | "min"
        | "parseInt"
        | "pow"
        | "replace"
        | "replaceAll"
        | "set"
        | "setInt8"
        | "setUint8"
        | "setInt16"
        | "setUint16"
        | "setInt32"
        | "setUint32"
        | "setFloat16"
        | "setFloat32"
        | "setFloat64"
        | "setBigInt64"
        | "setBigUint64"
        | "setMonth"
        | "setUTCMonth"
        | "setSeconds"
        | "setUTCSeconds"
        | "setPrototypeOf"
        | "slice"
        | "splice"
        | "split"
        | "subarray"
        | "substring"
        | "substr"
        | "register"
        | "asIntN"
        | "asUintN"
        | "hasOwn"
        | "__defineGetter__"
        | "__defineSetter__"
        | "revocable"
        | "deleteProperty"
        | "toSpliced"
        | "AggregateError"
        | "Proxy"
        | "RegExp" => 2,
        "Array"
        | "ArrayBuffer"
        | "Boolean"
        | "DataView"
        | "Error"
        | "EvalError"
        | "RangeError"
        | "ReferenceError"
        | "SyntaxError"
        | "TypeError"
        | "URIError"
        | "Function"
        | "GeneratorFunction"
        | "AsyncFunction"
        | "AsyncGeneratorFunction"
        | "Number"
        | "Object"
        | "Promise"
        | "String"
        | "WeakRef"
        | "FinalizationRegistry"
        | "BigInt"
        | "for"
        | "__lookupGetter__"
        | "__lookupSetter__"
        | "keyFor"
        | "f16round"
        | "resize"
        | "rawJSON"
        | "isRawJSON"
        | "sumPrecise"
        | "[Symbol.toPrimitive]"
        | "[Symbol.hasInstance]"
        | "set __proto__" => 1,
        "abs" | "acos" | "acosh" | "asin" | "asinh" | "atan" | "atanh" | "cbrt" | "ceil"
        | "clz32" | "cos" | "cosh" | "exp" | "expm1" | "floor" | "fround" | "log" | "log10"
        | "log1p" | "log2" | "round" | "sign" | "sin" | "sinh" | "sqrt" | "tan" | "tanh"
        | "trunc" => 1,
        "add"
        | "all"
        | "allSettled"
        | "any"
        | "at"
        | "bind"
        | "call"
        | "catch"
        | "charAt"
        | "charCodeAt"
        | "codePointAt"
        | "concat"
        | "decodeURI"
        | "decodeURIComponent"
        | "delete"
        | "encodeURI"
        | "encodeURIComponent"
        | "endsWith"
        | "entries"
        | "every"
        | "fill"
        | "filter"
        | "find"
        | "findIndex"
        | "findLast"
        | "findLastIndex"
        | "flatMap"
        | "forEach"
        | "freeze"
        | "from"
        | "fromCharCode"
        | "fromCodePoint"
        | "fromEntries"
        | "get"
        | "getFloat16"
        | "getFloat32"
        | "getFloat64"
        | "getInt16"
        | "getInt32"
        | "getInt8"
        | "getUint16"
        | "getUint32"
        | "getUint8"
        | "getBigInt64"
        | "getBigUint64"
        | "getOwnPropertyNames"
        | "getOwnPropertySymbols"
        | "getPrototypeOf"
        | "has"
        | "hasOwnProperty"
        | "includes"
        | "indexOf"
        | "isArray"
        | "isExtensible"
        | "isFinite"
        | "isFrozen"
        | "isInteger"
        | "isNaN"
        | "isPrototypeOf"
        | "isSafeInteger"
        | "isSealed"
        | "isView"
        | "join"
        | "keys"
        | "lastIndexOf"
        | "localeCompare"
        | "map"
        | "match"
        | "matchAll"
        | "ownKeys"
        | "padEnd"
        | "padStart"
        | "parseFloat"
        | "preventExtensions"
        | "propertyIsEnumerable"
        | "push"
        | "race"
        | "raw"
        | "reduce"
        | "reduceRight"
        | "reject"
        | "repeat"
        | "resolve"
        | "return"
        | "seal"
        | "search"
        | "setDate"
        | "setUTCDate"
        | "setMilliseconds"
        | "setUTCMilliseconds"
        | "setTime"
        | "some"
        | "sort"
        | "startsWith"
        | "test"
        | "then"
        | "throw"
        | "toExponential"
        | "toFixed"
        | "toJSON"
        | "toPrecision"
        | "toSorted"
        | "unshift"
        | "values"
        | "exec"
        | "finally"
        | "group" => 1,
        "parse" => 2,
        "with" => 2,
        _ => 0,
    }
}

/// What a collection has seen and has yet to look into.
struct Marker<'a> {
    flags: &'a mut [u8],
    /// Marked, their contents not yet.
    work: Vec<ObjId>,
    /// The same, for the scopes that say `round`.
    envs: Vec<Rc<ScopeEnv>>,
    round: u32,
}

impl Marker<'_> {
    #[inline(always)]
    fn reach(&mut self, id: ObjId) {
        if let Some(flags) = self.flags.get_mut(id as usize)
            && *flags & flag::MARKED == 0
        {
            *flags |= flag::MARKED;
            self.work.push(id);
        }
    }

    #[inline(always)]
    fn link(&mut self, link: Link) {
        if let Some(id) = link.get() {
            self.reach(id);
        }
    }

    #[inline(always)]
    fn value(&mut self, value: &Value) {
        if let Value::Object(id) = value {
            self.reach(*id);
        }
    }

    fn values(&mut self, values: &[Value]) {
        values.iter().for_each(|value| self.value(value));
    }

    fn env(&mut self, env: &Rc<ScopeEnv>) {
        if env.seen.replace(self.round) != self.round {
            self.envs.push(env.clone());
        }
    }

    fn fields(&mut self, fields: &PlainObject, symbols: &BTreeMap<String, ObjId>) {
        self.values(&fields.values);
        self.link(fields.prototype);
        if fields.shape.as_ref().is_some_and(|shape| shape.symbols) {
            for (name, ..) in fields.iter().filter(|field| field.0.starts_with("@@")) {
                symbols.get(&**name).iter().for_each(|id| self.reach(**id));
            }
        }
        // Accessors are values too: a getter left unmarked would be freed and
        // its slot reused, so reading the property later would call whatever
        // object took it.
        if let Some(accessors) = fields.values.extra() {
            for accessor in &accessors.0 {
                let functions = [&accessor.getter, &accessor.setter];
                functions
                    .iter()
                    .copied()
                    .flatten()
                    .for_each(|f| self.value(f));
            }
        }
    }
}

/// Heap of objects referenced by [`ObjId`].
#[derive(Debug)]
pub struct Heap {
    /// The built-in getters of `length`, `byteLength` and `byteOffset`.
    pub(crate) typed_getters: [ObjId; 3],
    /// Bytes ever given to array buffers.
    pub(crate) buffer_bytes: usize,
    pub(crate) objects: Vec<Option<Object>>,
    /// Bits of [`layout::flag`] for each object.
    pub(crate) flags: Vec<u8>,
    /// Named properties of arrays, dates and the like, which seldom have any.
    extras: Extras,
    /// Sloppy mapped `arguments` objects: maps element index -> parameter slot in `ScopeEnv`.
    mapped_args: BTreeMap<ObjId, (Rc<ScopeEnv>, Vec<Option<u16>>)>,
    /// Where functions of a few shapes have their `prototype`.
    makers: [Cell<(u32, u32)>; 8],
    /// See [`Heap::iterates_as_built`].
    iteration: [Cell<Twin>; 2],
    /// Shapes of prototypes, upwards, seen to have no index.
    bare: Cell<[u32; 4]>,
    /// What the host put behind an object, such as which node it stands for.
    /// Apart from the properties: page code cannot reach or forge it.
    pub(crate) handles: BTreeMap<ObjId, u64>,
    /// Internal slots of the lazily made built-ins, by object.
    pub(crate) internals: BTreeMap<ObjId, Rc<dyn core::any::Any>>,
    /// Their prototypes, by class name.
    pub(crate) intrinsics: Vec<(&'static str, ObjId)>,
    /// Slots freed by the collector, ready to be handed out again.
    free: Vec<ObjId>,
    /// Where each symbol key was last found, so it is not searched for again.
    pub(crate) symbols: BTreeMap<String, ObjId>,
    /// Numbers the collections, for `ScopeEnv::seen`.
    collections: u32,
    shapes: Rc<Shapes>,
    /// An inline cache shared by all sites, by shape and key.
    cache: Vec<Cached>,
}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

impl Heap {
    pub fn new() -> Heap {
        let mut heap = Heap {
            typed_getters: Default::default(),
            buffer_bytes: 0,
            objects: Vec::new(),
            flags: Vec::new(),
            extras: Extras::default(),
            mapped_args: BTreeMap::new(),
            makers: Default::default(),
            iteration: Default::default(),
            bare: Cell::new([0; 4]),
            handles: BTreeMap::new(),
            internals: BTreeMap::new(),
            intrinsics: Vec::new(),
            free: Vec::new(),
            symbols: BTreeMap::new(),
            collections: 0,
            shapes: Rc::new(Shapes::new()),
            cache: core::iter::repeat_with(Cached::default)
                .take(CACHE)
                .collect(),
        };
        for id in 0..=ALL {
            if id == Proto::Function.id() {
                let id = heap.alloc_native("", |_, _, _| Ok(Value::Undefined));
                heap.set_prototype(id, Proto::Object.id());
            } else {
                let above = (id != Proto::Object.id()).then_some(Proto::Object.id());
                heap.alloc(Object::Plain(PlainObject::new(above.into())));
            }
        }
        heap
    }

    /// The elements of an array that `push` and `pop` may change directly.
    pub(crate) fn dense(&mut self, id: ObjId) -> Option<&mut Vec<Value>> {
        if self.flags.get(id as usize)? & (flag::NAMED | flag::SEALED) != 0 {
            return None;
        }
        self.array_mut(id)
    }

    /// Whether `Array.prototype[Symbol.iterator]` is still `values`.
    pub(crate) fn iterates_as_built(&self) -> bool {
        let names = ["@@iterator", "$!values"];
        self.are_same(Proto::Array.id(), names, &self.iteration[0])
    }

    /// Whether the `next` of the built-in iterators is still theirs.
    pub(crate) fn steps_as_built(&self) -> bool {
        let names = ["next", "$!next"];
        self.are_same(Proto::ListIterator.id(), names, &self.iteration[1])
    }

    /// The object in the `prototype` of a function, if it has been made and is
    /// one.
    pub(crate) fn maker(&self, id: ObjId) -> Option<ObjId> {
        let Object::Function { props, .. } = self.get(id)? else {
            return None;
        };
        let place = &self.makers[props.id() as usize % self.makers.len()];
        let (shape, mut slot) = place.get();
        if props.id() == 0 {
            return None;
        }
        if shape != props.id() {
            slot = props.position("prototype")? as u32;
            place.set((props.id(), slot));
        }
        match props.values[slot as usize] {
            Value::Object(id) if !matches!(self.get(id), Some(Object::Symbol { .. })) => Some(id),
            _ => None,
        }
    }

    fn are_same(&self, id: ObjId, names: [&str; 2], twin: &Cell<Twin>) -> bool {
        let Some(fields) = self.plain(id) else {
            return false;
        };
        let mut known = twin.get();
        if known.shape != fields.id() {
            let [Some(one), Some(other)] = names.map(|name| fields.position(name)) else {
                let [one, other] = names.map(|name| self.get_property(id, name));
                return one == other;
            };
            known = Twin {
                shape: fields.id(),
                slots: [one, other],
            };
            twin.set(known);
        }
        let [one, other] = known.slots;
        fields.values[one] == fields.values[other]
    }

    /// An element that is where it seems: no hole, nor a parameter of a
    /// function. One with attributes of its own leaves a hole.
    #[inline]
    pub(crate) fn element(&self, id: ObjId, index: usize) -> Option<&Value> {
        let Some(Object::Array(elements)) = self.get(id) else {
            return None;
        };
        let value = elements.get(index)?;
        (!matches!(value, Value::Tdz) && !self.is_mapped(id)).then_some(value)
    }

    /// [`Heap::element`], to be written.
    #[inline]
    #[cfg(jit)]
    pub(crate) fn element_mut(&mut self, id: ObjId, index: usize) -> Option<&mut Value> {
        if self.has_flag(id, flag::SEALED | flag::MAPPED) {
            return None;
        }
        let value = self.array_mut(id)?.get_mut(index)?;
        (!matches!(value, Value::Tdz)).then_some(value)
    }

    /// The entry of a list a host keeps its objects in, by number.
    pub fn listed(&self, list: ObjId, index: usize) -> Option<&Value> {
        match self.get(list) {
            Some(Object::Array(entries)) => entries.get(index),
            _ => None,
        }
    }

    /// Writes an entry of such a list, which grows to hold it.
    pub fn list_at(&mut self, list: ObjId, index: usize, value: Value) {
        if let Some(entries) = self.array_mut(list) {
            if index >= entries.len() {
                entries.resize_with(index + 1, || Value::Undefined);
            }
            entries[index] = value;
        }
    }

    /// Turns the proxy `id` into the page's `document.all`.
    pub fn undefined_like(&mut self, id: ObjId) -> Value {
        if let Some(&Object::Proxy {
            target,
            handler,
            depth,
        }) = self.get(id)
        {
            self.objects[ALL as usize] = Some(Object::Proxy {
                target,
                handler,
                depth,
            });
        }
        Value::Object(ALL)
    }

    /// The primitive a `new String`/`new Number`/`new Boolean` wraps.
    pub fn primitive_of(&self, id: ObjId) -> Option<Value> {
        match self.get(id) {
            Some(Object::Plain(plain)) => plain.get("$prim").map(|p| p.1.clone()),
            _ => None,
        }
    }

    /// Whether `id` was made by `Error` or a class derived from it.
    pub fn is_error(&self, id: ObjId) -> bool {
        matches!(self.get(id), Some(Object::Plain(plain)) if plain.get("$error").is_some())
    }

    /// `name: message` of an error.
    pub fn error_text(&self, id: ObjId) -> String {
        let part = |key| match self.get_property(id, key) {
            Value::Undefined => String::new(),
            value => value.to_js_string(self),
        };
        let (name, message) = (part("name"), part("message"));
        match (name.is_empty(), message.is_empty()) {
            (_, true) => name,
            (true, false) => message,
            (false, false) => alloc::format!("{name}: {message}"),
        }
    }

    /// The raw elements of an array, holes included, for the standard library.
    pub fn array_mut(&mut self, id: ObjId) -> Option<&mut Vec<Value>> {
        match self.get_mut(id) {
            Some(Object::Array(elements)) => Some(elements),
            _ => None,
        }
    }

    pub fn alloc(&mut self, object: Object) -> ObjId {
        if !cfg!(feature = "gc-stress")
            && let Some(id) = self.free.pop()
        {
            self.flags[id as usize] = 0;
            self.objects[id as usize] = Some(object);
            return id;
        }
        self.flags.push(0);
        self.objects.push(Some(object));
        (self.objects.len() - 1) as ObjId
    }

    #[inline(always)]
    fn has_flag(&self, id: ObjId, flag: u8) -> bool {
        self.flags.get(id as usize).is_some_and(|f| f & flag != 0)
    }

    /// Whether the object takes no new properties.
    #[inline(always)]
    pub(crate) fn is_sealed(&self, id: ObjId) -> bool {
        self.has_flag(id, flag::SEALED)
    }

    pub(crate) fn seal(&mut self, id: ObjId) {
        if let Some(flags) = self.flags.get_mut(id as usize) {
            *flags |= flag::SEALED;
        }
    }

    /// The named properties of an object that is not plain, none yet if it had
    /// none.
    fn make_extras(&mut self, id: ObjId) -> &mut PlainObject {
        let at = id as usize;
        self.flags[at] |= flag::NAMED;
        if at >= self.extras.0.len() {
            self.extras.0.resize_with(at + 1, || None);
        }
        self.extras.0[at].get_or_insert_default()
    }

    /// Objects still alive, i.e. slots that are not holes.
    pub fn live_len(&self) -> usize {
        self.objects.len() - self.free.len()
    }

    /// Mark and sweep. `roots` are the values the host still needs; everything
    /// reachable from them survives, the rest is freed and its slot reused.
    pub fn collect(&mut self, roots: &[Value]) -> usize {
        self.collect_from(roots, Vec::new())
    }

    /// [`Heap::collect`], with the environments of running frames as roots too.
    pub(crate) fn collect_from(&mut self, roots: &[Value], envs: Vec<Rc<ScopeEnv>>) -> usize {
        self.collections = self.collections.wrapping_add(1).max(1);
        let mut marker = Marker {
            flags: &mut self.flags,
            work: Vec::new(),
            envs: Vec::new(),
            round: self.collections,
        };
        (0..=ALL).for_each(|id| marker.reach(id));
        roots.iter().for_each(|value| marker.value(value));
        envs.iter().for_each(|env| marker.env(env));
        let mut weak: Vec<ObjId> = Vec::new();
        // The values waiting for a weak key, and how many collections of
        // `weak` have been read into it.
        let mut waiting: BTreeMap<ObjId, Vec<ObjId>> = BTreeMap::new();
        let mut read = 0;
        loop {
            while let Some(id) = marker.work.pop() {
                if !waiting.is_empty() {
                    let held = waiting.remove(&id).into_iter().flatten();
                    held.for_each(|id| marker.reach(id));
                }
                let index = id as usize;
                if marker.flags[index] & flag::NAMED != 0
                    && let Some(fields) = self.extras.get(id)
                {
                    marker.fields(fields, &self.symbols);
                }
                if marker.flags[index] & flag::MAPPED != 0
                    && let Some((env, _)) = self.mapped_args.get(&id)
                {
                    marker.env(env);
                }
                match &self.objects[index] {
                    Some(Object::Plain(fields)) => marker.fields(fields, &self.symbols),
                    Some(Object::Array(elements)) => marker.values(elements),
                    Some(Object::Function {
                        env, home, props, ..
                    }) => {
                        env.iter().for_each(|env| marker.env(env));
                        marker.link(*home);
                        marker.fields(props, &self.symbols);
                    }
                    Some(Object::Native { props, .. }) => marker.fields(props, &self.symbols),
                    Some(Object::Collection {
                        kind: Proto::WeakMap | Proto::WeakSet,
                        ..
                    }) => weak.push(id),
                    Some(Object::Collection { entries, .. }) => {
                        for (key, value) in entries.iter() {
                            marker.value(key);
                            marker.value(value);
                        }
                    }
                    Some(Object::Buffer { proto, .. }) => marker.reach(*proto),
                    Some(Object::RegExp { last_index, .. }) => marker.value(last_index),
                    Some(Object::Proxy {
                        target, handler, ..
                    }) => {
                        marker.reach(*target);
                        handler.iter().for_each(|id| marker.reach(*id));
                    }
                    Some(Object::Typed(view)) => {
                        marker.reach(view.buffer);
                        marker.reach(view.proto);
                    }
                    Some(Object::Iterator(state)) => match state {
                        IterState::Array(id, ..)
                        | IterState::Entries(id, ..)
                        | IterState::Generator(id) => marker.reach(*id),
                        IterState::Items(items) => marker.values(items.as_slice()),
                        IterState::Object(parts) => {
                            marker.value(&parts.0);
                            marker.value(&parts.1);
                        }
                        IterState::Done => {}
                    },
                    Some(Object::Coroutine { state, proto }) => {
                        marker.reach(*proto);
                        let mut envs = Vec::new();
                        state.trace(&mut |value| marker.value(value), &mut envs);
                        envs.iter().for_each(|env| marker.env(env));
                    }
                    Some(Object::Date { .. } | Object::Symbol { .. }) | None => {}
                }
            }
            if let Some(env) = marker.envs.pop() {
                // A recycled frame a closure kept has the room of a bigger one.
                if let Ok(mut values) = env.values.try_borrow_mut()
                    && values.capacity() > values.len()
                {
                    values.shrink_to_fit();
                }
                marker.values(&env.values.borrow());
                env.home.get().iter().for_each(|id| marker.reach(*id));
                env.parent.iter().for_each(|env| marker.env(env));
                continue;
            }
            // The value of a weak key lives as long as the key does. Each
            // entry is read once, however long their chain.
            for id in &weak[read..] {
                if let Some(Some(Object::Collection { entries, .. })) =
                    self.objects.get(*id as usize)
                {
                    for (key, value) in entries.iter() {
                        if let (Value::Object(key), Value::Object(value)) = (key, value) {
                            if marker.flags[*key as usize] & flag::MARKED != 0 {
                                marker.reach(*value);
                            } else {
                                waiting.entry(*key).or_default().push(*value);
                            }
                        }
                    }
                }
            }
            read = weak.len();
            if marker.work.is_empty() {
                break;
            }
        }
        let marked = |flags: &[u8], id: ObjId| flags[id as usize] & flag::MARKED != 0;
        for id in weak {
            if let Some(Some(Object::Collection { entries, .. })) =
                self.objects.get_mut(id as usize)
            {
                let flags = &self.flags;
                let dead = |key: &Value| matches!(key, Value::Object(key) if !marked(flags, *key));
                entries.drop_keys(dead);
            }
        }

        // A freed id is given to another object.
        let flags = &self.flags;
        self.handles.retain(|id, _| marked(flags, *id));
        self.symbols.retain(|_, id| marked(flags, *id));
        self.mapped_args.retain(|id, _| marked(flags, *id));
        self.internals.retain(|id, _| marked(flags, *id));

        let mut collected = 0;
        // Backwards, so that the lowest ids are given out first.
        self.free.clear();
        for (index, slot) in self.objects.iter_mut().enumerate().rev() {
            let flags = &mut self.flags[index];
            if *flags & flag::MARKED != 0 {
                *flags &= !flag::MARKED;
                continue;
            }
            if slot.is_some() {
                *slot = None;
                if *flags & flag::NAMED != 0 {
                    self.extras.0[index] = None;
                }
                collected += 1;
            }
            // Under stress `alloc` leaves it empty, so `get` can tell.
            self.free.push(index as ObjId);
        }
        self.shapes.prune();
        collected
    }

    /// [`Heap::get`] for an id that may be stale on purpose.
    pub(crate) fn peek(&self, id: ObjId) -> Option<&Object> {
        self.objects.get(id as usize)?.as_ref()
    }

    pub fn get(&self, id: ObjId) -> Option<&Object> {
        #[cfg(feature = "gc-stress")]
        assert!(
            !matches!(self.objects.get(id as usize), Some(None)),
            "object {id} was freed while in use"
        );
        self.objects.get(id as usize).and_then(|slot| slot.as_ref())
    }

    pub fn get_mut(&mut self, id: ObjId) -> Option<&mut Object> {
        self.objects
            .get_mut(id as usize)
            .and_then(|slot| slot.as_mut())
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    pub fn alloc_plain(&mut self) -> ObjId {
        self.alloc(Object::Plain(PlainObject::new(Proto::Object.id().into())))
    }

    /// An object with this prototype and no properties yet.
    pub(crate) fn alloc_with(&mut self, prototype: ObjId) -> ObjId {
        self.alloc(Object::Plain(PlainObject::new(prototype.into())))
    }

    pub fn alloc_array(&mut self, elements: Vec<Value>) -> ObjId {
        self.alloc(Object::Array(elements))
    }

    pub fn alloc_native(&mut self, name: &str, function: crate::vm::NativeFn) -> ObjId {
        self.alloc(Object::Native {
            name: Text::from(name),
            function,
            props: Fields::default(),
        })
    }

    // ----------------------------------------------------------------- cache

    fn plain(&self, id: ObjId) -> Option<&PlainObject> {
        match self.get(id)? {
            Object::Plain(fields) => Some(fields),
            _ => None,
        }
    }

    /// The names of a plain object or a function, which a site can remember.
    #[inline]
    fn open(&self, id: ObjId) -> Option<&PlainObject> {
        match self.get(id)? {
            Object::Plain(fields) => Some(fields),
            Object::Function { props, .. } | Object::Native { props, .. } => Some(props),
            _ => None,
        }
    }

    /// Whether `object` inherits from `Function.prototype` without saying so.
    #[inline]
    fn is_mere_function(id: ObjId, object: &Object) -> bool {
        match object {
            Object::Function { proto, .. } => !proto.is_generator,
            Object::Native { .. } => id != Proto::Function.id(),
            _ => false,
        }
    }

    /// The value `hit` leads to from `receiver`, if nothing changed shape. Of a
    /// `mere` function the prototype may go without saying.
    #[inline]
    fn follow<'a>(
        &'a self,
        receiver: &'a PlainObject,
        mut mere: bool,
        hit: &Hit,
    ) -> Option<&'a Value> {
        if receiver.id() != hit.shape {
            return None;
        }
        let mut owner = receiver;
        for &Hop { id, shape } in &hit.hops[..hit.depth as usize] {
            if owner.prototype != Link(id)
                && !(mere && owner.prototype == Link::NONE && id == Proto::Function.id())
            {
                return None;
            }
            mere = false;
            owner = self.open(id)?;
            if owner.id() != shape {
                return None;
            }
        }
        let value = owner.values.get(hit.slot as usize)?;
        (!matches!(value, Value::Tdz)).then_some(value)
    }

    /// Looks `key` of a plain object up, at most two prototypes away.
    fn learn(&self, id: ObjId, key: &Text) -> Option<(Hit, Value)> {
        let mut owner = self.plain(id)?;
        // A `new String` has properties its shape does not list.
        if beyond_shape(key) && owner.position("$prim").is_some() {
            return None;
        }
        let mut hit = Hit {
            shape: owner.id(),
            ..Hit::default()
        };
        loop {
            if let Some(slot) = owner.position(key) {
                hit.slot = slot as u32;
                hit.writable = hit.depth == 0 && owner.writable(slot);
                let value = &owner.values[slot];
                return (!matches!(value, Value::Tdz)).then(|| (hit, value.clone()));
            }
            let next = owner.prototype.get()?;
            let depth = hit.depth as usize;
            if depth == hit.hops.len() {
                return None;
            }
            owner = self.plain(next)?;
            hit.hops[depth] = Hop {
                id: next,
                shape: owner.id(),
            };
            hit.depth += 1;
        }
    }

    /// [`Heap::fast_get`] for a key written in the source.
    pub(crate) fn field(&mut self, id: ObjId, key: &Text, site: &Site) -> Option<Value> {
        let object = self.get(id)?;
        let mere = Heap::is_mere_function(id, object);
        let (id, fields) = match object {
            Object::Typed(view) => {
                if let Some(value) = self.typed_field(id, view, key) {
                    return Some(value);
                }
                (id, self.fields(id))
            }
            Object::Array(elements) if &**key == "length" => {
                return Some(Value::Number(elements.len() as f64));
            }
            Object::Array(_) if !self.has_extras(id) => {
                // With nothing but elements, its names are `Array.prototype`'s.
                let id = Proto::Array.id();
                (id, self.fields(id))
            }
            // These have no names of their own either.
            Object::Collection { kind, .. } if !self.has_extras(id) => {
                let id = kind.id();
                (id, self.fields(id))
            }
            Object::Date { .. } if !self.has_extras(id) => {
                let id = Proto::Date.id();
                (id, self.fields(id))
            }
            _ => (id, self.fields(id)),
        };
        let last = site.hit.get();
        if let Some(fields) = fields
            && let Some(value) = self
                .follow(fields, mere, &last)
                .or_else(|| self.follow(fields, mere, &site.other.get()?.get()))
        {
            return Some(value.clone());
        }
        let found = self.lookup(id, key, Some(&site.hit))?;
        if site.hit.get() != last {
            // A site that never learnt anything has no first shape to keep.
            if last != Hit::default() {
                site.other.get_or_init(Default::default).set(last);
            }
        }
        match found {
            Slot::Data(value) => Some(value),
            // A getter is for the caller to run.
            Slot::Accessor(_) => None,
        }
    }

    /// The shape of `id`'s named properties; `None` for a proxy, which answers
    /// for itself.
    fn layout(&self, id: ObjId) -> Option<u32> {
        Some(match self.get(id)? {
            Object::Plain(fields) => fields.id(),
            Object::Function { props, .. } | Object::Native { props, .. } => props.id(),
            Object::Proxy { .. } => return None,
            _ => self.extras.get(id).map_or(0, |fields| fields.id()),
        })
    }

    /// What `entry` says of `id`, if it still holds.
    fn recall(&self, entry: &Cached, id: ObjId, shape: u32, key: &Text) -> Option<Slot> {
        if entry.shape != shape {
            return None;
        }
        let mut at = id;
        for &Hop { id: next, shape } in &entry.hops[..usize::from(entry.depth)] {
            if self.prototype(at) != Some(next) || self.layout(next) != Some(shape) {
                return None;
            }
            at = next;
        }
        if matches!(entry.found, Found::Absent) {
            let ends = self.prototype(at).is_none();
            return ends.then_some(Slot::Data(Value::Undefined));
        }
        let fields = self.fields(at)?;
        let value = fields.values.get(entry.slot as usize)?;
        match (entry.found, value) {
            (Found::Data, Value::Tdz) => None,
            (Found::Data, value) => Some(Slot::Data(value.clone())),
            (Found::Accessor, Value::Tdz) => Some(Slot::Accessor(fields.getter(key))),
            _ => None,
        }
    }

    /// Walks the chain for `key`, noting what [`Heap::recall`] has to check.
    fn walk(&self, id: ObjId, shape: u32, key: &Text) -> Option<Cached> {
        let mut entry = Cached {
            shape,
            found: Found::Absent,
            ..Cached::default()
        };
        let mut at = id;
        loop {
            if let Some(fields) = self.fields(at)
                && let Some(slot) = fields.position(key)
            {
                entry.slot = slot as u32;
                entry.found = match fields.values[slot] {
                    Value::Tdz => Found::Accessor,
                    _ => Found::Data,
                };
                return Some(entry);
            }
            let Some(next) = self.prototype(at) else {
                return Some(entry);
            };
            let depth = usize::from(entry.depth);
            if depth == MAX_HOPS {
                return None;
            }
            entry.hops[depth] = Hop {
                id: next,
                shape: self.layout(next)?,
            };
            entry.depth += 1;
            at = next;
        }
    }

    /// `[[Get]]` of a name up to where a getter would run, through the cache
    /// shared by all sites; `None` leaves the read to the long way. A `site`
    /// learns what it can check by itself.
    fn lookup(&mut self, id: ObjId, key: &Text, site: Option<&Cell<Hit>>) -> Option<Slot> {
        if exotic(key) {
            let (hit, value) = self.learn(id, key)?;
            if let Some(site) = site {
                site.set(hit);
            }
            return Some(Slot::Data(value));
        }
        let shape = self.layout(id)?;
        let place = cache_place(self.mixed(id, shape), key);
        let entry = &self.cache[place];
        let known = entry.key.as_ref().is_some_and(|k| k == key);
        let (found, taught) = match known.then(|| self.recall(entry, id, shape, key)) {
            Some(Some(found)) => (found, self.teachable(id, entry)),
            _ => {
                let mut entry = self.walk(id, shape, key)?;
                entry.key = Some(key.clone());
                let found = self.recall(&entry, id, shape, key)?;
                let taught = self.teachable(id, &entry);
                self.cache[place] = entry;
                (found, taught)
            }
        };
        if let (Some(site), Some(hit)) = (site, taught) {
            site.set(hit);
        }
        Some(found)
    }

    /// The setter an assignment to `key` would call.
    pub(crate) fn fast_setter(&mut self, id: ObjId, key: &Text) -> Option<Value> {
        if exotic(key) || !matches!(self.lookup(id, key, None)?, Slot::Accessor(_)) {
            return None;
        }
        // The entry `lookup` just used or made.
        let mixed = self.mixed(id, self.layout(id)?);
        let entry = &self.cache[cache_place(mixed, key)];
        let owner = match usize::from(entry.depth) {
            0 => id,
            depth => entry.hops[depth - 1].id,
        };
        self.fields(owner)?.setter(key)
    }

    /// Objects with no properties of their own differ only by prototype.
    fn mixed(&self, id: ObjId, shape: u32) -> u32 {
        match shape {
            0 => self.prototype(id).unwrap_or(0).wrapping_mul(0x8000_0001),
            shape => shape,
        }
    }

    /// `entry` as a site keeps it: data of a plain object or a function, two
    /// prototypes away at most, every one of them such too.
    fn teachable(&self, id: ObjId, entry: &Cached) -> Option<Hit> {
        let mut hit = Hit {
            shape: entry.shape,
            slot: entry.slot,
            depth: u32::from(entry.depth),
            ..Hit::default()
        };
        let depth = usize::from(entry.depth);
        if !matches!(entry.found, Found::Data) || depth > hit.hops.len() {
            return None;
        }
        let mut fields = self.open(id)?;
        let mut mere = Heap::is_mere_function(id, self.get(id)?);
        hit.writable = depth == 0 && fields.writable(hit.slot as usize);
        for (place, hop) in hit.hops.iter_mut().zip(&entry.hops[..depth]) {
            if !mere && fields.prototype != Link(hop.id) {
                return None;
            }
            mere = false;
            fields = self.open(hop.id)?;
            *place = *hop;
        }
        Some(hit)
    }

    /// `length`, `byteLength` or `byteOffset` of a typed array, read without
    /// calling anything while the getter it inherits is the built-in one.
    fn typed_field(&self, id: ObjId, view: &crate::typed::Typed, key: &str) -> Option<Value> {
        let at = match key {
            "length" => 0,
            "byteLength" => 1,
            "byteOffset" => 2,
            _ => return None,
        };
        if view.kind == crate::typed::Kind::View || self.has_extras(id) {
            return None;
        }
        let concrete = self.plain(view.proto)?;
        let shared = self.plain(concrete.prototype.get()?)?;
        let original = Some(Value::Object(self.typed_getters[at]));
        if concrete.position(key).is_some() || shared.getter(key) != original {
            return None;
        }
        Some(Value::Number(view.measure()[at] as f64))
    }

    /// Writes slot `hit.slot` of a plain object, if it is writable data.
    #[inline]
    fn write_slot(&mut self, id: ObjId, hit: &Hit, value: &Value) -> bool {
        let Some(Some(Object::Plain(fields))) = self.objects.get_mut(id as usize) else {
            return false;
        };
        let Some(shape) = &fields.shape else {
            return false;
        };
        let slot = hit.slot as usize;
        if shape.id != hit.shape
            || hit.depth != 0
            || !shape.keys.get(slot).is_some_and(|k| k.1.writable)
        {
            return false;
        }
        match fields.values.get_mut(slot) {
            Some(Value::Tdz) | None => false,
            Some(held) => {
                *held = value.clone();
                true
            }
        }
    }

    /// Repeats the addition `site` made last, if every shape is the same.
    fn add_again(&mut self, id: ObjId, site: &Site, value: &Value) -> bool {
        let added = site.added.borrow();
        let Some(added) = added.as_deref() else {
            return false;
        };
        let Some(fields) = self.plain(id) else {
            return false;
        };
        if fields.id() != added.from {
            return false;
        }
        let mut next = fields.prototype.get();
        for &(proto, shape) in &added.protos[..usize::from(added.depth)] {
            let Some(fields) = (next == Some(proto)).then(|| self.plain(proto)).flatten() else {
                return false;
            };
            if fields.id() != shape {
                return false;
            }
            next = fields.prototype.get();
        }
        if next.is_some() || self.is_sealed(id) {
            return false;
        }
        let Some(Some(Object::Plain(fields))) = self.objects.get_mut(id as usize) else {
            return false;
        };
        fields.take_shape(added.to.clone());
        fields.values.push(value.clone());
        true
    }

    /// [`Heap::fast_add`], remembered when the shapes are shared ones.
    fn add_at(&mut self, id: ObjId, key: &Text, site: &Site, value: &Value) -> bool {
        let Some(fields) = self.plain(id) else {
            return false;
        };
        let from = fields.id();
        let mut next = fields.prototype.get();
        let mut protos = [(0, 0); MAX_HOPS];
        let mut depth = 0;
        while let Some(proto) = next
            && depth < protos.len()
            && let Some(fields) = self.plain(proto)
        {
            protos[depth] = (proto, fields.id());
            depth += 1;
            next = fields.prototype.get();
        }
        if !self.fast_add(id, key, value) {
            return false;
        }
        if next.is_none()
            && let Some(to) = self.plain(id).and_then(|f| f.shape.clone())
            && to.shared
        {
            *site.added.borrow_mut() = Some(Box::new(Added {
                from,
                protos,
                depth: depth as u8,
                to,
            }));
        }
        true
    }

    /// Writes an own data property of a plain object, or adds it; false leaves
    /// the write to `[[Set]]`.
    pub(crate) fn set_field(&mut self, id: ObjId, key: &Text, site: &Site, value: &Value) -> bool {
        if self.write_slot(id, &site.hit.get(), value) || self.add_again(id, site, value) {
            return true;
        }
        match self.learn(id, key) {
            Some((hit, _)) if hit.depth == 0 => {
                site.hit.set(hit);
                self.write_slot(id, &hit, value)
            }
            _ => self.add_at(id, key, site, value),
        }
    }

    /// Reads a global an instruction has found before.
    #[inline]
    pub(crate) fn cached_global(&self, id: ObjId, site: &Cell<Hit>, stamp: u32) -> Option<&Value> {
        let hit = site.get();
        if hit.stamp != stamp {
            return None;
        }
        self.follow(self.plain(id)?, false, &hit)
    }

    /// Writes a global an instruction has found before.
    #[inline]
    pub(crate) fn write_global(
        &mut self,
        id: ObjId,
        site: &Cell<Hit>,
        stamp: u32,
        value: &Value,
    ) -> bool {
        let hit = site.get();
        hit.stamp == stamp && self.write_slot(id, &hit, value)
    }

    /// Whether a cached global slot can be safely promoted for writable JIT access.
    #[inline]
    #[cfg(jit)]
    pub(crate) fn global_slot_writable(&self, id: ObjId, site: &Cell<Hit>, stamp: u32) -> bool {
        let hit = site.get();
        if hit.stamp != stamp || hit.depth != 0 {
            return false;
        }
        let Some(fields) = self.plain(id) else {
            return false;
        };
        let Some(shape) = &fields.shape else {
            return false;
        };
        let slot = hit.slot as usize;
        shape.id == hit.shape
            && shape.keys.get(slot).is_some_and(|k| k.1.writable)
            && !matches!(fields.values.get(slot), Some(Value::Tdz) | None)
    }

    /// Remembers an own property of the global object, for a name that no
    /// `let` or `const` hides.
    pub(crate) fn learn_global(&self, id: ObjId, key: &Text, site: &Cell<Hit>, stamp: u32) {
        if let Some((mut hit, _)) = self.learn(id, key)
            && hit.depth == 0
        {
            hit.stamp = stamp;
            site.set(hit);
        }
    }

    /// Reads a named property the common way, up to where a getter would run;
    /// `None` leaves the read to `[[Get]]`.
    pub(crate) fn fast_get(&mut self, id: ObjId, key: &Text) -> Option<Slot> {
        let id = match self.get(id)? {
            // With nothing but elements, its names are those of `Array.prototype`.
            Object::Array(elements) if !self.has_extras(id) => {
                if &**key == "length" {
                    return Some(Slot::Data(Value::Number(elements.len() as f64)));
                }
                if beyond_shape(key) {
                    return None;
                }
                Proto::Array.id()
            }
            Object::Typed(view) => {
                if let Some(value) = self.typed_field(id, view, key) {
                    return Some(Slot::Data(value));
                }
                id
            }
            _ => id,
        };
        self.lookup(id, key, None)
    }

    /// [`Heap::set_field`] for a computed key: no cache of its own.
    pub(crate) fn fast_set(&mut self, id: ObjId, key: &Text, value: &Value) -> bool {
        match self.learn(id, key) {
            Some((hit, _)) if hit.depth == 0 => self.write_slot(id, &hit, value),
            _ => self.fast_add(id, key, value),
        }
    }

    /// Adds a data property to a plain object when nothing up its chain has a
    /// say; false leaves the write to `[[Set]]`.
    pub(crate) fn fast_add(&mut self, id: ObjId, key: &Text, value: &Value) -> bool {
        let mut next = Some(id);
        for _ in 0..16 {
            let Some(id) = next else { break };
            let Some(fields) = self.plain(id) else {
                return false;
            };
            if fields.position(key).is_some()
                || (beyond_shape(key) && fields.position("$prim").is_some())
            {
                return false;
            }
            next = fields.prototype.get();
        }
        if next.is_some() || self.is_sealed(id) {
            return false;
        }
        let Some(Some(Object::Plain(fields))) = self.objects.get_mut(id as usize) else {
            return false;
        };
        fields.put(key, value.clone(), Attr::data(), &self.shapes);
        true
    }

    // --------------------------------------------------------- own properties

    /// The named properties, whatever the kind of object.
    /// Writes an own, writable data property; false when `[[Set]]` has to
    /// do more than that.
    pub(crate) fn overwrite(&mut self, id: ObjId, key: &str, value: &Value) -> bool {
        let Some((slot, attr)) = self.fields_mut(id).and_then(|f| f.get_mut(key)) else {
            return false;
        };
        let plain = attr.writable && !matches!(slot, Value::Tdz);
        if plain {
            *slot = value.clone();
            if let Some(index) = array_index(key) {
                self.mapped_set(id, index, value.clone());
            }
        }
        plain
    }

    fn fields(&self, id: ObjId) -> Option<&PlainObject> {
        match self.get(id)? {
            Object::Plain(fields) => Some(fields),
            Object::Function { props, .. } | Object::Native { props, .. } => Some(props),
            _ => self.extras.get(id),
        }
    }

    fn fields_mut(&mut self, id: ObjId) -> Option<&mut PlainObject> {
        // A proxy keeps in the extras only the private members defined on it.
        if !matches!(
            self.objects.get(id as usize)?.as_ref()?,
            Object::Plain(_)
                | Object::Function { .. }
                | Object::Native { .. }
                | Object::Symbol { .. }
        ) {
            return Some(self.make_extras(id));
        }
        match self.objects.get_mut(id as usize)?.as_mut()? {
            Object::Plain(fields) => Some(fields),
            Object::Function { props, .. } | Object::Native { props, .. } => Some(props.make()),
            _ => None,
        }
    }

    /// Properties an object has by being what it is: `length`, elements….
    fn built_in(&self, id: ObjId, key: &str) -> Option<(Value, Attr)> {
        const FIXED: Attr = Attr {
            writable: false,
            enumerable: false,
            configurable: false,
        };
        const LENGTH: Attr = Attr {
            writable: true,
            ..FIXED
        };
        const NAME: Attr = Attr {
            configurable: true,
            ..FIXED
        };
        let count = |count: usize| Value::Number(count as f64);
        Some(match self.get(id)? {
            Object::Array(elements) => match array_index(key) {
                Some(index) => match elements.get(index)? {
                    Value::Tdz => return None,
                    value => (value.clone(), Attr::data()),
                },
                None if key == "length" => {
                    let writable = self
                        .extras
                        .get(id)
                        .is_none_or(|fields| fields.get("$fixed").is_none());
                    (count(elements.len()), Attr { writable, ..LENGTH })
                }
                None => return None,
            },
            Object::Plain(fields) => {
                // Only `new String('…')` has any.
                let index = array_index(key);
                if index.is_none() && key != "length" {
                    return None;
                }
                let Some((_, Value::Str(text), _)) = fields.get("$prim") else {
                    return None;
                };
                match index {
                    Some(index) => {
                        let found = crate::units::units(text).nth(index)?;
                        (Value::str(found.encode_utf8(&mut [0; 4])), Attr::frozen())
                    }
                    None => (count(crate::units::count(text)), FIXED),
                }
            }
            Object::Buffer { data, .. } if key == "byteLength" => {
                (count(data.borrow().len()), FIXED)
            }
            // `length` and the like are getters of the prototypes.
            Object::Typed(view) if view.kind != crate::typed::Kind::View => {
                (view.get(array_index(key)?)?, Attr::data())
            }
            Object::Function { .. } | Object::Native { .. }
                if Self::gone(key)
                    .is_some_and(|mark| self.fields(id).is_some_and(|f| f.get(mark).is_some())) =>
            {
                return None;
            }
            Object::Function { proto, .. } => match key {
                "length" => (count(proto.length as usize), NAME),
                "name" => (Value::str(proto.chunk.name.as_deref().unwrap_or("")), NAME),
                _ => return None,
            },
            // shortcut: natives are told apart by name only; set `$length` where
            // two of the same name differ.
            Object::Native { name, props, .. } => match key {
                "length" => {
                    let bound = props.get("$length").map(|(_, value, _)| value.clone());
                    (bound.unwrap_or_else(|| count(native_length(name))), NAME)
                }
                "name" => (Value::str(name), NAME),
                _ => return None,
            },
            Object::Symbol { description, .. } if key == "description" => (
                description.as_deref().map_or(Value::Undefined, Value::str),
                FIXED,
            ),
            Object::RegExp {
                last_index, fixed, ..
            } => match key {
                "lastIndex" => (last_index.clone(), if *fixed { FIXED } else { LENGTH }),
                _ => return None,
            },
            _ => return None,
        })
    }

    /// The mark `delete` leaves on a function's built-in `name` or `length`.
    fn gone(key: &str) -> Option<&'static str> {
        match key {
            "name" => Some("$!name"),
            "length" => Some("$!length"),
            _ => None,
        }
    }

    pub(crate) fn own(&self, id: ObjId, key: &str) -> Option<Slot> {
        if let Some(index) = array_index(key)
            && let Some(val) = self.mapped_get(id, index)
        {
            return Some(Slot::Data(val));
        }
        if let Some(fields) = self.fields(id)
            && let Some((_, value, _)) = fields.get(key)
        {
            return Some(match value {
                Value::Tdz => Slot::Accessor(fields.getter(key)),
                value => Slot::Data(value.clone()),
            });
        }
        self.built_in(id, key).map(|(value, _)| Slot::Data(value))
    }

    pub fn prototype(&self, id: ObjId) -> Option<ObjId> {
        let own = self.fields(id).and_then(|fields| fields.prototype.get());
        own.or_else(|| match self.get(id)? {
            Object::Plain(_) | Object::Proxy { .. } => None,
            Object::Array(_) => Some(Proto::Array.id()),
            Object::Function { proto, .. } if proto.is_generator => Some(if proto.is_async {
                Proto::AsyncGeneratorFunction.id()
            } else {
                Proto::GeneratorFunction.id()
            }),
            Object::Native { .. } if id == Proto::Function.id() => None,
            Object::Function { .. } | Object::Native { .. } => Some(Proto::Function.id()),
            Object::Date { .. } => Some(Proto::Date.id()),
            Object::RegExp { .. } => Some(Proto::RegExp.id()),
            Object::Symbol { .. } => Some(Proto::Symbol.id()),
            Object::Buffer { proto, .. } => Some(*proto),
            Object::Typed(view) => Some(view.proto),
            Object::Iterator(_) => Some(Proto::ListIterator.id()),
            Object::Collection { kind, .. } => Some(kind.id()),
            Object::Coroutine { proto, .. } => Some(*proto),
        })
    }

    // shortcut: only plain objects can lose their prototype.
    pub fn set_prototype(&mut self, id: ObjId, prototype: impl Into<Option<ObjId>>) {
        if let Some(fields) = self.fields_mut(id) {
            fields.prototype = prototype.into().into();
        }
    }

    /// `id` followed by its prototypes.
    // shortcut: a proxy used as a prototype ends the chain.
    pub fn chain(&self, id: ObjId) -> impl Iterator<Item = ObjId> + '_ {
        core::iter::successors(Some(id), |id| self.prototype(*id)).take(1000)
    }

    /// The property `key` and the object of the chain that has it.
    pub fn find(&self, id: ObjId, key: &str) -> Option<(ObjId, Slot)> {
        self.chain(id)
            .find_map(|owner| self.own(owner, key).map(|slot| (owner, slot)))
    }

    /// The value of a property; accessors need [`crate::vm::Engine::read`].
    pub fn get_property(&self, id: ObjId, key: &str) -> Value {
        match self.find(id, key) {
            Some((_, Slot::Data(value))) => value,
            _ => Value::Undefined,
        }
    }

    /// The properties of a plain object whose prototype is `Object.prototype`.
    pub(crate) fn literal(&self, id: ObjId) -> Option<impl Iterator<Item = (&Text, &Value, Attr)>> {
        match self.get(id)? {
            Object::Plain(fields) if fields.prototype == Link(Proto::Object.id()) => {
                Some(fields.iter())
            }
            _ => None,
        }
    }

    /// Whether an array has anything besides its elements, accessors included.
    pub(crate) fn has_extras(&self, id: ObjId) -> bool {
        self.has_flag(id, flag::NAMED)
    }

    /// Whether no prototype of `id` has an index property: a hole is then absent.
    pub(crate) fn bare_prototypes(&self, id: ObjId) -> bool {
        // Nearly always the same few, as they were the last time: no shape
        // says it is another one's.
        let mut shapes = [0; 4];
        let mut above = self.prototype(id);
        for shape in &mut shapes {
            let Some(owner) = above else { break };
            let empty = !matches!(self.get(owner), Some(Object::Array(e)) if !e.is_empty());
            match self.layout(owner) {
                Some(found) if found != 0 && empty => *shape = found,
                _ => return self.are_bare(id),
            }
            above = self.prototype(owner);
        }
        if above.is_some() {
            return self.are_bare(id);
        }
        if self.bare.get() != shapes {
            if !self.are_bare(id) {
                return false;
            }
            self.bare.set(shapes);
        }
        true
    }

    fn are_bare(&self, id: ObjId) -> bool {
        self.chain(id).skip(1).all(|owner| {
            let (elements, named) = match self.get(owner) {
                Some(Object::Array(elements)) => (elements.len(), self.extras.get(owner)),
                Some(Object::Plain(plain)) if self.primitive_of(owner).is_none() => {
                    (0, Some(plain))
                }
                _ => return false,
            };
            elements == 0
                && named.is_none_or(|object| {
                    object.iter().all(|(key, _, _)| array_index(key).is_none())
                })
        })
    }

    pub fn getter(&self, id: ObjId, key: &str) -> Option<Value> {
        self.fields(id)?.getter(key)
    }

    pub fn setter(&self, id: ObjId, key: &str) -> Option<Value> {
        self.fields(id)?.setter(key)
    }

    fn private_names(&self, id: ObjId) -> Vec<Text> {
        let Some(fields) = self.fields(id) else {
            return Vec::new();
        };
        fields
            .iter()
            .filter(|(name, ..)| name.starts_with("@@#"))
            .map(|(name, ..)| name.clone())
            .collect()
    }

    /// Gives `to` the private members of `from`; false if it has one already.
    pub(crate) fn copy_private(&mut self, from: ObjId, to: ObjId) -> bool {
        for key in self.private_names(from) {
            let (Some(slot), Some(attr)) = (self.own(from, &key), self.attributes(from, &key))
            else {
                continue;
            };
            // The same function again is this class a second time on one object;
            // another one is a subclass with a member of the same name.
            if let Some(there) = self.own(to, &key) {
                let same = match (&there, &slot) {
                    (Slot::Data(there), Slot::Data(new)) => there == new,
                    (Slot::Accessor(_), Slot::Accessor(_)) => {
                        self.getter(to, &key) == self.getter(from, &key)
                            && self.setter(to, &key) == self.setter(from, &key)
                    }
                    _ => false,
                };
                if same {
                    return false;
                }
                self.delete_property(to, &key);
            }
            match slot {
                Slot::Data(value) => self.define(to, &key, value, attr),
                Slot::Accessor(_) => {
                    let (getter, setter) = (self.getter(from, &key), self.setter(from, &key));
                    if let Some(getter) = getter {
                        self.define_accessor(to, &key, getter, true, attr);
                    }
                    if let Some(setter) = setter {
                        self.define_accessor(to, &key, setter, false, attr);
                    }
                }
            }
        }
        true
    }

    pub(crate) fn move_private(&mut self, from: ObjId, to: ObjId) {
        self.copy_private(from, to);
        for key in self.private_names(from) {
            self.delete_property(from, &key);
        }
    }

    /// Whether an own property is an accessor, even one without functions.
    pub fn is_accessor(&self, id: ObjId, key: &str) -> bool {
        matches!(self.own(id, key), Some(Slot::Accessor(_)))
    }

    /// Install a `get`/`set` accessor, replacing a value; `undefined` leaves it
    /// without that function.
    pub fn define_accessor(
        &mut self,
        id: ObjId,
        key: &str,
        function: Value,
        getter: bool,
        attr: Attr,
    ) {
        // An element that gets an accessor leaves a hole behind.
        if let Some(Object::Array(elements)) = self.get_mut(id)
            && let Some(index) = array_index(key).filter(|index| *index < MAX_ARRAY)
        {
            if index < elements.len() {
                elements[index] = Value::Tdz;
            } else {
                elements.resize(index + 1, Value::Tdz);
            }
        }
        let shapes = self.shapes.clone();
        let Some(fields) = self.fields_mut(id) else {
            return;
        };
        let key = &Text::from(key);
        fields.put(key, Value::Tdz, attr, &shapes);
        let accessor = fields.values.make_extra().make(key);
        let place = if getter {
            &mut accessor.getter
        } else {
            &mut accessor.setter
        };
        *place = Some(function).filter(|function| *function != Value::Undefined);
    }

    /// Creates or replaces an own property, whatever its attributes were.
    pub fn define(&mut self, id: ObjId, key: &str, value: Value, attr: Attr) {
        self.define_text(id, &Text::from(key), value, attr);
    }

    /// [`Heap::define`] for a key that is a text already.
    pub(crate) fn define_text(&mut self, id: ObjId, key: &Text, value: Value, attr: Attr) {
        if let Some(Some(Object::Plain(fields))) = self.objects.get_mut(id as usize) {
            fields.drop_accessor(key);
            fields.put(key, value, attr, &self.shapes);
            return;
        }
        let mut value = value;
        // An element with attributes of its own is kept by name, over a hole.
        if let Some(Object::Array(elements)) = self.get_mut(id)
            && let Some(index) = array_index(key).filter(|index| *index < MAX_ARRAY)
        {
            if attr == Attr::data() {
                if let Some(fields) = self.extras.get_mut(id) {
                    fields.remove(key);
                }
            } else {
                if index < elements.len() {
                    elements[index] = Value::Tdz;
                } else {
                    elements.resize(index + 1, Value::Tdz);
                }
                let shapes = self.shapes.clone();
                let fields = self.make_extras(id);
                fields.drop_accessor(key);
                fields.put(
                    key,
                    core::mem::replace(&mut value, Value::Undefined),
                    attr,
                    &shapes,
                );
                return;
            }
        }
        if *key == "lastIndex"
            && let Some(Object::RegExp { fixed, .. }) = self.get_mut(id)
        {
            *fixed = !attr.writable;
        }
        if self.assign_built_in(id, key, &value) {
            return;
        }
        let shapes = self.shapes.clone();
        if let Some(fields) = self.fields_mut(id) {
            fields.drop_accessor(key);
            fields.put(key, value, attr, &shapes);
        }
    }

    /// Adds a plain property to an array nobody else has seen yet.
    pub(crate) fn add_to_array(&mut self, id: ObjId, key: &Text, value: Value) {
        let shapes = self.shapes.clone();
        self.make_extras(id).put(key, value, Attr::data(), &shapes);
    }

    /// A property that never shows up in enumerations.
    pub fn set_hidden_property(&mut self, id: ObjId, key: &str, value: Value) {
        self.define(id, key, value, Attr::hidden());
    }

    /// Writes elements, `length` and `lastIndex`; false for anything else.
    fn assign_built_in(&mut self, id: ObjId, key: &str, value: &Value) -> bool {
        let number = match value {
            Value::Number(number) if *number > 0.0 => *number as usize,
            _ => 0,
        };
        if key == "length" && self.has_extras(id) && self.shorten(id, number) {
            return true;
        }
        // An element kept by name is written like any other property.
        if self
            .extras
            .get(id)
            .is_some_and(|fields| array_index(key).is_some() && fields.position(key).is_some())
        {
            return false;
        }
        match self.get_mut(id) {
            Some(Object::Array(elements)) => match array_index(key) {
                Some(index) if index < elements.len() => {
                    elements[index] = value.clone();
                    self.mapped_set(id, index, value.clone());
                }
                Some(index) if index < MAX_ARRAY => {
                    elements.resize(index, Value::Tdz);
                    elements.push(value.clone());
                }
                None if key == "length" => {
                    elements.resize(number.min(MAX_ARRAY), Value::Tdz);
                }
                _ => return false,
            },
            Some(Object::RegExp { last_index, .. }) if key == "lastIndex" => {
                *last_index = value.clone();
            }
            Some(Object::Typed(view)) if view.kind != crate::typed::Kind::View => {
                let Some(index) = array_index(key) else {
                    return false;
                };
                if let Some(Object::Typed(view)) = self.get(id) {
                    // shortcut: a value of the wrong type is dropped, not thrown.
                    let _ = view.set(index, value, self);
                }
            }
            _ => return false,
        }
        true
    }

    /// Sets the `length` of an array that keeps some elements by name: they go
    /// too, down to the last one that may not be deleted.
    fn shorten(&mut self, id: ObjId, length: usize) -> bool {
        if !matches!(self.get(id), Some(Object::Array(_))) {
            return false;
        }
        let mut length = length.min(MAX_ARRAY);
        let Some(fields) = self.extras.get(id) else {
            return false;
        };
        let mut gone: Vec<(usize, Text, bool)> = fields
            .iter()
            .filter_map(|(name, _, attr)| {
                let index = array_index(name)?;
                (index >= length).then(|| (index, name.clone(), attr.configurable))
            })
            .collect();
        gone.sort_unstable_by_key(|(index, ..)| core::cmp::Reverse(*index));
        for (index, name, configurable) in gone {
            if !configurable {
                length = index + 1;
                break;
            }
            if let Some(fields) = self.extras.get_mut(id) {
                fields.remove(&name);
            }
        }
        if let Some(Object::Array(elements)) = self.get_mut(id) {
            elements.resize(length, Value::Tdz);
        }
        true
    }

    /// Write `object[key] = value`, unless its attributes forbid it.
    pub fn set_property(&mut self, id: ObjId, key: &str, value: Value) {
        if self.is_sealed(id)
            && self
                .attributes(id, key)
                .is_none_or(|attr| !attr.writable || self.is_frozen_array(id))
        {
            return;
        }
        if self.assign_built_in(id, key, &value) {
            return;
        }
        let fixed = matches!(self.built_in(id, key), Some((_, attr)) if !attr.writable);
        let shapes = self.shapes.clone();
        if let Some(fields) = self.fields_mut(id) {
            match fields.get_mut(key) {
                Some((slot, attr)) => {
                    if attr.writable && !matches!(slot, Value::Tdz) {
                        *slot = value.clone();
                        if let Some(index) = array_index(key) {
                            self.mapped_set(id, index, value);
                        }
                    }
                }
                None if fixed => {}
                None => fields.put(&Text::from(key), value, Attr::data(), &shapes),
            }
        }
    }

    /// The `arguments` of a call: the storage of an array, but not one.
    pub(crate) fn alloc_arguments(&mut self, values: Vec<Value>) -> ObjId {
        let id = self.alloc_array(values);
        self.make_arguments(id);
        id
    }

    /// Turns a plain list into an arguments object, if it is not one yet.
    pub(crate) fn make_arguments(&mut self, id: ObjId) {
        if self.is_arguments(id) {
            return;
        }
        self.set_prototype(id, Proto::Object.id());
        self.set_hidden_property(id, "$arguments", Value::Bool(true));
        let iterate = self.get_property(Proto::Array.id(), "values");
        self.set_hidden_property(id, "@@iterator", iterate);
    }

    pub(crate) fn set_arguments_map(
        &mut self,
        id: ObjId,
        env: Rc<ScopeEnv>,
        slots: Vec<Option<u16>>,
    ) {
        if slots.iter().any(Option::is_some) {
            self.mapped_args.insert(id, (env, slots));
            self.flags[id as usize] |= flag::MAPPED;
        }
    }

    /// Whether elements of `id` may be parameters of a running function.
    #[inline(always)]
    pub(crate) fn is_mapped(&self, id: ObjId) -> bool {
        self.has_flag(id, flag::MAPPED)
    }

    pub(crate) fn mapped_get(&self, id: ObjId, index: usize) -> Option<Value> {
        if !self.is_mapped(id) {
            return None;
        }
        let (env, slots) = self.mapped_args.get(&id)?;
        let slot = (*slots.get(index)?)?;
        Some(env.get(slot))
    }

    pub(crate) fn mapped_set(&self, id: ObjId, index: usize, value: Value) -> bool {
        if !self.is_mapped(id) {
            return false;
        }
        let Some((env, slots)) = self.mapped_args.get(&id) else {
            return false;
        };
        let Some(Some(slot)) = slots.get(index) else {
            return false;
        };
        env.set(*slot, value);
        true
    }

    pub(crate) fn mapped_unmap(&mut self, id: ObjId, index: usize) {
        if let Some((_, slots)) = self.mapped_args.get_mut(&id)
            && let Some(slot) = slots.get_mut(index)
        {
            *slot = None;
        }
    }

    pub(crate) fn mapped_sync_and_unmap_all(&mut self, id: ObjId) {
        let Some((env, slots)) = self.mapped_args.remove(&id) else {
            return;
        };
        self.flags[id as usize] &= !flag::MAPPED;
        for (index, slot) in slots.into_iter().enumerate() {
            let Some(slot) = slot else { continue };
            let val = env.get(slot);
            let key = index.to_string();
            if let Some(fields) = self.extras.get_mut(id)
                && let Some((stored, _)) = fields.get_mut(&key)
                && !matches!(stored, Value::Tdz)
            {
                *stored = val;
            } else if let Some(Object::Array(elements)) = self.get_mut(id)
                && let Some(elem) = elements.get_mut(index)
                && !matches!(elem, Value::Tdz)
            {
                *elem = val;
            }
        }
    }

    pub(crate) fn mapped_sync_slot(&mut self, id: ObjId, key: &str, index: usize) {
        let Some(val) = self.mapped_get(id, index) else {
            return;
        };
        if let Some(fields) = self.extras.get_mut(id)
            && let Some((stored, _)) = fields.get_mut(key)
            && !matches!(stored, Value::Tdz)
        {
            *stored = val;
        } else if let Some(Object::Array(elements)) = self.get_mut(id)
            && let Some(elem) = elements.get_mut(index)
            && !matches!(elem, Value::Tdz)
        {
            *elem = val;
        }
    }

    pub(crate) fn is_arguments(&self, id: ObjId) -> bool {
        self.extras
            .get(id)
            .is_some_and(|fields| fields.get("$arguments").is_some())
    }

    pub(crate) fn is_array(&self, id: ObjId) -> bool {
        matches!(self.get(id), Some(Object::Array(_))) && !self.is_arguments(id)
    }

    /// `IsArray`: a proxy is what its target is (reactive lists are proxies).
    pub(crate) fn is_array_or_proxy(&self, mut id: ObjId) -> bool {
        while let Some(Object::Proxy { target, .. }) = self.get(id) {
            id = *target;
        }
        self.is_array(id)
    }

    /// `defineProperty(array, "length", { writable: false })`.
    // shortcut: the array also stops taking new named properties, as `sealed`
    // is what keeps the dense fast paths away from it.
    pub(crate) fn fix_length(&mut self, id: ObjId) {
        self.set_hidden_property(id, "$fixed", Value::Bool(true));
        self.seal(id);
    }

    /// Arrays freeze as a whole: their elements have no attributes.
    pub fn is_frozen_array(&self, id: ObjId) -> bool {
        self.is_sealed(id)
            && matches!(self.get(id), Some(Object::Array(_)))
            && self
                .fields(id)
                .is_some_and(|fields| fields.get("$frozen").is_some())
    }

    pub fn freeze_array(&mut self, id: ObjId) {
        self.set_hidden_property(id, "$frozen", Value::Bool(true));
        self.seal(id);
    }

    /// Whether an ordinary assignment would be kept.
    pub fn is_writable(&self, id: ObjId, key: &str) -> bool {
        !self.is_frozen_array(id)
            && match self.attributes(id, key) {
                Some(attr) => attr.writable,
                None => !self.is_sealed(id),
            }
    }

    /// Change the attributes of an existing own property.
    pub fn set_attributes(&mut self, id: ObjId, key: &str, attr: Attr) -> bool {
        // `lastIndex` is no stored property; its one changeable mark is kept
        // with the object.
        if key == "lastIndex"
            && let Some(Object::RegExp { fixed, .. }) = self.get_mut(id)
        {
            *fixed = !attr.writable;
            return true;
        }
        let Some(fields) = self.fields_mut(id) else {
            return false;
        };
        match fields.position(key) {
            Some(position) => {
                fields.set_attr(position, attr);
                true
            }
            None => false,
        }
    }

    /// Attributes of an own property, if it has one.
    pub fn attributes(&self, id: ObjId, key: &str) -> Option<Attr> {
        self.fields(id)
            .and_then(|fields| fields.get(key))
            .map(|(_, _, attr)| attr)
            .or_else(|| self.built_in(id, key).map(|(_, attr)| attr))
    }

    /// Removes an own property; false when it has to stay.
    pub fn delete_property(&mut self, id: ObjId, key: &str) -> bool {
        match self.attributes(id, key) {
            None => return true,
            Some(attr) if !attr.configurable || self.is_frozen_array(id) => return false,
            Some(_) => {}
        }
        // The elements of a typed array cannot be deleted.
        if let Some(Object::Typed(view)) = self.get(id)
            && array_index(key).is_some_and(|index| index < view.len)
        {
            return false;
        }
        if let Some(Object::Array(elements)) = self.get_mut(id)
            && let Some(index) = array_index(key)
            && let Some(slot) = elements.get_mut(index)
        {
            *slot = Value::Tdz;
            // An accessor at that index goes with it.
            if let Some(fields) = self.extras.get_mut(id) {
                fields.remove(key);
            }
            self.mapped_unmap(id, index);
        } else {
            let function = matches!(
                self.get(id),
                Some(Object::Function { .. } | Object::Native { .. })
            );
            if let Some(fields) = self.fields_mut(id) {
                fields.remove(key);
            }
            if let Some(mark) = Self::gone(key).filter(|_| function) {
                self.set_hidden_property(id, mark, Value::Bool(true));
            }
        }
        true
    }

    /// Own string keys in the language's order: indices first, then the rest
    /// as they were added.
    pub fn own_names(&self, id: ObjId, hidden: bool) -> Vec<Text> {
        let mut names: Vec<Text> = match self.get(id) {
            Some(Object::Array(elements)) => (0..elements.len())
                .filter(|i| elements[*i] != Value::Tdz)
                .map(index_text)
                .collect(),
            Some(Object::Typed(view)) if view.kind != crate::typed::Kind::View => {
                (0..view.len).map(index_text).collect()
            }
            Some(Object::Plain(_)) => match self.primitive_of(id) {
                Some(Value::Str(text)) => (0..crate::units::count(&text)).map(index_text).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        if hidden {
            let built_in: &[&str] = match self.get(id) {
                Some(Object::Function { .. } | Object::Native { .. }) => &["length", "name"],
                Some(Object::Array(_)) => &["length"],
                Some(Object::RegExp { .. }) => &["lastIndex"],
                _ => &[],
            };
            let present = built_in
                .iter()
                .filter(|name| self.built_in(id, name).is_some());
            names.extend(present.map(|name| Text::from(*name)));
        }
        let Some(fields) = self.fields(id) else {
            return names;
        };
        let listed = fields.iter().filter(|(name, _, attr)| {
            // Symbol keys (`@@…`) are listed apart, and the engine's own
            // notes (`$…`) not at all.
            !name.starts_with("@@") && (attr.enumerable || (hidden && !name.starts_with('$')))
        });
        let mut numbers = Vec::new();
        for (name, ..) in listed {
            match array_index(name) {
                Some(index) => numbers.push(index),
                None if hidden && names.iter().any(|known| known == name) => {}
                None => names.push(name.clone()),
            }
        }
        if !numbers.is_empty() {
            // Among the elements, when there are any, in order.
            let dense = names
                .iter()
                .take_while(|name| array_index(name).is_some())
                .count();
            numbers.extend(names.drain(..dense).filter_map(|name| array_index(&name)));
            numbers.sort_unstable();
            numbers.dedup();
            names.splice(0..0, numbers.iter().map(|index| index_text(*index)));
        }
        names
    }

    /// Own enumerable string keys.
    pub fn own_keys(&self, id: ObjId) -> Vec<Text> {
        self.own_names(id, false)
    }

    /// Own symbol keys, in their `@@…` form.
    pub fn own_symbols(&self, id: ObjId, hidden: bool) -> Vec<Text> {
        let Some(fields) = self.fields(id) else {
            return Vec::new();
        };
        fields
            .iter()
            .filter(|(name, _, attr)| name.starts_with("@@") && (hidden || attr.enumerable))
            .map(|(name, ..)| name.clone())
            .collect()
    }

    /// Elements of an array, for spread and iteration.
    pub fn array_elements(&self, id: ObjId) -> Option<Vec<Value>> {
        match self.get(id) {
            Some(Object::Array(elements)) => Some(elements.iter().map(Value::filled).collect()),
            Some(Object::Typed(view)) if view.kind != crate::typed::Kind::View => {
                Some(view.values())
            }
            _ => None,
        }
    }
}

/// The name of an element.
pub(crate) fn index_text(index: usize) -> Text {
    let mut digits = [0u8; 20];
    let (mut at, mut rest) = (digits.len(), index);
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    Text::from(core::str::from_utf8(&digits[at..]).unwrap_or(""))
}

/// `"12"` is an array index; `"1.2"`, `"-1"` and `"01"` are not.
pub fn array_index(key: &str) -> Option<usize> {
    let bytes = key.as_bytes();
    // Most keys are names, which the first byte tells.
    if !bytes.first()?.is_ascii_digit() || bytes.len() > 10 {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    let mut value = 0usize;
    for byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        // Ten digits may not fit a 32-bit `usize`.
        value = value
            .saturating_mul(10)
            .saturating_add(usize::from(byte - b'0'));
    }
    // `2**32 - 1` is a name like any other.
    (value < 0xffff_ffff).then_some(value)
}

impl Value {
    pub fn str(value: &str) -> Value {
        let text = crate::units::joined(value).unwrap_or_else(|| String::from(value));
        Value::Str(Text::from(text))
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Null | Value::Undefined)
    }

    pub fn truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null | Value::Tdz => false,
            Value::Bool(value) => *value,
            Value::Number(value) => *value != 0.0 && !value.is_nan(),
            Value::BigInt(value) => !value.is_zero(),
            Value::Str(value) => !value.is_empty(),
            Value::Object(id) => *id != ALL,
        }
    }

    /// `typeof`, as the language defines it.
    pub fn typeof_str(&self, heap: &Heap) -> &'static str {
        match self {
            Value::Undefined | Value::Tdz => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::BigInt(_) => "bigint",
            Value::Str(_) => "string",
            Value::Object(ALL) => "undefined",
            Value::Object(id) => match heap.get(*id) {
                Some(Object::Function { .. }) | Some(Object::Native { .. }) => "function",
                Some(Object::Proxy { target, .. }) => Value::Object(*target).typeof_str(heap),
                Some(Object::Symbol { .. }) => "symbol",
                _ => "object",
            },
        }
    }

    pub fn to_number(&self, heap: &Heap) -> Result<f64, JsError> {
        match self {
            Value::Undefined | Value::Tdz => Ok(f64::NAN),
            Value::Null => Ok(0.0),
            Value::Bool(value) => Ok(if *value { 1.0 } else { 0.0 }),
            Value::Number(value) => Ok(*value),
            Value::BigInt(_) => Err(JsError::new(
                "TypeError: cannot convert a BigInt to a number",
                0,
                0,
            )),
            Value::Str(value) => Ok(string_to_number(value)),
            Value::Object(id) => match heap.get(*id) {
                Some(Object::Date { time }) => Ok(*time),
                Some(Object::Array(elements)) => match elements.len() {
                    0 => Ok(0.0),
                    1 => elements[0].to_number(heap),
                    _ => Ok(f64::NAN),
                },
                Some(_) => match heap.primitive_of(*id) {
                    Some(primitive) => primitive.to_number(heap),
                    None => Ok(f64::NAN),
                },
                None => Ok(f64::NAN),
            },
        }
    }

    /// An element as a program reads it: a hole is `undefined`.
    pub fn filled(&self) -> Value {
        match self {
            Value::Tdz => Value::Undefined,
            value => value.clone(),
        }
    }

    pub fn to_js_string(&self, heap: &Heap) -> String {
        match self {
            Value::Undefined | Value::Tdz => String::from("undefined"),
            Value::Null => String::from("null"),
            Value::Bool(value) => String::from(if *value { "true" } else { "false" }),
            Value::Number(value) => number_to_string(*value),
            Value::BigInt(value) => crate::bigint::to_radix(value, 10),
            Value::Str(value) => value.to_string(),
            Value::Object(id) => match heap.get(*id) {
                Some(Object::Symbol { description, .. }) => {
                    alloc::format!("Symbol({})", description.as_deref().unwrap_or(""))
                }
                Some(Object::RegExp { regex, .. }) => {
                    crate::regex::describe(regex.source(), regex.flags())
                }
                Some(Object::Date { time }) => crate::date::to_text(*time),
                Some(Object::Plain(_)) if heap.is_error(*id) => heap.error_text(*id),
                Some(Object::Plain(plain)) => match plain.get("$prim") {
                    Some((_, primitive, _)) => primitive.to_js_string(heap),
                    None => String::from("[object Object]"),
                },
                Some(Object::Array(elements)) => {
                    // A label for messages: real conversions run page code.
                    let mut out = String::new();
                    for (index, element) in elements.iter().take(100).enumerate() {
                        if index > 0 {
                            out.push(',');
                        }
                        if matches!(element, Value::Object(_)) {
                            out.push_str("[object]");
                        } else if !element.filled().is_nullish() {
                            out.push_str(&element.to_js_string(heap));
                        }
                    }
                    out
                }
                Some(Object::Typed(view)) if view.kind != crate::typed::Kind::View => {
                    crate::typed::to_text(view, heap)
                }
                Some(Object::Function { proto, .. }) => {
                    let name = proto.chunk.name.clone().unwrap_or_default();
                    alloc::format!("function {}() {{ [native code] }}", name)
                }
                Some(Object::Native { name, .. }) => {
                    alloc::format!("function {}() {{ [native code] }}", name)
                }
                _ => String::from("[object Object]"),
            },
        }
    }

    pub fn to_int32(&self, heap: &Heap) -> i32 {
        match self.to_number(heap) {
            Ok(number) => int32(number),
            Err(_) => 0,
        }
    }

    pub fn to_uint32(&self, heap: &Heap) -> u32 {
        self.to_int32(heap) as u32
    }

    /// Property key used by `object[key]`.
    pub fn to_property_key(&self, heap: &Heap) -> Text {
        match self {
            Value::Number(value) if *value >= 0.0 && f64::from(*value as u32) == *value => {
                index_text(*value as usize)
            }
            Value::Str(value) => value.clone(),
            Value::Object(id) => match heap.get(*id) {
                Some(Object::Symbol { key, .. }) => key.clone(),
                _ => self.to_js_string(heap).into(),
            },
            other => other.to_js_string(heap).into(),
        }
    }
}

/// Shortest representation of a number, following the language rules where
/// they differ from Rust's (`-0`, `Infinity`, exponent form).
pub fn number_to_string(value: f64) -> String {
    if value.is_nan() {
        return String::from("NaN");
    }
    if value == f64::INFINITY {
        return String::from("Infinity");
    }
    if value == f64::NEG_INFINITY {
        return String::from("-Infinity");
    }
    if value == 0.0 {
        return String::from("0");
    }
    // Whole numbers of up to fifteen digits need no search for the shortest.
    if value == (value as i64) as f64 && value < 1e15 && value > -1e15 {
        return (value as i64).to_string();
    }
    let magnitude = if value < 0.0 { -value } else { value };
    if magnitude >= 1.0e21 || magnitude < 1.0e-6 {
        let formatted = alloc::format!("{:e}", value);
        if let Some(position) = formatted.find('e') {
            let (mantissa, exponent) = formatted.split_at(position);
            let exponent = &exponent[1..];
            if exponent.starts_with('-') {
                return alloc::format!("{}e{}", mantissa, exponent);
            }
            return alloc::format!("{}e+{}", mantissa, exponent);
        }
        return formatted;
    }
    alloc::format!("{}", value)
}

/// `Number(string)` semantics, including the radix prefixes.
pub fn string_to_number(text: &str) -> f64 {
    let trimmed = text.trim_matches(is_space);
    if trimmed.is_empty() {
        return 0.0;
    }
    let (sign, rest) = if let Some(rest) = trimmed.strip_prefix('-') {
        (-1.0, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (1.0, rest)
    } else {
        (1.0, trimmed)
    };
    if rest == "Infinity" {
        return sign * f64::INFINITY;
    }
    for (prefix, radix) in [
        ("0x", 16u32),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = trimmed.strip_prefix(prefix) {
            return parse_radix(digits, radix);
        }
    }
    parse_decimal(rest) * sign
}

fn parse_radix(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let mut value = 0.0f64;
    for c in digits.chars() {
        let digit = match c.to_digit(radix) {
            Some(digit) => digit,
            None => return f64::NAN,
        };
        value = value * radix as f64 + digit as f64;
    }
    value
}

fn parse_decimal(text: &str) -> f64 {
    let digits = |c: u8| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-');
    // `core` also takes signs and names that are not part of a number here.
    if text.starts_with(['+', '-']) || !text.bytes().all(digits) {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

/// What the language calls white space, line ends included.
pub fn is_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// How two values order when at least one is a BigInt; `None` if they do not
/// (`NaN`, or text that is not an integer).
pub(crate) fn big_order(
    left: &Value,
    right: &Value,
    heap: &Heap,
) -> Result<Option<core::cmp::Ordering>, JsError> {
    use crate::bigint::{compare_number, parse};
    Ok(match (left, right) {
        (Value::BigInt(a), Value::BigInt(b)) => Some(a.cmp(b)),
        (Value::BigInt(a), Value::Str(_) | Value::Object(_)) => {
            parse(&right.to_js_string(heap)).map(|b| (**a).cmp(&b))
        }
        (Value::BigInt(a), _) => compare_number(a, right.to_number(heap)?),
        (_, Value::BigInt(_)) => big_order(right, left, heap)?.map(|order| order.reverse()),
        _ => None,
    })
}

/// `===`, except that `NaN` equals itself: what `includes`, `Map` and `Set` use.
pub fn same_value_zero(left: &Value, right: &Value) -> bool {
    strict_equals(left, right)
        || matches!((left, right), (Value::Number(a), Value::Number(b)) if a.is_nan() && b.is_nan())
}

/// `a === b`.
pub fn strict_equals(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::BigInt(a), Value::BigInt(b)) => a == b,
        (Value::Str(a), Value::Str(b)) => a == b,
        (Value::Object(a), Value::Object(b)) => a == b,
        _ => false,
    }
}

/// `a == b`, with the coercions the language performs.
pub fn loose_equals(left: &Value, right: &Value, heap: &Heap) -> Result<bool, JsError> {
    match (left, right) {
        (Value::BigInt(_), Value::Undefined | Value::Null)
        | (Value::Undefined | Value::Null, Value::BigInt(_)) => Ok(false),
        (Value::BigInt(_), _) | (_, Value::BigInt(_)) => {
            Ok(big_order(left, right, heap)?.is_some_and(|order| order.is_eq()))
        }
        (Value::Undefined, Value::Undefined) => Ok(true),
        (Value::Null, Value::Null) => Ok(true),
        (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => Ok(true),
        (Value::Number(_), Value::Number(_))
        | (Value::Str(_), Value::Str(_))
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Object(_), Value::Object(_)) => Ok(strict_equals(left, right)),
        (Value::Bool(_), _) => loose_equals(&Value::Number(left.to_number(heap)?), right, heap),
        (_, Value::Bool(_)) => loose_equals(left, &Value::Number(right.to_number(heap)?), heap),
        (Value::Number(_), Value::Str(_)) => {
            Ok(strict_equals(left, &Value::Number(right.to_number(heap)?)))
        }
        (Value::Str(_), Value::Number(_)) => {
            Ok(strict_equals(&Value::Number(left.to_number(heap)?), right))
        }
        // An object becomes a primitive (its text, for arrays and plain
        // objects) and the comparison starts again.
        (Value::Object(_), _) => loose_equals(
            &Value::Str(Text::from(left.to_js_string(heap).as_str())),
            right,
            heap,
        ),
        (_, Value::Object(_)) => loose_equals(
            left,
            &Value::Str(Text::from(right.to_js_string(heap).as_str())),
            heap,
        ),
        _ => Ok(false),
    }
}

/// ECMAScript `ToInt32` of a number: its integer part modulo 2^32.
pub(crate) fn int32(number: f64) -> i32 {
    let whole = number as i32;
    if f64::from(whole) == number {
        return whole;
    }
    if number.abs() < 9_223_372_036_854_775_808.0 {
        return number as i64 as i32;
    }
    let bits = number.to_bits();
    let shift = ((bits >> 52) & 0x7ff) as i32 - 1075;
    // Nothing left below bit 32, or not a finite number.
    if !(0..32).contains(&shift) {
        return 0;
    }
    let low = (((bits & ((1 << 52) - 1)) | (1 << 52)) << shift) as i32;
    if number < 0.0 {
        low.wrapping_neg()
    } else {
        low
    }
}

// Not every back end uses all of it.
#[allow(dead_code)]
#[path = "layout.rs"]
pub(crate) mod layout;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn number_formatting() {
        assert_eq!(number_to_string(0.0), "0");
        assert_eq!(number_to_string(-0.0), "0");
        assert_eq!(number_to_string(42.0), "42");
        assert_eq!(number_to_string(-3.5), "-3.5");
        assert_eq!(number_to_string(0.1), "0.1");
        assert_eq!(number_to_string(f64::NAN), "NaN");
        assert_eq!(number_to_string(f64::INFINITY), "Infinity");
        assert_eq!(number_to_string(1.0e21), "1e+21");
        assert_eq!(number_to_string(1.0e-7), "1e-7");
    }

    #[test]
    fn string_to_number_rules() {
        assert_eq!(string_to_number(""), 0.0);
        assert_eq!(string_to_number("   "), 0.0);
        assert_eq!(string_to_number("42"), 42.0);
        assert_eq!(string_to_number(" -3.5 "), -3.5);
        assert_eq!(string_to_number("0x10"), 16.0);
        assert_eq!(string_to_number("0b101"), 5.0);
        assert_eq!(string_to_number("0o17"), 15.0);
        assert_eq!(string_to_number("Infinity"), f64::INFINITY);
        assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
        assert!(string_to_number("abc").is_nan());
        assert!(string_to_number("12px").is_nan());
        assert!(string_to_number("0x").is_nan());
    }

    #[test]
    fn truthiness() {
        assert!(!Value::Undefined.truthy());
        assert!(!Value::Null.truthy());
        assert!(!Value::Number(0.0).truthy());
        assert!(!Value::Number(f64::NAN).truthy());
        assert!(!Value::str("").truthy());
        assert!(Value::str("0").truthy());
        assert!(Value::Number(-1.0).truthy());
    }

    #[test]
    fn object_properties_and_prototypes() {
        let mut heap = Heap::new();
        let prototype = heap.alloc_plain();
        heap.set_property(prototype, "inherited", Value::Number(7.0));
        let object = heap.alloc_plain();
        if let Some(Object::Plain(plain)) = heap.get_mut(object) {
            plain.prototype = prototype.into();
        }
        heap.set_property(object, "own", Value::Number(1.0));
        assert_eq!(heap.get_property(object, "own"), Value::Number(1.0));
        assert_eq!(heap.get_property(object, "inherited"), Value::Number(7.0));
        assert_eq!(heap.get_property(object, "missing"), Value::Undefined);
        assert_eq!(heap.own_keys(object), vec![Text::from("own")]);
    }

    #[test]
    fn arrays_grow_and_report_length() {
        let mut heap = Heap::new();
        let array = heap.alloc_array(vec![Value::Number(1.0), Value::Number(2.0)]);
        assert_eq!(heap.get_property(array, "length"), Value::Number(2.0));
        heap.set_property(array, "4", Value::str("x"));
        assert_eq!(heap.get_property(array, "length"), Value::Number(5.0));
        assert_eq!(heap.get_property(array, "3"), Value::Undefined);
        assert_eq!(heap.get_property(array, "4"), Value::str("x"));
        heap.set_property(array, "length", Value::Number(1.0));
        assert_eq!(heap.get_property(array, "length"), Value::Number(1.0));
    }

    #[test]
    fn strict_and_loose_equality() {
        let heap = Heap::new();
        assert!(strict_equals(&Value::Number(1.0), &Value::Number(1.0)));
        assert!(!strict_equals(&Value::Number(1.0), &Value::str("1")));
        assert!(!strict_equals(&Value::Number(0.0), &Value::Bool(false)));
        assert!(loose_equals(&Value::Number(1.0), &Value::str("1"), &heap).unwrap());
        assert!(loose_equals(&Value::Null, &Value::Undefined, &heap).unwrap());
        assert!(!loose_equals(&Value::Null, &Value::Number(0.0), &heap).unwrap());
        // NaN is not equal to itself.
        assert!(!strict_equals(
            &Value::Number(f64::NAN),
            &Value::Number(f64::NAN)
        ));
    }

    #[test]
    fn stringification() {
        let mut heap = Heap::new();
        assert_eq!(Value::Null.to_js_string(&heap), "null");
        assert_eq!(Value::Undefined.to_js_string(&heap), "undefined");
        assert_eq!(Value::Bool(true).to_js_string(&heap), "true");
        let array = heap.alloc_array(vec![
            Value::Number(1.0),
            Value::Undefined,
            Value::Null,
            Value::str("x"),
        ]);
        assert_eq!(Value::Object(array).to_js_string(&heap), "1,,,x");
    }
}
