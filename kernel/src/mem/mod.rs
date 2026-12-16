use limine::memory_map::EntryType;
use limine::response::MemoryMapResponse;
use linked_list_allocator::LockedHeap;
use spin::Mutex;
use x86_64::registers::control::Cr3;
use x86_64::structures::paging::mapper::MapToError;
use x86_64::structures::paging::{
    FrameAllocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysFrame, Size4KiB,
};
use x86_64::{PhysAddr, VirtAddr};

#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

const KERNEL_HEAP_BYTES: usize = 64 * 1024 * 1024;
static mut KERNEL_HEAP_REGION: [u8; KERNEL_HEAP_BYTES] = [0; KERNEL_HEAP_BYTES];

const MMIO_VIRT_BASE: u64 = 0xffff_ff00_0000_0000;

/// 65,536 * 64 = 4,194,304 4KiB frames = 16 GiB physical RAM coverage in 512 KiB BSS.
const BITMAP_WORDS: usize = 65536;

#[derive(Debug, Clone, Copy)]
pub struct MemorySummary {
    pub usable_bytes: u64,
    pub reserved_bytes: u64,
    pub heap_bytes: usize,
    pub free_frames: usize,
    pub hhdm_offset: u64,
}

pub struct BitmapFrameAllocator {
    bitmap: [u64; BITMAP_WORDS],
    max_frames: usize,
    allocated_count: usize,
    next_hint: usize,
}

impl BitmapFrameAllocator {
    pub const fn new() -> Self {
        Self {
            bitmap: [u64::MAX; BITMAP_WORDS],
            max_frames: BITMAP_WORDS * 64,
            allocated_count: 0,
            next_hint: 0,
        }
    }

    pub fn mark_region_free(&mut self, base: u64, len: u64) {
        let start_frame = ((base.saturating_add(4095)) / 4096) as usize;
        let end_frame = ((base.saturating_add(len) / 4096) as usize).min(self.max_frames);
        if start_frame >= end_frame {
            return;
        }
        for f in start_frame..end_frame {
            if f == 0 {
                continue;
            }
            let word = f / 64;
            let bit = f % 64;
            self.bitmap[word] &= !(1u64 << bit);
        }
        let start_word = start_frame / 64;
        if start_word < self.next_hint || self.next_hint == 0 {
            self.next_hint = start_word;
        }
    }

    pub fn alloc_frame_raw(&mut self) -> Option<PhysFrame<Size4KiB>> {
        for offset in 0..BITMAP_WORDS {
            let word_idx = (self.next_hint + offset) % BITMAP_WORDS;
            let word = self.bitmap[word_idx];
            if word != u64::MAX {
                let bit = (!word).trailing_zeros() as usize;
                self.bitmap[word_idx] = word | (1u64 << bit);
                self.allocated_count += 1;
                self.next_hint = word_idx;
                let frame_num = word_idx * 64 + bit;
                return PhysFrame::from_start_address(PhysAddr::new((frame_num * 4096) as u64)).ok();
            }
        }
        None
    }

    pub fn alloc_frame_below(&mut self, max_frame_excl: usize) -> Option<PhysFrame<Size4KiB>> {
        let max_words = ((max_frame_excl + 63) / 64).min(BITMAP_WORDS);
        for word_idx in 0..max_words {
            let word = self.bitmap[word_idx];
            if word != u64::MAX {
                let bit = (!word).trailing_zeros() as usize;
                let frame_num = word_idx * 64 + bit;
                if frame_num == 0 || frame_num >= max_frame_excl {
                    continue;
                }
                self.bitmap[word_idx] = word | (1u64 << bit);
                self.allocated_count += 1;
                return PhysFrame::from_start_address(PhysAddr::new((frame_num * 4096) as u64)).ok();
            }
        }
        None
    }

    pub fn alloc_contiguous_below(&mut self, pages: usize, max_frame_excl: usize) -> Option<PhysFrame<Size4KiB>> {
        if pages == 0 {
            return None;
        }
        if pages == 1 {
            return self.alloc_frame_below(max_frame_excl);
        }
        let limit = max_frame_excl.min(self.max_frames);
        let mut run = 0usize;
        let mut start = 1usize;
        for f in 1..limit {
            let word = f / 64;
            let bit = f % 64;
            if (self.bitmap[word] & (1u64 << bit)) == 0 {
                if run == 0 {
                    start = f;
                }
                run += 1;
                if run == pages {
                    for mark in start..(start + pages) {
                        self.bitmap[mark / 64] |= 1u64 << (mark % 64);
                    }
                    self.allocated_count += pages;
                    return PhysFrame::from_start_address(PhysAddr::new((start * 4096) as u64)).ok();
                }
            } else {
                run = 0;
            }
        }
        None
    }

