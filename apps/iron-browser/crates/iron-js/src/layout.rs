//! Where machine code finds things in the heap. Nothing here changes without
//! the compiler of `jit`.
//!
//! ```text
//! Value (16 bytes; 12 on 32-bit x86)
//!   +0             u8   tag, one of `tag`: the JIT's own `TAG_*` up to NULL
//!   +PAYLOAD       NUMBER f64 · OBJECT u32 · BOOL u8 (the bytes after those
//!                  are not cleared) · from TEXT on, a counted pointer
//! Object (OBJECT_SIZE bytes) = *(engine + offset_of!(Engine, heap) + OBJECTS) + id * OBJECT_SIZE
//!   +0             u8   kind, one of `kind`
//!   plain:    +SHAPE u32 shape id, +PROTOTYPE u32 id or NO_OBJECT (next to
//!             each other: one 64-bit compare does), +SLOTS pointer to a block
//!             with slot `n` at +VALUES + n * VALUE_SIZE; a slot with the tag
//!             UNSET is an accessor
//!   array:    +ARRAY_ITEMS pointer to the elements, +ARRAY_LEN usize; an
//!             element with the tag UNSET is a hole
//!   function: +HOME u32, +CODE, +ENV and +FIELDS pointers
//!   native:   +NATIVE_CODE the function, +NATIVE_FIELDS pointer
//! flags = *(engine + offset_of!(Engine, heap) + FLAGS) + id, a byte of `flag` bits
//! ScopeEnv = what a counted pointer holds + COUNTED: +SCOPE_START usize, the
//!             number of the first slot, +SCOPE_PARENT counted pointer or null,
//!             +scope_words() pointer to the slots and how many there are
//! Site: +SITE_SHAPE, +SITE_SLOT, +SITE_HOPS ({id, shape} twice), +SITE_DEPTH, +SITE_STAMP, all u32,
//!             +SITE_WRITABLE a byte
//! ```
//!
//! A shape id is never given to another shape, and 0 stands for no properties
//! at all. Objects of one shape have the same keys with the same attributes in
//! the same slots; their prototypes may differ. An id seen in a live object is
//! that of a live object, so a chain checked from the receiver up is safe to
//! read; an id remembered on the side is not until an object is seen to have
//! it. The object table, the flags, the blocks and the elements move: load
//! their pointers again after anything that may allocate or add.
//!
//! `flag::SEALED` has to be clear before adding to an object. An element of an
//! array that is no hole may be read with `MAPPED` clear, and written with
//! `SEALED | MAPPED` clear: what `NAMED` adds never hides behind it. Adding or
//! removing elements takes all three clear. [`ALL`] is `document.all`: it is an OBJECT whose
//! truth and `typeof` are those of `undefined`.

use super::{Hit, Link, Object, PlainObject, ScopeEnv, Site, Value};
use alloc::vec::Vec;
use core::mem::offset_of;

/// First byte of a [`Value`].
pub(crate) mod tag {
    pub(crate) const UNSET: u8 = 0;
    pub(crate) const NUMBER: u8 = 1;
    pub(crate) const OBJECT: u8 = 2;
    pub(crate) const BOOL: u8 = 3;
    pub(crate) const UNDEFINED: u8 = 4;
    pub(crate) const NULL: u8 = 5;
    /// This one and those after it count their references.
    pub(crate) const TEXT: u8 = 6;
}

/// First byte of an [`Object`].
pub(crate) mod kind {
    pub(crate) const PLAIN: u8 = 1;
    pub(crate) const ARRAY: u8 = 2;
    pub(crate) const FUNCTION: u8 = 3;
    pub(crate) const NATIVE: u8 = 4;
    pub(crate) const TYPED: u8 = 6;
}

/// What `Heap::flags` says of each object.
pub(crate) mod flag {
    /// Not a plain object, a function or a native, and yet has named
    /// properties or a prototype that is not the usual one.
    pub(crate) const NAMED: u8 = 1;
    /// Takes no new properties.
    pub(crate) const SEALED: u8 = 2;
    /// An `arguments` whose elements are parameters of a function.
    pub(crate) const MAPPED: u8 = 4;
    /// Reached by the collection going on.
    pub(crate) const MARKED: u8 = 8;
}

pub(crate) const VALUE_SIZE: usize = size_of::<Value>();
pub(crate) const PAYLOAD: usize = align_of::<Value>();
pub(crate) const OBJECT_SIZE: usize = size_of::<Option<Object>>();
pub(crate) const NO_OBJECT: u32 = Link::NONE.0;

