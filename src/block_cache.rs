//! Small write-back cache over the synchronous VirtIO block interface.
//! Cache pages are 4 KiB regardless of the filesystem's ext2 block size.

use alloc::vec;
use alloc::vec::Vec;
use iron_core::sync::SpinLock;

const CACHE_PAGE_SIZE: usize = 4096;
const CACHE_ENTRIES: usize = 16;

#[derive(Clone)]
struct Entry {
    page: u64,
    valid: bool,
    dirty: bool,
    age: u64,
    bytes: [u8; CACHE_PAGE_SIZE],
}

impl Entry {
    fn new() -> Self {
        Self {
            page: 0,
            valid: false,
            dirty: false,
            age: 0,
            bytes: [0; CACHE_PAGE_SIZE],
        }
    }
}

struct State {
    entries: Vec<Entry>,
    clock: u64,
    hits: u64,
    misses: u64,
    writebacks: u64,
}

impl State {
    fn new() -> Self {
        Self {
            entries: vec![Entry::new(); CACHE_ENTRIES],
            clock: 1,
            hits: 0,
            misses: 0,
            writebacks: 0,
        }
    }

    fn touch(&mut self, index: usize) {
        self.clock = self.clock.wrapping_add(1).max(1);
        self.entries[index].age = self.clock;
    }

    fn page_index(&mut self, page: u64) -> Result<usize, &'static str> {
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.valid && entry.page == page)
        {
            self.hits = self.hits.saturating_add(1);
            self.touch(index);
            return Ok(index);
        }
        self.misses = self.misses.saturating_add(1);
        let index = self
            .entries
            .iter()
            .position(|entry| !entry.valid)
            .unwrap_or_else(|| {
                self.entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, entry)| entry.age)
                    .map(|(index, _)| index)
                    .unwrap_or(0)
            });
        if self.entries[index].valid && self.entries[index].dirty {
            crate::virtio_blk::write_bytes(self.entries[index].page, &self.entries[index].bytes)?;
            self.entries[index].dirty = false;
            self.writebacks = self.writebacks.saturating_add(1);
        }
        crate::virtio_blk::read_bytes(page, &mut self.entries[index].bytes)?;
        self.entries[index].page = page;
        self.entries[index].valid = true;
        self.entries[index].dirty = false;
        self.touch(index);
        Ok(index)
    }
}

static CACHE: SpinLock<Option<State>> = SpinLock::new(None);

pub fn init() {
    let mut cache = CACHE.lock();
    if cache.is_none() {
        *cache = Some(State::new());
    }
}

pub fn read(offset: u64, output: &mut [u8]) -> Result<(), &'static str> {
    if output.is_empty() {
        return Ok(());
    }
    let mut guard = CACHE.lock();
    let state = guard.as_mut().ok_or("block cache is not initialized")?;
    let mut copied = 0usize;
    while copied < output.len() {
        let position = offset
            .checked_add(copied as u64)
            .ok_or("block cache read overflow")?;
        let page = position & !((CACHE_PAGE_SIZE as u64) - 1);
        let within = (position - page) as usize;
        let count = (CACHE_PAGE_SIZE - within).min(output.len() - copied);
        let index = state.page_index(page)?;
        output[copied..copied + count]
            .copy_from_slice(&state.entries[index].bytes[within..within + count]);
        state.touch(index);
        copied += count;
    }
    Ok(())
}

pub fn write(offset: u64, input: &[u8]) -> Result<(), &'static str> {
    if input.is_empty() {
        return Ok(());
    }
    let mut guard = CACHE.lock();
    let state = guard.as_mut().ok_or("block cache is not initialized")?;
    let mut copied = 0usize;
    while copied < input.len() {
        let position = offset
            .checked_add(copied as u64)
            .ok_or("block cache write overflow")?;
        let page = position & !((CACHE_PAGE_SIZE as u64) - 1);
        let within = (position - page) as usize;
        let count = (CACHE_PAGE_SIZE - within).min(input.len() - copied);
        let index = state.page_index(page)?;
        state.entries[index].bytes[within..within + count]
            .copy_from_slice(&input[copied..copied + count]);
        state.entries[index].dirty = true;
        state.touch(index);
        copied += count;
    }
    Ok(())
}

pub fn flush() -> Result<(), &'static str> {
    let mut guard = CACHE.lock();
    let state = guard.as_mut().ok_or("block cache is not initialized")?;
    for entry in &mut state.entries {
        if entry.valid && entry.dirty {
            crate::virtio_blk::write_bytes(entry.page, &entry.bytes)?;
            entry.dirty = false;
            state.writebacks = state.writebacks.saturating_add(1);
        }
    }
    crate::virtio_blk::flush()
}

pub fn stats() -> (u64, u64, u64, usize) {
    CACHE.lock().as_ref().map_or((0, 0, 0, 0), |state| {
        (
            state.hits,
            state.misses,
            state.writebacks,
            state.entries.iter().filter(|entry| entry.valid).count(),
        )
    })
}