    pub fn free_frame_raw(&mut self, frame: PhysFrame<Size4KiB>) {
        let frame_num = (frame.start_address().as_u64() / 4096) as usize;
        if frame_num > 0 && frame_num < self.max_frames {
            let word = frame_num / 64;
            let bit = frame_num % 64;
            let mask = 1u64 << bit;
            if (self.bitmap[word] & mask) != 0 {
                self.bitmap[word] &= !mask;
                self.allocated_count = self.allocated_count.saturating_sub(1);
                if word < self.next_hint {
                    self.next_hint = word;
                }
            }
        }
    }

    pub fn free_frame_count(&self) -> usize {
        self.bitmap.iter().map(|w| (!*w).count_ones() as usize).sum()
    }

    pub fn allocated_frame_count(&self) -> usize {
        self.allocated_count
    }
}

unsafe impl FrameAllocator<Size4KiB> for BitmapFrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        self.alloc_frame_raw()
    }
}

pub static FRAME_ALLOCATOR: Mutex<BitmapFrameAllocator> = Mutex::new(BitmapFrameAllocator::new());
pub static MEMORY_SUMMARY: Mutex<MemorySummary> = Mutex::new(MemorySummary {
    usable_bytes: 0,
    reserved_bytes: 0,
    heap_bytes: KERNEL_HEAP_BYTES,
    free_frames: 0,
    hhdm_offset: 0,
});

pub fn init(mem_map: Option<&MemoryMapResponse>, hhdm_offset: u64) -> MemorySummary {
    unsafe {
        let ptr = (&raw mut KERNEL_HEAP_REGION) as *mut u8;
        ALLOCATOR.lock().init(ptr, KERNEL_HEAP_BYTES);
    }

    let mut usable = 0u64;
    let mut reserved = 0u64;
    let mut alloc = FRAME_ALLOCATOR.lock();

    if let Some(resp) = mem_map {
        for entry in resp.entries() {
            match entry.entry_type {
                EntryType::USABLE => {
                    usable = usable.saturating_add(entry.length);
                    alloc.mark_region_free(entry.base, entry.length);
                }
                EntryType::BOOTLOADER_RECLAIMABLE => {
                    usable = usable.saturating_add(entry.length);
                }
                _ => {
                    reserved = reserved.saturating_add(entry.length);
                }
            }
        }
    }

    let summary = MemorySummary {
        usable_bytes: usable,
        reserved_bytes: reserved,
        heap_bytes: KERNEL_HEAP_BYTES,
        free_frames: alloc.free_frame_count(),
        hhdm_offset,
    };
    *MEMORY_SUMMARY.lock() = summary;
    summary
}

/// Returns `(used_bytes, free_bytes)` from the kernel slab/linked-list heap.
pub fn heap_usage() -> (usize, usize) {
    let guard = ALLOCATOR.lock();
    (guard.used(), guard.free())
}

/// Maps a physical PCI MMIO page range (e.g. e1000 BAR0 or AHCI BAR5) into the kernel MMIO window.
pub unsafe fn map_mmio_pages(phys_addr: u64, pages: u64) -> Option<*mut u8> {
    use x86_64::structures::paging::Translate;

    let hhdm = MEMORY_SUMMARY.lock().hhdm_offset;
    if hhdm == 0 || phys_addr == 0 || pages == 0 {
        return None;
    }
    let mut mapper = active_offset_page_table(VirtAddr::new(hhdm));
    let mut frame_alloc = FRAME_ALLOCATOR.lock();

    let aligned_phys = phys_addr & !0xFFF;
    let offset = phys_addr & 0xFFF;
    let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_CACHE;

    for i in 0..pages {
        let p = aligned_phys + i * 4096;
        let v = VirtAddr::new(MMIO_VIRT_BASE + p);
        if mapper.translate_addr(v).is_some() {
            continue;
        }
        let page = Page::<Size4KiB>::containing_address(v);
        let frame = PhysFrame::<Size4KiB>::containing_address(PhysAddr::new(p));
        match mapper.map_to(page, frame, flags, &mut *frame_alloc) {
            Ok(flush) => flush.flush(),
            Err(MapToError::PageAlreadyMapped(_)) | Err(MapToError::ParentEntryHugePage) => {}
            Err(_) => return None,
        }
    }

    Some((MMIO_VIRT_BASE + aligned_phys + offset) as *mut u8)
}

