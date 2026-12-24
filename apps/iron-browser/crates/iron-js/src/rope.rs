//! The text of a string value. A long concatenation is kept as a tree and
//! joined the first time it is read, so that `s += x` stays linear.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{OnceCell, RefCell};
use core::ops::Deref;

/// Up to this many bytes, copying is cheaper than a node.
const SHORT: usize = 256;

#[derive(Clone)]
pub enum JsStr {
    Flat(Rc<str>),
    Rope(Rc<Rope>),
}

pub struct Rope {
    len: usize,
    flat: OnceCell<Rc<str>>,
    /// Emptied once `flat` is filled.
    parts: RefCell<Option<(JsStr, JsStr)>>,
}

impl JsStr {
    /// The length in bytes, without joining.
    pub fn size(&self) -> usize {
        match self {
            JsStr::Flat(text) => text.len(),
            JsStr::Rope(rope) => rope.len,
        }
    }

    pub fn concat(left: &JsStr, right: &JsStr) -> JsStr {
        // Two halves of a surrogate pair that meet become one character.
        if right.first_byte() == Some(0xf4) {
            let mut text = String::from(&**left);
            text.push_str(right);
            if let Some(joined) = crate::units::joined(&text) {
                return JsStr::from(joined);
            }
        }
        let len = left.size() + right.size();
        if len <= SHORT {
            let mut text = String::with_capacity(len);
            text.push_str(left);
            text.push_str(right);
            return JsStr::from(text);
        }
        // Small pieces are gathered into one, which bounds the nodes.
        if let JsStr::Rope(rope) = left
            && let Some((head, tail)) = &*rope.parts.borrow()
            && tail.size() + right.size() <= SHORT
        {
            return JsStr::node(len, head.clone(), JsStr::concat(tail, right));
        }
        JsStr::node(len, left.clone(), right.clone())
    }

    fn first_byte(&self) -> Option<u8> {
        match self {
            JsStr::Flat(text) => text.as_bytes().first().copied(),
            JsStr::Rope(rope) => match (rope.flat.get(), &*rope.parts.borrow()) {
                (Some(text), _) => text.as_bytes().first().copied(),
                (None, parts) => {
                    let mut piece = parts.as_ref()?.0.clone();
                    loop {
                        let next = match &piece {
                            JsStr::Rope(rope) if rope.flat.get().is_none() => {
                                rope.parts.borrow().as_ref()?.0.clone()
                            }
                            _ => return piece.as_bytes().first().copied(),
                        };
                        piece = next;
                    }
                }
            },
        }
    }

    fn node(len: usize, left: JsStr, right: JsStr) -> JsStr {
        JsStr::Rope(Rc::new(Rope {
            len,
            flat: OnceCell::new(),
            parts: RefCell::new(Some((left, right))),
        }))
    }
}

impl Rope {
    fn join(&self) -> Rc<str> {
        let mut text = String::with_capacity(self.len);
        let mut rest: Vec<JsStr> = Vec::new();
        if let Some((left, right)) = &*self.parts.borrow() {
            rest.extend([right.clone(), left.clone()]);
        }
        // A loop, as the tree is as deep as the number of appends.
        while let Some(piece) = rest.pop() {
            match &piece {
                JsStr::Flat(flat) => text.push_str(flat),
                JsStr::Rope(rope) => match rope.flat.get() {
                    Some(flat) => text.push_str(flat),
                    None => {
                        if let Some((left, right)) = &*rope.parts.borrow() {
                            rest.extend([right.clone(), left.clone()]);
                        }
                    }
                },
            }
        }
        text.into()
    }
}

/// Frees the children without recursing down a long chain.
impl Drop for Rope {
    fn drop(&mut self) {
        let Some((left, right)) = self.parts.get_mut().take() else {
            return;
        };
        let mut rest = alloc::vec![left, right];
        while let Some(piece) = rest.pop() {
            if let JsStr::Rope(rope) = piece
                && let Some(mut rope) = Rc::into_inner(rope)
                && let Some((left, right)) = rope.parts.get_mut().take()
            {
                rest.extend([left, right]);
            }
        }
    }
}

impl Deref for JsStr {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        match self {
            JsStr::Flat(text) => text,
            JsStr::Rope(rope) => rope.flat.get_or_init(|| {
                let text = rope.join();
                drop(rope.parts.take());
                text
            }),
        }
    }
}

impl JsStr {
    /// The joined text, shared.
    pub fn shared(&self) -> Rc<str> {
        match self {
            JsStr::Flat(text) => text.clone(),
            JsStr::Rope(rope) => {
                let _: &str = self;
                rope.flat.get().cloned().unwrap_or_default()
            }
        }
    }
}

impl From<Rc<str>> for JsStr {
    fn from(text: Rc<str>) -> Self {
        JsStr::Flat(text)
    }
}

impl From<&str> for JsStr {
    fn from(text: &str) -> Self {
        JsStr::Flat(text.into())
    }
}

impl From<String> for JsStr {
    fn from(text: String) -> Self {
        JsStr::Flat(text.into())
    }
}

impl PartialEq for JsStr {
    fn eq(&self, other: &Self) -> bool {
        self.size() == other.size() && **self == **other
    }
}

impl core::fmt::Debug for JsStr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&**self, f)
    }
}

impl core::fmt::Display for JsStr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&**self, f)
    }
}
