//! Property attributes, prototype chains and the mark-sweep collector.

use iron_js::{Attr, Heap, Object, PlainObject, Value};

#[test]
fn attributes_gate_writing_reading_and_deleting() {
    let mut heap = Heap::new();
    let id = heap.alloc_plain();
    heap.set_property(id, "a", Value::Number(1.0));
    assert_eq!(heap.get_property(id, "a"), Value::Number(1.0));

    assert!(heap.set_attributes(id, "a", Attr::frozen()));
    // A frozen property ignores assignment and cannot be removed.
    heap.set_property(id, "a", Value::Number(2.0));
    assert_eq!(heap.get_property(id, "a"), Value::Number(1.0));
    assert!(!heap.delete_property(id, "a"));
    assert_eq!(heap.attributes(id, "a"), Some(Attr::frozen()));

    // A hidden property is still reachable but never enumerated.
    heap.set_attributes(id, "a", Attr::hidden());
    assert!(heap.own_keys(id).is_empty());
    assert_eq!(heap.get_property(id, "a"), Value::Number(1.0));

    // Ordinary properties can be listed and removed.
    heap.set_property(id, "b", Value::Number(3.0));
    assert_eq!(heap.own_keys(id), vec![String::from("b")]);
    assert!(heap.delete_property(id, "b"));
    assert_eq!(heap.get_property(id, "b"), Value::Undefined);
}

#[test]
fn prototype_chain_is_followed() {
    let mut heap = Heap::new();
    let proto = heap.alloc_plain();
    heap.set_property(proto, "kind", Value::str("animal"));
    heap.set_property(proto, "legs", Value::Number(4.0));

    let child = heap.alloc_plain();
    if let Some(Object::Plain(plain)) = heap.get_mut(child) {
        plain.prototype = Some(proto);
    }

    assert_eq!(heap.get_property(child, "kind"), Value::str("animal"));
    assert_eq!(heap.get_property(child, "legs"), Value::Number(4.0));
    // Own properties win over the prototype.
    heap.set_property(child, "legs", Value::Number(2.0));
    assert_eq!(heap.get_property(child, "legs"), Value::Number(2.0));
    assert!(heap.own_keys(child) == vec![String::from("legs")]);
}

#[test]
#[cfg_attr(feature = "gc-stress", ignore = "stress never reuses a slot")]
fn collector_frees_unreachable_objects_and_reuses_slots() {
    let mut heap = Heap::new();
    // The heap starts with the standard library's native methods.
    let baseline = heap.live_len();
    let keep = heap.alloc_plain();
    let inner = heap.alloc_plain();
    heap.set_property(keep, "inner", Value::Object(inner));
    let garbage = heap.alloc_plain();
    heap.set_property(garbage, "x", Value::Number(1.0));

    assert_eq!(heap.live_len(), baseline + 3);
    let freed = heap.collect(&[Value::Object(keep)]);
    assert_eq!(freed, 1);
    assert_eq!(heap.live_len(), baseline + 2);
    // The survivor still reads its own child, and the freed slot is reused.
    assert_eq!(heap.get_property(keep, "inner"), Value::Object(inner));
    let reused = heap.alloc_plain();
    assert_eq!(reused, garbage);
    assert_eq!(heap.live_len(), baseline + 3);
}

#[test]
fn objects_without_roots_are_all_collected() {
    let mut heap = Heap::new();
    let baseline = heap.live_len();
    for index in 0..50 {
        let id = heap.alloc_plain();
        heap.set_property(id, "i", Value::Number(index as f64));
    }
    assert_eq!(heap.collect(&[]), 50);
    assert_eq!(heap.live_len(), baseline);
}

#[test]
fn plain_objects_start_with_no_properties() {
    let plain = PlainObject::default();
    assert!(plain.props.is_empty());
    assert!(plain.prototype.is_none());
}
