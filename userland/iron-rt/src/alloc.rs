//! The program's heap, over `brk`.

use crate::sys;
use iron_alloc::{Heap, Region};

pub struct Brk;

impl Region for Brk {
    fn end(&self, to: usize) -> usize {
        sys::brk(to)
    }
}

pub type GlobalBrk = Heap<Brk>;
