//! A list of values behind one pointer, for the properties of objects.
//!
//! `Vec` keeps its length and room next to the pointer; most objects have a
//! handful of properties, so here they are in front of the values, and an
//! object without any points at a header all of them share.

use crate::value::Value;
use alloc::alloc::{Layout, alloc, dealloc, handle_alloc_error, realloc};
use alloc::boxed::Box;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

#[repr(C)]
struct Header {
    len: u32,
    room: u32,
    /// A `Box<X>`, or null.
    extra: *mut (),
}

#[repr(C)]
struct Block {
    header: Header,
    values: [Value; 0],
}

struct Shared(Block);
// SAFETY: a list with no room never writes to its block.
unsafe impl Sync for Shared {}

static EMPTY: Shared = Shared(Block {
    header: Header {
        len: 0,
        room: 0,
        extra: core::ptr::null_mut(),
    },
    values: [],
});

/// Bytes from the pointer of a list to its first value.
pub(crate) const VALUES: usize = core::mem::offset_of!(Block, values);

/// Values, and seldom an `X` with them.
#[repr(transparent)]
pub(crate) struct Slots<X> {
    block: NonNull<Block>,
    extra: PhantomData<(Value, Box<X>)>,
}

fn layout(room: usize) -> Layout {
    let size = room
        .checked_mul(size_of::<Value>())
        .and_then(|size| size.checked_add(VALUES));
    match size.map(|size| Layout::from_size_align(size, align_of::<Block>())) {
        Some(Ok(layout)) => layout,
        _ => panic!("too many properties"),
    }
}

impl<X> Slots<X> {
    pub(crate) const fn new() -> Slots<X> {
        Slots {
            block: NonNull::from_ref(&EMPTY.0),
            extra: PhantomData,
        }
    }

    #[inline(always)]
    fn header(&self) -> &Header {
        // SAFETY: `block` is `EMPTY` or an allocation of `grow`.
        unsafe { &(*self.block.as_ptr()).header }
    }

    #[inline(always)]
    fn first(&self) -> *mut Value {
        // SAFETY: the values follow the header, in the same allocation.
        unsafe { self.block.as_ptr().byte_add(VALUES).cast() }
    }

    /// Room for at least `room` values, more than there is.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, room: usize) {
        let old = self.header().room as usize;
        // With the header, a power of two on 64 bits: 64 bytes, 128….
        let room = room.max(old * 2 + 1).max(3);
        let new = layout(room);
        // SAFETY: the size is not zero, and `old` is what the block was made
        // with; without room it is the shared one, which is left alone.
        unsafe {
            let block = if old == 0 {
                alloc(new)
            } else {
                realloc(self.block.as_ptr().cast(), layout(old), new.size())
            };
            let Some(block) = NonNull::new(block.cast::<Block>()) else {
                handle_alloc_error(new);
            };
            if old == 0 {
                (*block.as_ptr()).header = Header {
                    len: 0,
                    room: 0,
                    extra: core::ptr::null_mut(),
                };
            }
            (*block.as_ptr()).header.room = room as u32;
            self.block = block;
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, value: Value) {
        let len = self.header().len;
        if len == self.header().room {
            self.grow(len as usize + 1);
        }
        // SAFETY: there is room, so the block is this list's own.
        unsafe {
            self.first().add(len as usize).write(value);
            (*self.block.as_ptr()).header.len = len + 1;
        }
    }

    pub(crate) fn remove(&mut self, at: usize) -> Value {
        let len = self.header().len as usize;
        assert!(at < len);
        // SAFETY: `at` is in bounds, and those after it move down over it.
        unsafe {
            let from = self.first().add(at);
            let value = from.read();
            from.copy_from(from.add(1), len - at - 1);
            (*self.block.as_ptr()).header.len = len as u32 - 1;
            value
        }
    }

    pub(crate) fn extra(&self) -> Option<&X> {
        // SAFETY: null or the box `make_extra` left.
        unsafe { self.header().extra.cast::<X>().as_ref() }
    }

    pub(crate) fn extra_mut(&mut self) -> Option<&mut X> {
        // SAFETY: null or the box `make_extra` left.
        unsafe { self.header().extra.cast::<X>().as_mut() }
    }

    pub(crate) fn make_extra(&mut self) -> &mut X
    where
        X: Default,
    {
        if self.header().room == 0 {
            self.grow(1);
        }
        // SAFETY: with room, the block is this list's own.
        unsafe {
            let extra = &mut (*self.block.as_ptr()).header.extra;
            if extra.is_null() {
                *extra = Box::into_raw(Box::<X>::default()).cast();
            }
            &mut *extra.cast::<X>()
        }
    }
}

impl<X> Drop for Slots<X> {
    #[inline]
    fn drop(&mut self) {
        let room = self.header().room as usize;
        if room == 0 {
            return;
        }
        // SAFETY: with room, the block and what it holds are this list's own.
        unsafe {
            core::ptr::drop_in_place(&mut **self as *mut [Value]);
            let extra = self.header().extra.cast::<X>();
            if !extra.is_null() {
                drop(Box::from_raw(extra));
            }
            dealloc(self.block.as_ptr().cast(), layout(room));
        }
    }
}

impl<X> Deref for Slots<X> {
    type Target = [Value];

    #[inline(always)]
    fn deref(&self) -> &[Value] {
        // SAFETY: `len` values were written.
        unsafe { core::slice::from_raw_parts(self.first(), self.header().len as usize) }
    }
}

impl<X> DerefMut for Slots<X> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Value] {
        // SAFETY: `len` values were written; the shared block has none.
        unsafe { core::slice::from_raw_parts_mut(self.first(), self.header().len as usize) }
    }
}

impl<X: Clone + Default> Clone for Slots<X> {
    fn clone(&self) -> Slots<X> {
        let mut copy = Slots::new();
        if !self.is_empty() {
            copy.grow(self.len());
        }
        self.iter().for_each(|value| copy.push(value.clone()));
        if let Some(extra) = self.extra() {
            *copy.make_extra() = extra.clone();
        }
        copy
    }
}

impl<X> core::fmt::Debug for Slots<X> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
    use alloc::vec::Vec;

    #[test]
    fn a_list_grows_shrinks_and_copies() {
        let mut list: Slots<Vec<String>> = Slots::new();
        assert!(list.is_empty() && list.extra().is_none());
        for n in 0..40 {
            list.push(if n % 2 == 0 {
                Value::Number(f64::from(n))
            } else {
                Value::str("text")
            });
        }
        assert_eq!(list.remove(1), Value::str("text"));
        assert_eq!(list.remove(38), Value::str("text"));
        assert_eq!((list.len(), &list[1]), (38, &Value::Number(2.0)));
        list.make_extra().push(String::from("one"));
        let copy = list.clone();
        drop(list);
        assert_eq!(copy.len(), 38);
        assert_eq!(copy.extra().map(Vec::len), Some(1));
        let mut only: Slots<Vec<String>> = Slots::new();
        only.make_extra().push(String::new());
        assert_eq!(only.clone().extra().map(Vec::len), Some(1));
    }
}