/// Where the only field of a variant starts, after the kind.
const fn after_kind<T>() -> usize {
    align_of::<T>()
}

/// From where a plain object would start to what `FIELDS` points at.
pub(crate) const FIELDS_AT: usize = after_kind::<PlainObject>();
pub(crate) const SHAPE: usize = after_kind::<PlainObject>() + offset_of!(PlainObject, shape_id);
pub(crate) const PROTOTYPE: usize =
    after_kind::<PlainObject>() + offset_of!(PlainObject, prototype);
pub(crate) const SLOTS: usize = after_kind::<PlainObject>() + offset_of!(PlainObject, values);
pub(crate) const VALUES: usize = crate::slots::VALUES;

pub(crate) const HOME: usize = 4;
pub(crate) const CODE: usize = size_of::<usize>().next_multiple_of(8);
pub(crate) const ENV: usize = CODE + size_of::<usize>();
pub(crate) const FIELDS: usize = ENV + size_of::<usize>();
pub(crate) const NATIVE_CODE: usize = size_of::<usize>();
pub(crate) const NATIVE_FIELDS: usize =
    NATIVE_CODE + size_of::<usize>() + size_of::<crate::units::Text>();

pub(crate) const SITE_SHAPE: usize = offset_of!(Site, hit) + offset_of!(Hit, shape);
pub(crate) const SITE_SLOT: usize = offset_of!(Site, hit) + offset_of!(Hit, slot);
pub(crate) const SITE_HOPS: usize = offset_of!(Site, hit) + offset_of!(Hit, hops);
pub(crate) const SITE_DEPTH: usize = offset_of!(Site, hit) + offset_of!(Hit, depth);
pub(crate) const SITE_STAMP: usize = offset_of!(Site, hit) + offset_of!(Hit, stamp);
pub(crate) const SITE_WRITABLE: usize = offset_of!(Site, hit) + offset_of!(Hit, writable);

/// From the pointer of an `Rc` to what it holds: the two counts go first.
pub(crate) const COUNTED: usize = 2 * size_of::<usize>();
pub(crate) const SCOPE_START: usize = offset_of!(ScopeEnv, start);
pub(crate) const SCOPE_PARENT: usize = offset_of!(ScopeEnv, parent);

const _: () = {
    assert!(OBJECT_SIZE == size_of::<Object>());
    assert!(size_of::<Option<Value>>() == VALUE_SIZE);
    assert!(size_of::<usize>() != 8 || (OBJECT_SIZE == 32 && VALUE_SIZE == 16));
    assert!(PROTOTYPE == SHAPE + 4);
};

/// Where a `Vec` keeps its pointer and its length: the standard library does
/// not promise it, so one is looked at.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Words {
    pub(crate) pointer: usize,
    pub(crate) len: usize,
}

/// The same for a `Vec` of anything.
pub(crate) fn vec_words() -> Words {
    let mut list: Vec<u64> = Vec::with_capacity(7);
    list.extend([1, 2, 3]);
    const { assert!(size_of::<Vec<u64>>() == 3 * size_of::<usize>()) };
    // SAFETY: a `Vec` is three initialised words, as just checked.
    let words = unsafe { *(&raw const list).cast::<[usize; 3]>() };
    let at = |wanted: usize| {
        let place = words.iter().position(|word| *word == wanted);
        place.unwrap_or(0) * size_of::<usize>()
    };
    Words {
        pointer: at(list.as_ptr() as usize),
        len: at(3),
    }
}

/// `ARRAY_ITEMS` and `ARRAY_LEN`, from the start of the object.
pub(crate) fn array_words() -> Words {
    let words = vec_words();
    let from = after_kind::<Vec<Value>>();
    Words {
        pointer: from + words.pointer,
        len: from + words.len,
    }
}

