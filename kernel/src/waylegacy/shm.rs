//! Shared-memory handle registry. A client allocates a pixel block and receives an
//! opaque handle that it passes in `wl_shm.create_pool`; the handle is only valid for
//! the client that created it and is consumed exactly once.

use super::server::ShmBlock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use spin::Mutex;

static HANDLES: Mutex<BTreeMap<(u32, u32), Arc<ShmBlock>>> = Mutex::new(BTreeMap::new());
static NEXT: Mutex<u32> = Mutex::new(1);

/// Allocates `bytes` of zeroed shared pixel memory for `client`; returns (handle, block).
pub fn alloc_block(client: u32, bytes: usize) -> Option<(u32, Arc<ShmBlock>)> {
    if bytes == 0 || bytes > 64 * 1024 * 1024 {
        return None;
    }
    let words = (bytes + 3) / 4;
    let mut probe: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
    if probe.try_reserve_exact(words).is_err() {
        return None;
    }
    drop(probe);
    let block = ShmBlock::new(words);
    let mut n = NEXT.lock();
    let h = *n;
    *n = n.wrapping_add(1).max(1);
    HANDLES.lock().insert((client, h), block.clone());
    Some((h, block))
}

/// Consumes a handle. A pool keeps the block alive through its `Arc`.
pub fn take_handle(client: u32, handle: u32) -> Option<Arc<ShmBlock>> {
    HANDLES.lock().remove(&(client, handle))
}

/// Drops any unconsumed handles of a dead client.
pub fn purge_client(client: u32) {
    HANDLES.lock().retain(|(c, _), _| *c != client);
}
