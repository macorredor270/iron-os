//! Custom properties: inheritance, `@property`, `var()` and `env()`.

use alloc::borrow::ToOwned;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use crate::sheet::{Property, Stylesheet};
use crate::syntax::{block_end, find_top, is_ident_char, step};

/// Longest value `var()` expansion may produce.
const MAX_VALUE: usize = 64 * 1024;
/// Most references followed from one property to the next.
const MAX_CHAIN: usize = 64;

/// What each name stands for; `None` is the guaranteed-invalid value.
type Values = BTreeMap<String, Option<String>>;

/// `@property` registrations by name.
type Registry = BTreeMap<String, Property>;

/// The custom properties in force at an element.
#[derive(Debug, Clone, Default)]
pub(crate) struct Vars {
    registry: Rc<Registry>,
    parent: Option<Rc<Vars>>,
    own: Rc<Values>,
    /// Some of `own` are registered as not inherited.
    local: bool,
}

impl Vars {
    /// Whether it declares what `other` does, their ancestors aside.
    pub(crate) fn same_own(&self, other: &Vars) -> bool {
        self.local == other.local && self.own == other.own
    }
}

/// The winning declarations of one element, by name.
pub(crate) type Winners<'a> = BTreeMap<&'a str, &'a str>;

impl Vars {
    /// Before the root element: only registered initial values.
    pub(crate) fn root<'a>(sheets: impl Iterator<Item = &'a Stylesheet>) -> Rc<Vars> {
        let registry: Registry = sheets
            .flat_map(|sheet| &sheet.properties)
            .map(|p| (p.name.clone(), p.clone()))
            .collect();
        Rc::new(Vars {
            registry: Rc::new(registry),
            ..Vars::default()
        })
    }

    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        let registered = self.registry.get(name);
        let mut at = Some(self);
        while let Some(vars) = at {
            if let Some(value) = vars.own.get(name) {
                match value {
                    Some(value) => return Some(value),
                    None => break,
                }
            }
            if registered.is_some_and(|p| !p.inherits) {
                break;
            }
            at = vars.parent.as_deref();
        }
        registered?.initial.as_deref()
    }

    /// The properties of a child of `parent` that declares `winners`. `cache`
    /// shares the outcome between elements that match the same rules: sheets
    /// like Tailwind's set dozens of properties on every element.
    pub(crate) fn child(
        parent: &Rc<Vars>,
        winners: &Winners<'_>,
        cache: Option<&mut VarsCache>,
    ) -> Rc<Vars> {
        if winners.is_empty() {
            if !parent.local {
                return Rc::clone(parent);
            }
            return Rc::new(Vars {
                registry: Rc::clone(&parent.registry),
                parent: Some(Rc::clone(parent)),
                ..Vars::default()
            });
        }
        // Only values that ask for nothing outside mean the same anywhere.
        let closed = winners.values().all(|v| !v.contains("var(") && !wide(v));
        let key = || -> Vec<usize> { winners.values().map(|v| v.as_ptr() as usize).collect() };
        let mut cache = cache.filter(|_| closed);
        let found = cache.as_mut().and_then(|c| c.get(&key()).cloned());
        let own = found.unwrap_or_else(|| {
            let mut resolver = Resolver {
                parent,
                winners,
                done: BTreeMap::new(),
                active: Vec::new(),
            };
            for name in winners.keys() {
                resolver.value(name);
            }
            let own = Rc::new(resolver.done);
            if let Some(cache) = cache {
                cache.insert(key(), Rc::clone(&own));
            }
            own
        });
        if Rc::ptr_eq(&own, &parent.own) {
            return Rc::clone(parent);
        }
        let registry = Rc::clone(&parent.registry);
        Rc::new(Vars {
            local: own
                .keys()
                .any(|name| registry.get(name).is_some_and(|p| !p.inherits)),
            registry,
            parent: Some(Rc::clone(parent)),
            own,
        })
    }

    /// Replaces the `var()` and `env()` of `value`. `None` makes the
    /// declaration invalid at computed-value time.
    pub(crate) fn substitute(&self, value: &str) -> Option<String> {
        substitute(value, &mut |name| self.get(name).map(ToOwned::to_owned))
    }
}

/// Computed values by the addresses of the winning declarations, which the
/// sheets keep in place while the cascade runs.
pub(crate) type VarsCache = BTreeMap<Vec<usize>, Rc<Values>>;

fn wide(value: &str) -> bool {
    ["initial", "inherit", "unset", "revert", "revert-layer"]
        .iter()
        .any(|w| value.eq_ignore_ascii_case(w))
}

struct Resolver<'a> {
    parent: &'a Vars,
    winners: &'a Winners<'a>,
    done: Values,
    /// The properties being worked out, to notice a cycle.
    active: Vec<String>,
}

impl Resolver<'_> {
    fn value(&mut self, name: &str) -> Option<String> {
        if let Some(value) = self.done.get(name) {
            return value.clone();
        }
        let registered = self.parent.registry.get(name);
        let initial = || registered.and_then(|p| p.initial.clone());
        let inherited = || match registered {
            Some(p) if !p.inherits => initial(),
            _ => self.parent.get(name).map(ToOwned::to_owned),
        };
        let Some(&text) = self.winners.get(name) else {
            return inherited();
        };
        if self.active.iter().any(|a| a == name) || self.active.len() > MAX_CHAIN {
            return None;
        }
        let value = if text.eq_ignore_ascii_case("initial") {
            initial()
        } else if text.eq_ignore_ascii_case("inherit") {
            self.parent.get(name).map(ToOwned::to_owned)
        } else if wide(text) {
            inherited()
        } else if text.contains('(') {
            self.active.push(name.to_owned());
            let value = substitute(text, &mut |other| self.value(other));
            self.active.pop();
            value.or_else(|| registered.and_then(|p| p.initial.clone()))
        } else {
            Some(text.to_owned())
        };
        self.done.insert(name.to_owned(), value.clone());
        value
    }
}

fn substitute(value: &str, lookup: &mut dyn FnMut(&str) -> Option<String>) -> Option<String> {
    let b = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let (mut i, mut from) = (0, 0);
    while i < b.len() {
        let named = |name: &[u8]| {
            b.get(i..i + name.len())
                .is_some_and(|w| w.eq_ignore_ascii_case(name))
        };
        let open = if named(b"var(") || named(b"env(") {
            i + 3
        } else {
            i = step(b, i);
            continue;
        };
        if i > 0 && is_ident_char(char::from(b[i - 1])) {
            i = open;
            continue;
        }
        let end = block_end(value, open);
        let inside = value[open + 1..end]
            .strip_suffix(')')
            .unwrap_or(&value[open + 1..end]);
        let comma = find_top(inside, 0, b",");
        let name = inside[..comma.unwrap_or(inside.len())].trim();
        let found = if !name.starts_with("--") {
            // `env(safe-area-inset-top)`: nothing covers the page here.
            name.starts_with("safe-area-inset")
                .then(|| String::from("0px"))
        } else {
            lookup(name)
        };
        let text = match (found, comma) {
            (Some(text), _) => text,
            (None, Some(comma)) => substitute(inside[comma + 1..].trim(), lookup)?,
            (None, None) => return None,
        };
        out.push_str(&value[from..i]);
        out.push_str(&text);
        if out.len() > MAX_VALUE {
            return None;
        }
        (i, from) = (end, end);
    }
    out.push_str(&value[from..]);
    (out.len() <= MAX_VALUE).then_some(out)
}