/// The same for the slots of a [`ScopeEnv`], from its start.
pub(crate) fn scope_words() -> Words {
    let env = ScopeEnv::new(0, 0, None, &[]);
    let from = env.values.as_ptr() as usize - alloc::rc::Rc::as_ptr(&env) as usize;
    let words = vec_words();
    Words {
        pointer: from + words.pointer,
        len: from + words.len,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{Heap, Proto};

    unsafe fn read<T: Copy>(base: *const u8, at: usize) -> T {
        unsafe { base.add(at).cast::<T>().read() }
    }

    #[test]
    fn machine_code_would_find_everything() {
        let mut heap = Heap::new();
        let id = heap.alloc_plain();
        heap.set_property(id, "a", Value::Bool(true));
        heap.set_property(id, "b", Value::Number(2.5));
        heap.set_property(id, "c", Value::Object(id));
        let list = heap.alloc_array(alloc::vec![
            Value::Null,
            Value::Number(7.0),
            Value::Undefined
        ]);
        let native = heap.alloc_native("n", |_, _, _| Ok(Value::Null));
        heap.set_hidden_property(list, "x", Value::Null);
        heap.seal(native);
        let table = (&raw const heap.objects).cast::<u8>();
        let flags = (&raw const heap.flags).cast::<u8>();
        let words = array_words();
        unsafe {
            let object = |id: u32| {
                read::<*const u8>(table, vec_words().pointer).add(id as usize * OBJECT_SIZE)
            };
            let flags = read::<*const u8>(flags, vec_words().pointer);
            let plain = object(id);
            assert_eq!(*plain, kind::PLAIN);
            assert_eq!(read::<u32>(plain, PROTOTYPE), Proto::Object.id());
            assert_eq!(read::<u32>(object(0), PROTOTYPE), NO_OBJECT);
            assert_ne!(read::<u32>(plain, SHAPE), 0);
            let slot = |n: usize| read::<*const u8>(plain, SLOTS).add(VALUES + n * VALUE_SIZE);
            assert_eq!((*slot(0), read::<u8>(slot(0), PAYLOAD)), (tag::BOOL, 1));
            assert_eq!(
                (*slot(1), read::<f64>(slot(1), PAYLOAD)),
                (tag::NUMBER, 2.5)
            );
            assert_eq!((*slot(2), read::<u32>(slot(2), PAYLOAD)), (tag::OBJECT, id));
            let array = object(list);
            assert_eq!((*array, read::<usize>(array, words.len)), (kind::ARRAY, 3));
            let items = read::<*const u8>(array, words.pointer);
            assert_eq!(
                (*items, *items.add(2 * VALUE_SIZE)),
                (tag::NULL, tag::UNDEFINED)
            );
            assert_eq!(read::<f64>(items, VALUE_SIZE + PAYLOAD), 7.0);
            assert_eq!(*object(native), kind::NATIVE);
            let Some(Object::Native { function, .. }) = heap.get(native) else {
                panic!("not a native")
            };
            assert_eq!(
                read::<usize>(object(native), NATIVE_CODE),
                *function as usize
            );
            let fields = read::<*const u8>(object(native), NATIVE_FIELDS);
            assert_eq!(fields.is_null(), heap.fields(native).unwrap().id() == 0);
            assert_eq!(
                [id, list, native].map(|id| *flags.add(id as usize)),
                [0, flag::NAMED, flag::SEALED]
            );
        }
        for (value, tag) in [(Value::str("a"), tag::TEXT), (Value::Tdz, tag::UNSET)] {
            assert_eq!(unsafe { *(&raw const value).cast::<u8>() }, tag);
        }
    }

    #[test]
    fn functions_are_where_they_should_be() {
        let mut engine = crate::Engine::new(crate::Limits::default());
        let Ok(Value::Object(id)) = engine.eval("var n = 1; ({ m() { return n } }).m") else {
            panic!("not a function")
        };
        let object = &raw const engine.heap().objects[id as usize];
        let Some(Object::Function {
            home, proto, env, ..
        }) = engine.heap().get(id)
        else {
            panic!("not a function")
        };
        unsafe {
            let object = object.cast::<u8>();
            assert_eq!(*object, kind::FUNCTION);
            assert_eq!(read::<u32>(object, HOME), home.0);
            let held = |at| read::<usize>(object, at) + COUNTED;
            assert_eq!(held(CODE), alloc::rc::Rc::as_ptr(proto) as usize);
            let env = env.as_ref().unwrap();
            assert_eq!(held(ENV), alloc::rc::Rc::as_ptr(env) as usize);
            let words = scope_words();
            let env = held(ENV) as *const u8;
            let slots = (*(held(ENV) as *const ScopeEnv)).values.borrow();
            assert_eq!(read::<usize>(env, words.len), slots.len());
            assert_eq!(read::<usize>(env, words.pointer), slots.as_ptr() as usize);
            assert_eq!(read::<usize>(env, SCOPE_START), 0);
        }
    }
}