/// Ensures physical pages at `phys_addr` are mapped in the active HHDM window (e.g. ACPI NVS/Reclaimable).
pub unsafe fn ensure_hhdm_mapped(phys_addr: u64, pages: u64) -> Option<usize> {
    use x86_64::structures::paging::Translate;

    let hhdm = MEMORY_SUMMARY.lock().hhdm_offset;
    if hhdm == 0 || phys_addr == 0 {
        return None;
    }
    let mut mapper = active_offset_page_table(VirtAddr::new(hhdm));
    let mut frame_alloc = FRAME_ALLOCATOR.lock();

    let aligned_phys = phys_addr & !0xFFF;
    let offset = phys_addr & 0xFFF;
    let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE;

    for i in 0..pages {
        let p = aligned_phys + i * 4096;
        let v = VirtAddr::new(hhdm + p);
        if mapper.translate_addr(v).is_some() {
            continue;
        }
        let page = Page::<Size4KiB>::containing_address(v);
        let frame = PhysFrame::<Size4KiB>::containing_address(PhysAddr::new(p));
        match mapper.map_to(page, frame, flags, &mut *frame_alloc) {
            Ok(flush) => flush.flush(),
            Err(MapToError::PageAlreadyMapped(_)) | Err(MapToError::ParentEntryHugePage) => {}
            Err(_) => return None,
        }
    }

    Some((hhdm + aligned_phys + offset) as usize)
}

/// Allocates one 4 KiB physical page accessible via HHDM for AHCI/e1000 DMA rings.
pub fn alloc_dma_page() -> Option<(u64, *mut u8)> {
    let hhdm = MEMORY_SUMMARY.lock().hhdm_offset;
    if hhdm == 0 {
        return None;
    }
    let frame = FRAME_ALLOCATOR.lock().alloc_frame_raw()?;
    let phys = frame.start_address().as_u64();
    let virt = (hhdm + phys) as *mut u8;
    unsafe { core::ptr::write_bytes(virt, 0, 4096) };
    Some((phys, virt))
}

/// Allocates one 4 KiB DMA page guaranteed below 4 GiB physical (`phys <= 0xFFFF_F000`).
pub fn alloc_dma_page_32() -> Option<(u64, *mut u8)> {
    let hhdm = MEMORY_SUMMARY.lock().hhdm_offset;
    if hhdm == 0 {
        return None;
    }
    let frame = FRAME_ALLOCATOR.lock().alloc_frame_below(0x10_0000)?;
    let phys = frame.start_address().as_u64();
    let virt = (hhdm + phys) as *mut u8;
    unsafe { core::ptr::write_bytes(virt, 0, 4096) };
    Some((phys, virt))
}

/// Allocates `pages` contiguous 4 KiB DMA pages guaranteed below 4 GiB physical (for VirtIO split queues).
pub fn alloc_contiguous_dma_pages_32(pages: usize) -> Option<(u64, *mut u8)> {
    let hhdm = MEMORY_SUMMARY.lock().hhdm_offset;
    if hhdm == 0 || pages == 0 {
        return None;
    }
    let frame = FRAME_ALLOCATOR.lock().alloc_contiguous_below(pages, 0x10_0000)?;
    let phys = frame.start_address().as_u64();
    let virt = (hhdm + phys) as *mut u8;
    unsafe { core::ptr::write_bytes(virt, 0, pages * 4096) };
    Some((phys, virt))
}

pub fn free_dma_page(phys: u64) {
    if let Ok(frame) = PhysFrame::<Size4KiB>::from_start_address(PhysAddr::new(phys)) {
        FRAME_ALLOCATOR.lock().free_frame_raw(frame);
    }
}

/// Maps a single 4 KiB physical frame at `virt_addr` with executable permissions (NX cleared)
/// so loaded `.ex` x86_64 binaries can execute natively.
pub unsafe fn map_exec_page(phys_addr: u64, virt_addr: u64) -> Result<(), &'static str> {
    let hhdm = MEMORY_SUMMARY.lock().hhdm_offset;
    if hhdm == 0 {
        return Err("HHDM offset unavailable");
    }
    let mut mapper = active_offset_page_table(VirtAddr::new(hhdm));
    let mut frame_alloc = FRAME_ALLOCATOR.lock();
    let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE;
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(virt_addr));
    let frame = PhysFrame::<Size4KiB>::containing_address(PhysAddr::new(phys_addr));
    match mapper.map_to(page, frame, flags, &mut *frame_alloc) {
        Ok(flush) => {
            flush.flush();
            Ok(())
        }
        Err(MapToError::PageAlreadyMapped(_)) => Ok(()),
        Err(_) => Err("failed to map executable .ex page"),
    }
}

unsafe fn active_offset_page_table(hhdm_offset: VirtAddr) -> OffsetPageTable<'static> {
    let (level_4_frame, _) = Cr3::read();
    let phys = level_4_frame.start_address();
    let virt = hhdm_offset + phys.as_u64();
    let l4_table: &'static mut PageTable = &mut *(virt.as_mut_ptr());
    OffsetPageTable::new(l4_table, hhdm_offset)
}
