use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use legacy_drv_pcspkr::{pit_divisor_for_hz, PIT_CH2_DATA_PORT, PIT_CMD_PORT, PPI_SPEAKER_PORT};
use legacy_drv_ps2::{decode_intellimouse_packet, decode_mouse_packet};
use spin::Lazy;
use spin::Mutex;
use x86_64::instructions::port::Port;
use x86_64::registers::model_specific::{Efer, EferFlags, LStar, Msr, SFMask, Star};
use x86_64::registers::rflags::RFlags;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable, SegmentSelector};
use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};
use x86_64::structures::tss::TaskStateSegment;
use x86_64::VirtAddr;

static LAPIC_MODE: AtomicU8 = AtomicU8::new(0); // 0=none, 1=xAPIC MMIO, 2=x2APIC MSR
static LAPIC_MMIO_VIRT: AtomicUsize = AtomicUsize::new(0);

pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;
pub const PIC1_OFFSET: u8 = 0x20;
pub const PIC2_OFFSET: u8 = 0x28;

pub const KEY_UP: u8 = 0x80;
pub const KEY_DOWN: u8 = 0x81;
pub const KEY_LEFT: u8 = 0x82;
pub const KEY_RIGHT: u8 = 0x83;
pub const KEY_ESC: u8 = 0x1B;
pub const KEY_CTRL_C: u8 = 0x03;
pub const KEY_CTRL_L: u8 = 0x0C;
pub const KEY_CTRL_S: u8 = 0x13;
pub const KEY_CTRL_X: u8 = 0x18;
pub const KEY_TAB: u8 = b'\t';

pub static KERNEL_TICKS: AtomicU64 = AtomicU64::new(0);
static SHIFT_DOWN: AtomicBool = AtomicBool::new(false);
static CTRL_DOWN: AtomicBool = AtomicBool::new(false);
static CAPS_LOCK: AtomicBool = AtomicBool::new(false);
static EXTENDED_E0: AtomicBool = AtomicBool::new(false);

static KEY_BUFFER: Mutex<[u8; 128]> = Mutex::new([0; 128]);
static KEY_HEAD: AtomicU64 = AtomicU64::new(0);
static KEY_TAIL: AtomicU64 = AtomicU64::new(0);

/// Raw key event (set-1 scancode, press/release, extended flag, modifier snapshot).
/// Consumed by the WayLegacy compositor's seat; independent of the ASCII queue used by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawKeyEvent {
    pub scancode: u8,
    pub extended: bool,
    pub pressed: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub caps: bool,
}

const RAW_QUEUE_LEN: usize = 256;
static RAW_QUEUE: Mutex<[Option<RawKeyEvent>; RAW_QUEUE_LEN]> = Mutex::new([None; RAW_QUEUE_LEN]);
static RAW_HEAD: AtomicU64 = AtomicU64::new(0);
static RAW_TAIL: AtomicU64 = AtomicU64::new(0);
static ALT_DOWN: AtomicBool = AtomicBool::new(false);
static RAW_MODE: AtomicBool = AtomicBool::new(false);

/// While raw mode is on, the keyboard IRQ also feeds `RAW_QUEUE` and does NOT feed the ASCII queue.
pub fn set_raw_key_mode(on: bool) {
    RAW_MODE.store(on, Ordering::Release);
    RAW_HEAD.store(RAW_TAIL.load(Ordering::Acquire), Ordering::Release);
}

pub fn is_raw_key_mode() -> bool {
    RAW_MODE.load(Ordering::Acquire)
}

pub fn drain_input_buffers() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        KEY_HEAD.store(KEY_TAIL.load(Ordering::Acquire), Ordering::Release);
        RAW_HEAD.store(RAW_TAIL.load(Ordering::Acquire), Ordering::Release);
        EXTENDED_E0.store(false, Ordering::Release);
    });
    let _ = take_mouse_edges();
    let _ = take_mouse_delta();
    let _ = take_mouse_scroll();
}

pub fn pop_raw_key_event() -> Option<RawKeyEvent> {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let head = RAW_HEAD.load(Ordering::Acquire);
        let tail = RAW_TAIL.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let ev = RAW_QUEUE.lock()[(head % RAW_QUEUE_LEN as u64) as usize];
        RAW_HEAD.store(head + 1, Ordering::Release);
        ev
    })
}

fn push_raw_key_event(ev: RawKeyEvent) {
    let tail = RAW_TAIL.load(Ordering::Acquire);
    let head = RAW_HEAD.load(Ordering::Acquire);
    if tail - head < RAW_QUEUE_LEN as u64 {
        if let Some(mut q) = RAW_QUEUE.try_lock() {
            q[(tail % RAW_QUEUE_LEN as u64) as usize] = Some(ev);
            RAW_TAIL.store(tail + 1, Ordering::Release);
        }
    }
}

static MOUSE_X: AtomicI64 = AtomicI64::new(240);
static MOUSE_Y: AtomicI64 = AtomicI64::new(180);
static MOUSE_MAX_W: AtomicI64 = AtomicI64::new(1280);
static MOUSE_MAX_H: AtomicI64 = AtomicI64::new(800);
static MOUSE_BTNS: AtomicU8 = AtomicU8::new(0);
static MOUSE_PACKETS: AtomicU64 = AtomicU64::new(0);

static AUDIO_VOLUME: AtomicU8 = AtomicU8::new(80);
static AUDIO_MUTED: AtomicBool = AtomicBool::new(false);
static AUDIO_MODE: AtomicU8 = AtomicU8::new(0); // 0=Auto(HDA+AC97+PCSpkr), 1=HDA, 2=AC97, 3=PCSpkr

pub fn get_audio_volume() -> u8 {
    AUDIO_VOLUME.load(Ordering::Relaxed)
}

pub fn set_audio_volume(pct: u8) {
    AUDIO_VOLUME.store(pct.min(100), Ordering::Relaxed);
}

pub fn is_audio_muted() -> bool {
    AUDIO_MUTED.load(Ordering::Relaxed)
}

pub fn set_audio_muted(muted: bool) {
    AUDIO_MUTED.store(muted, Ordering::Relaxed);
}

pub fn get_audio_mode() -> u8 {
    AUDIO_MODE.load(Ordering::Relaxed)
}

pub fn set_audio_mode(mode: u8) {
    AUDIO_MODE.store(mode.min(3), Ordering::Relaxed);
}

pub fn detected_audio_hardware_label() -> &'static str {
    let devs = unsafe { crate::hal::scan_pci() };
    let mut has_hda = false;
    let mut has_ac97 = false;
    for d in &devs {
        if legacy_drv_hda::drv_hda_match(d.class_code, d.subclass) {
            has_hda = true;
        } else if legacy_drv_hda::drv_ac97_match(d.class_code, d.subclass) {
            has_ac97 = true;
        }
    }
    match (has_hda, has_ac97) {
        (true, true) => "Intel/AMD HDA + AC97 + PIT Speaker",
        (true, false) => "Intel/AMD HD Audio (CORB+BDL) + PIT",
        (false, true) => "ICH AC97 PCM DMA + PIT Speaker",
        (false, false) => "PIT Ch2 PC Speaker (0x61/0x42)",
    }
}

static TSS: Lazy<TaskStateSegment> = Lazy::new(|| {
    let mut tss = TaskStateSegment::new();
    tss.interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize] = {
        const STACK_SIZE: usize = 4096 * 8;
        static mut STACK: [u8; STACK_SIZE] = [0; STACK_SIZE];
        let stack_start = VirtAddr::from_ptr(&raw const STACK);
        stack_start + STACK_SIZE as u64
    };
    tss
});

struct Selectors {
    code_selector: SegmentSelector,
    data_selector: SegmentSelector,
    tss_selector: SegmentSelector,
    user_code_selector: SegmentSelector,
    user_data_selector: SegmentSelector,
}

static GDT: Lazy<(GlobalDescriptorTable, Selectors)> = Lazy::new(|| {
    let mut gdt = GlobalDescriptorTable::new();
    let code_selector = gdt.append(Descriptor::kernel_code_segment());
    let data_selector = gdt.append(Descriptor::kernel_data_segment());
    let tss_selector = gdt.append(Descriptor::tss_segment(&TSS));
    let user_data_selector = gdt.append(Descriptor::user_data_segment());
    let user_code_selector = gdt.append(Descriptor::user_code_segment());
    (
        gdt,
        Selectors {
            code_selector,
            data_selector,
            tss_selector,
            user_code_selector,
            user_data_selector,
        },
    )
});

static IDT: Lazy<InterruptDescriptorTable> = Lazy::new(|| {
    let mut idt = InterruptDescriptorTable::new();
    idt.divide_error.set_handler_fn(divide_error_handler);
    idt.debug.set_handler_fn(debug_handler);
    idt.non_maskable_interrupt.set_handler_fn(nmi_handler);
    idt.breakpoint.set_handler_fn(breakpoint_handler);
    idt.overflow.set_handler_fn(overflow_handler);
    idt.bound_range_exceeded.set_handler_fn(bound_range_handler);
    idt.invalid_opcode.set_handler_fn(invalid_opcode_handler);
    idt.device_not_available.set_handler_fn(device_not_available_handler);
    unsafe {
        idt.double_fault
            .set_handler_fn(double_fault_handler)
            .set_stack_index(DOUBLE_FAULT_IST_INDEX);
    }
    idt.invalid_tss.set_handler_fn(invalid_tss_handler);
    idt.segment_not_present.set_handler_fn(segment_not_present_handler);
    idt.stack_segment_fault.set_handler_fn(stack_segment_fault_handler);
    idt.general_protection_fault.set_handler_fn(gpf_handler);
    idt.page_fault.set_handler_fn(page_fault_handler);
    idt.x87_floating_point.set_handler_fn(x87_fp_handler);
    idt.alignment_check.set_handler_fn(alignment_check_handler);
    idt.machine_check.set_handler_fn(machine_check_handler);
    idt.simd_floating_point.set_handler_fn(simd_fp_handler);
    idt.virtualization.set_handler_fn(virtualization_handler);
    idt.security_exception.set_handler_fn(security_exception_handler);

    // Master PIC (0x20..=0x27)
    idt[PIC1_OFFSET].set_handler_fn(timer_interrupt_handler);
    idt[PIC1_OFFSET + 1].set_handler_fn(keyboard_interrupt_handler);
    for vec in (PIC1_OFFSET + 2)..(PIC1_OFFSET + 7) {
        idt[vec].set_handler_fn(pic1_unused_handler);
    }
    idt[PIC1_OFFSET + 7].set_handler_fn(pic1_irq7_spurious_handler);

    // Slave PIC (0x28..=0x2F)
    for vec in PIC2_OFFSET..(PIC2_OFFSET + 4) {
        idt[vec].set_handler_fn(pic2_unused_handler);
    }
    idt[PIC2_OFFSET + 4].set_handler_fn(mouse_interrupt_handler);
    for vec in (PIC2_OFFSET + 5)..(PIC2_OFFSET + 7) {
        idt[vec].set_handler_fn(pic2_unused_handler);
    }
    idt[PIC2_OFFSET + 7].set_handler_fn(pic2_irq15_spurious_handler);

    // Remaining hardware / LAPIC / UEFI leftover interrupt vectors (0x30..=0xFF)
    for vec in 0x30..=255u8 {
        idt[vec].set_handler_fn(catchall_vector_handler);
    }
    idt
});

#[inline(always)]
unsafe fn io_wait() {
    Port::<u8>::new(0x80).write(0);
}

unsafe fn enable_fpu_sse() {
    use x86_64::registers::control::{Cr0, Cr0Flags, Cr4, Cr4Flags};
    let mut cr0 = Cr0::read();
    cr0.remove(Cr0Flags::EMULATE_COPROCESSOR | Cr0Flags::TASK_SWITCHED);
    cr0.insert(Cr0Flags::MONITOR_COPROCESSOR);
    Cr0::write(cr0);
    let mut cr4 = Cr4::read();
    cr4.insert(Cr4Flags::OSFXSR | Cr4Flags::OSXMMEXCPT_ENABLE);
    Cr4::write(cr4);
}

unsafe fn quiesce_firmware_lapic() {
    let c1 = core::arch::x86_64::__cpuid(1);
    if (c1.edx & (1 << 9)) == 0 {
        return;
    }
    let apic_base = Msr::new(0x1B).read();
    if (apic_base & (1 << 11)) == 0 {
        return;
    }
    if (apic_base & (1 << 10)) != 0 {
        // x2APIC active: mask LVT Timer/Thermal/Perf/Error (preserve LINT0/LINT1 ExtINT/NMI).
        for msr_addr in [0x832u32, 0x833, 0x834, 0x837] {
            let mut msr = Msr::new(msr_addr);
            let v = msr.read();
            msr.write(v | (1 << 16));
        }
        Msr::new(0x80B).write(0);
        LAPIC_MODE.store(2, Ordering::Release);
    } else {
        let phys = apic_base & 0xFFFF_F000;
        if let Some(virt) = crate::mem::map_mmio_pages(phys, 1) {
            LAPIC_MMIO_VIRT.store(virt as usize, Ordering::Release);
            LAPIC_MODE.store(1, Ordering::Release);
            for off in [0x320usize, 0x330, 0x340, 0x370] {
                let ptr = virt.add(off) as *mut u32;
                let v = core::ptr::read_volatile(ptr);
                core::ptr::write_volatile(ptr, v | (1 << 16));
            }
            // Acknowledge any pending UEFI APIC interrupt in ISR.
            core::ptr::write_volatile(virt.add(0x0B0) as *mut u32, 0);
        }
    }
}

pub fn init_cpu() {
    use x86_64::instructions::segmentation::{Segment, CS, DS, ES, FS, GS, SS};
    use x86_64::instructions::tables::load_tss;

    x86_64::instructions::interrupts::disable();
    unsafe { enable_fpu_sse(); }

    GDT.0.load();
    unsafe {
        CS::set_reg(GDT.1.code_selector);
        DS::set_reg(GDT.1.data_selector);
        ES::set_reg(GDT.1.data_selector);
        SS::set_reg(GDT.1.data_selector);
        FS::set_reg(SegmentSelector(0));
        GS::set_reg(SegmentSelector(0));
        load_tss(GDT.1.tss_selector);
    }
    IDT.load();

    unsafe {
        quiesce_firmware_lapic();
        init_pic_8259();
        init_pit_100hz();
        init_ps2_mouse();
        init_syscall_msrs();
        // Flush any latched PIC EOIs after PS/2 probe and before setting IF=1.
        Port::<u8>::new(0xA0).write(0x20);
        io_wait();
        Port::<u8>::new(0x20).write(0x20);
        io_wait();
        let mut status = Port::<u8>::new(0x64);
        let mut data = Port::<u8>::new(0x60);
        for _ in 0..32 {
            if (status.read() & 0x01) == 0 {
                break;
            }
            let _ = data.read();
        }
    }
    x86_64::instructions::interrupts::enable();
}

unsafe fn init_pic_8259() {
    let mut cmd1 = Port::<u8>::new(0x20);
    let mut data1 = Port::<u8>::new(0x21);
    let mut cmd2 = Port::<u8>::new(0xA0);
    let mut data2 = Port::<u8>::new(0xA1);

    // Mask all lines first while reprogramming ICW1..ICW4 so fast LPC/eSPI bridges stay in sync.
    data1.write(0xFF);
    io_wait();
    data2.write(0xFF);
    io_wait();

    cmd1.write(0x11);
    io_wait();
    cmd2.write(0x11);
    io_wait();
    data1.write(PIC1_OFFSET);
    io_wait();
    data2.write(PIC2_OFFSET);
    io_wait();
    data1.write(4);
    io_wait();
    data2.write(2);
    io_wait();
    data1.write(0x01);
    io_wait();
    data2.write(0x01);
    io_wait();

    // Unmask IRQ0 (PIT), IRQ1 (PS/2 KB), IRQ2 (cascade), and IRQ12 (PS/2 mouse)
    data1.write(0b1111_1000);
    io_wait();
    data2.write(0b1110_1111);
    io_wait();
}

unsafe fn ps2_wait_write() -> bool {
    let mut status = Port::<u8>::new(0x64);
    for _ in 0..50_000 {
        if (status.read() & 0x02) == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn ps2_wait_read() -> bool {
    let mut status = Port::<u8>::new(0x64);
    for _ in 0..50_000 {
        if (status.read() & 0x01) != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn ps2_mouse_write(cmd: &mut Port<u8>, data: &mut Port<u8>, byte: u8) -> u8 {
    if ps2_wait_write() {
        cmd.write(0xD4);
        if ps2_wait_write() {
            data.write(byte);
            if ps2_wait_read() {
                return data.read(); // Usually 0xFA ACK
            }
        }
    }
    0
}

unsafe fn ps2_mouse_cmd_read_byte(cmd: &mut Port<u8>, data: &mut Port<u8>, byte: u8) -> Option<u8> {
    let ack = ps2_mouse_write(cmd, data, byte);
    if ack == 0xFA && ps2_wait_read() {
        Some(data.read())
    } else {
        None
    }
}

unsafe fn ps2_set_sample_rate(cmd: &mut Port<u8>, data: &mut Port<u8>, rate: u8) {
    let _ = ps2_mouse_write(cmd, data, 0xF3);
    let _ = ps2_mouse_write(cmd, data, rate);
}

unsafe fn ps2_drain_all(cmd: &mut Port<u8>, data: &mut Port<u8>) {
    for _ in 0..32 {
        if (cmd.read() & 0x01) == 0 {
            break;
        }
        let _ = data.read();
    }
}

unsafe fn init_ps2_mouse() {
    let mut cmd = Port::<u8>::new(0x64);
    let mut data = Port::<u8>::new(0x60);

    ps2_drain_all(&mut cmd, &mut data);

    if !ps2_wait_write() {
        return;
    }
    cmd.write(0xAE); // Explicitly enable PS/2 keyboard port 1

    if !ps2_wait_write() {
        return;
    }
    cmd.write(0xA8); // Enable PS/2 auxiliary mouse port 2

    if !ps2_wait_write() {
        return;
    }
    cmd.write(0x20);
    if ps2_wait_read() {
        let mut status = data.read();
        status |= 0x03; // Enable IRQ1 (keyboard) & IRQ12 (mouse)
        status &= !0x30; // Enable keyboard & mouse clocks
        if ps2_wait_write() {
            cmd.write(0x60);
            if ps2_wait_write() {
                data.write(status);
            }
        }
    }

    // Pause data reporting during probe so stray movement bytes don't collide with ID replies.
    let _ = ps2_mouse_write(&mut cmd, &mut data, 0xF5);
    ps2_drain_all(&mut cmd, &mut data);

    // Calibrate PS/2 mouse: defaults, 1:1 scaling, 4 counts/mm
    let _ = ps2_mouse_write(&mut cmd, &mut data, 0xF6);
    let _ = ps2_mouse_write(&mut cmd, &mut data, 0xE6);
    let _ = ps2_mouse_write(&mut cmd, &mut data, 0xE8);
    let _ = ps2_mouse_write(&mut cmd, &mut data, 0x02);

    // Microsoft IntelliMouse scroll-wheel activation sequence: sample rates 200 -> 100 -> 80, then 0xF2 Get ID.
    ps2_set_sample_rate(&mut cmd, &mut data, 200);
    ps2_set_sample_rate(&mut cmd, &mut data, 100);
    ps2_set_sample_rate(&mut cmd, &mut data, 80);
    let mut mouse_id = ps2_mouse_cmd_read_byte(&mut cmd, &mut data, 0xF2).unwrap_or(0);

    // Try IntelliMouse Explorer 5-button/4-bit wheel upgrade (200 -> 200 -> 80 -> ID 0x04) if 0x03 succeeded.
    if mouse_id == 0x03 {
        ps2_set_sample_rate(&mut cmd, &mut data, 200);
        ps2_set_sample_rate(&mut cmd, &mut data, 200);
        ps2_set_sample_rate(&mut cmd, &mut data, 80);
        if let Some(exp_id) = ps2_mouse_cmd_read_byte(&mut cmd, &mut data, 0xF2) {
            if exp_id == 0x04 {
                mouse_id = 0x04;
            }
        }
    }

    let pkt_len = if mouse_id == 0x03 || mouse_id == 0x04 { 4 } else { 3 };
    MOUSE_ID.store(mouse_id, Ordering::Relaxed);
    MOUSE_PACKET_LEN.store(pkt_len, Ordering::Relaxed);

    // Restore 100 Hz sample rate and enable data reporting.
    ps2_set_sample_rate(&mut cmd, &mut data, 100);
    let _ = ps2_mouse_write(&mut cmd, &mut data, 0xF4);

    // Drain any stray bytes so packet phase starts cleanly at 0
    ps2_drain_all(&mut cmd, &mut data);
}

unsafe fn init_pit_100hz() {
    let divisor: u16 = (1_193_182 / 100) as u16;
    Port::<u8>::new(0x43).write(0x36);
    Port::<u8>::new(0x40).write((divisor & 0xFF) as u8);
    Port::<u8>::new(0x40).write((divisor >> 8) as u8);
}

unsafe fn init_syscall_msrs() {
    Efer::update(|flags| {
        *flags |= EferFlags::SYSTEM_CALL_EXTENSIONS;
    });
    let _ = Star::write(
        GDT.1.user_code_selector,
        GDT.1.user_data_selector,
        GDT.1.code_selector,
        GDT.1.data_selector,
    );
    LStar::write(VirtAddr::from_ptr(syscall_entry_stub as *const ()));
    SFMask::write(RFlags::INTERRUPT_FLAG);
}

#[unsafe(naked)]
extern "C" fn syscall_entry_stub() {
    core::arch::naked_asm!("sysretq");
}

pub fn read_msr_summary() -> (u64, u64) {
    (Efer::read().bits(), LStar::read().as_u64())
}

pub fn play_pcspkr_beep(freq_hz: u32, duration_ms: u32) {
    let vol = AUDIO_VOLUME.load(Ordering::Relaxed);
    let muted = AUDIO_MUTED.load(Ordering::Relaxed);
    let mode = AUDIO_MODE.load(Ordering::Relaxed);

    if muted || vol == 0 {
        return;
    }

    let devs = unsafe { crate::hal::scan_pci() };
    let mut active_hda: Option<(*mut u8, usize, u64, u64)> = None;
    let mut active_ac97: Option<(u16, u64, u64)> = None;

    if mode == 0 || mode == 1 {
        for d in &devs {
            if legacy_drv_hda::drv_hda_match(d.class_code, d.subclass) && d.bar0_phys != 0 {
                unsafe { crate::hal::pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
                if let Some(bar0) = unsafe { crate::mem::map_mmio_pages(d.bar0_phys, 8) } {
                    if let (Some((cp, cv)), Some((pp, pv))) =
                        (crate::mem::alloc_dma_page(), crate::mem::alloc_dma_page())
                    {
                        if let Some(sd_off) = unsafe {
                            legacy_drv_hda::hda_start_tone(
                                bar0, cv, cp, pv, pp, freq_hz, vol, muted,
                            )
                        } {
                            active_hda = Some((bar0, sd_off, cp, pp));
                            break;
                        } else {
                            crate::mem::free_dma_page(cp);
                            crate::mem::free_dma_page(pp);
                        }
                    }
                }
            }
        }
    }

    if mode == 0 || mode == 2 {
        for d in &devs {
            if legacy_drv_hda::drv_ac97_match(d.class_code, d.subclass) {
                unsafe {
                    crate::hal::pci_enable_io_busmaster(d.bus, d.dev, d.func);
                    let nambar = crate::hal::pci_read_io_bar(d.bus, d.dev, d.func, 0x10);
                    let nabmbar = crate::hal::pci_read_io_bar(d.bus, d.dev, d.func, 0x14);
                    if nambar != 0 && nabmbar != 0 {
                        if let (Some((bp, bv)), Some((pp, pv))) =
                            (crate::mem::alloc_dma_page(), crate::mem::alloc_dma_page())
                        {
                            legacy_drv_hda::prepare_ac97_bdl_and_pcm(
                                bv, pv, pp, freq_hz, vol, muted,
                            );
                            // Reset mixer + unmute Master (0x02) & PCM Out (0x18)
                            Port::<u16>::new(nambar + 0x00).write(1);
                            let atten = (((100u16.saturating_sub(vol as u16)) * 31) / 100) as u16;
                            let vol_word = (atten << 8) | atten;
                            Port::<u16>::new(nambar + 0x02).write(vol_word);
                            Port::<u16>::new(nambar + 0x18).write(vol_word);
                            Port::<u16>::new(nambar + 0x2C).write(48_000);
                            // Reset & start PCM Out DMA (offset 0x10..0x1B)
                            Port::<u8>::new(nabmbar + 0x1B).write(0x02);
                            for _ in 0..5000 {
                                if (Port::<u8>::new(nabmbar + 0x1B).read() & 0x02) == 0 {
                                    break;
                                }
                            }
                            Port::<u32>::new(nabmbar + 0x10).write(bp as u32);
                            Port::<u8>::new(nabmbar + 0x15).write(31);
                            Port::<u8>::new(nabmbar + 0x1B).write(0x01);
                            active_ac97 = Some((nabmbar, bp, pp));
                            break;
                        }
                    }
                }
            }
        }
    }

    let use_pcspkr = mode == 0 || mode == 3;
    let div = pit_divisor_for_hz(freq_hz);
    unsafe {
        let mut ppi = Port::<u8>::new(PPI_SPEAKER_PORT);
        if use_pcspkr {
            Port::<u8>::new(PIT_CMD_PORT).write(0xB6);
            Port::<u8>::new(PIT_CH2_DATA_PORT).write((div & 0xFF) as u8);
            Port::<u8>::new(PIT_CH2_DATA_PORT).write((div >> 8) as u8);
            let orig = ppi.read();
            ppi.write(orig | 0x03);
        }

        let wait_ticks = ((duration_ms / 10) as u64).clamp(1, 3000);
        let start_ticks = KERNEL_TICKS.load(Ordering::Relaxed);
        let target = start_ticks + wait_ticks;
        let start_tsc = core::arch::x86_64::_rdtsc();
        // Safety TSC fallback (~2 GHz upper bound assumption * 1.5s/sec) so audio never hangs
        let max_tsc = (duration_ms as u64).clamp(10, 30_000) * 3_500_000;
        while KERNEL_TICKS.load(Ordering::Relaxed) < target {
            if let Some(ev) = pop_key_event() {
                if ev == KEY_ESC || ev == KEY_CTRL_C {
                    break;
                }
            }
            if core::arch::x86_64::_rdtsc().saturating_sub(start_tsc) >= max_tsc {
                break;
            }
            if x86_64::instructions::interrupts::are_enabled() {
                x86_64::instructions::hlt();
            } else {
                core::hint::spin_loop();
            }
        }

        if use_pcspkr {
            let after = ppi.read();
            ppi.write(after & !0x03);
        }
    }

    if let Some((bar0, sd_off, cp, pp)) = active_hda {
        unsafe { legacy_drv_hda::hda_stop_stream(bar0, sd_off) };
        crate::mem::free_dma_page(cp);
        crate::mem::free_dma_page(pp);
    }
    if let Some((nabmbar, bp, pp)) = active_ac97 {
        unsafe { Port::<u8>::new(nabmbar + 0x1B).write(0x00) };
        crate::mem::free_dma_page(bp);
        crate::mem::free_dma_page(pp);
    }
}

pub fn play_boot_chime() {
    for &(hz, ms) in legacy_lib_audio::BOOT_CHIME {
        play_pcspkr_beep(hz, ms);
    }
}

pub fn mouse_snapshot() -> (i64, i64, u8, u64) {
    (
        MOUSE_X.load(Ordering::Relaxed),
        MOUSE_Y.load(Ordering::Relaxed),
        MOUSE_BTNS.load(Ordering::Relaxed),
        MOUSE_PACKETS.load(Ordering::Relaxed),
    )
}

pub fn clamp_mouse_bounds(max_w: i64, max_h: i64) {
    MOUSE_MAX_W.store(max_w.max(1), Ordering::Relaxed);
    MOUSE_MAX_H.store(max_h.max(1), Ordering::Relaxed);
    let x = MOUSE_X.load(Ordering::Relaxed).clamp(0, max_w.saturating_sub(1));
    let y = MOUSE_Y.load(Ordering::Relaxed).clamp(0, max_h.saturating_sub(1));
    MOUSE_X.store(x, Ordering::Relaxed);
    MOUSE_Y.store(y, Ordering::Relaxed);
}

pub fn pop_key_event() -> Option<u8> {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let head = KEY_HEAD.load(Ordering::Acquire);
        let tail = KEY_TAIL.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let ch = KEY_BUFFER.lock()[(head % 128) as usize];
        KEY_HEAD.store(head + 1, Ordering::Release);
        Some(ch)
    })
}

fn push_key_event(ch: u8) {
    let tail = KEY_TAIL.load(Ordering::Acquire);
    let head = KEY_HEAD.load(Ordering::Acquire);
    if tail - head < 128 {
        if let Some(mut buf) = KEY_BUFFER.try_lock() {
            buf[(tail % 128) as usize] = ch;
            KEY_TAIL.store(tail + 1, Ordering::Release);
        }
    }
}

extern "x86-interrupt" fn timer_interrupt_handler(_stack_frame: InterruptStackFrame) {
    KERNEL_TICKS.fetch_add(1, Ordering::Relaxed);
    unsafe {
        Port::<u8>::new(0x20).write(0x20);
    }
}

extern "x86-interrupt" fn keyboard_interrupt_handler(_stack_frame: InterruptStackFrame) {
    let sc = unsafe { Port::<u8>::new(0x60).read() };
    if RAW_MODE.load(Ordering::Acquire) {
        // Raw path for the compositor: track modifiers, emit press/release events.
        if sc == 0xE0 {
            EXTENDED_E0.store(true, Ordering::Release);
        } else {
            let ext = EXTENDED_E0.swap(false, Ordering::AcqRel);
            let pressed = (sc & 0x80) == 0;
            let code = sc & 0x7F;
            if !ext {
                match code {
                    0x2A | 0x36 => SHIFT_DOWN.store(pressed, Ordering::Release),
                    0x1D => CTRL_DOWN.store(pressed, Ordering::Release),
                    0x38 => ALT_DOWN.store(pressed, Ordering::Release),
                    0x3A if pressed => {
                        let prev = CAPS_LOCK.load(Ordering::Acquire);
                        CAPS_LOCK.store(!prev, Ordering::Release);
                    }
                    _ => {}
                }
            } else {
                match code {
                    0x1D => CTRL_DOWN.store(pressed, Ordering::Release),
                    0x38 => ALT_DOWN.store(pressed, Ordering::Release),
                    _ => {}
                }
            }
            push_raw_key_event(RawKeyEvent {
                scancode: code,
                extended: ext,
                pressed,
                shift: SHIFT_DOWN.load(Ordering::Acquire),
                ctrl: CTRL_DOWN.load(Ordering::Acquire),
                alt: ALT_DOWN.load(Ordering::Acquire),
                caps: CAPS_LOCK.load(Ordering::Acquire),
            });
        }
        unsafe {
            Port::<u8>::new(0x20).write(0x20);
        }
        return;
    }
    if sc == 0xE0 {
        EXTENDED_E0.store(true, Ordering::Release);
    } else if EXTENDED_E0.swap(false, Ordering::AcqRel) {
        match sc {
            0x1C => push_key_event(b'\n'),
            0x35 => push_key_event(b'/'),
            0x48 => push_key_event(KEY_UP),
            0x50 => push_key_event(KEY_DOWN),
            0x4B => push_key_event(KEY_LEFT),
            0x4D => push_key_event(KEY_RIGHT),
            _ => {}
        }
    } else {
        match sc {
            0x1D => CTRL_DOWN.store(true, Ordering::Release),
            0x9D => CTRL_DOWN.store(false, Ordering::Release),
            0x2A | 0x36 => SHIFT_DOWN.store(true, Ordering::Release),
            0xAA | 0xB6 => SHIFT_DOWN.store(false, Ordering::Release),
            0x3A => {
                let prev = CAPS_LOCK.load(Ordering::Acquire);
                CAPS_LOCK.store(!prev, Ordering::Release);
            }
            0x01 => push_key_event(KEY_ESC),
            0x0F => push_key_event(KEY_TAB),
            _ if sc < 0x80 => {
                let ctrl = CTRL_DOWN.load(Ordering::Acquire);
                if ctrl {
                    match sc {
                        0x2E => push_key_event(KEY_CTRL_C),
                        0x26 => push_key_event(KEY_CTRL_L),
                        0x1F => push_key_event(KEY_CTRL_S),
                        0x2D => push_key_event(KEY_CTRL_X),
                        _ => {}
                    }
                } else {
                    let shift = SHIFT_DOWN.load(Ordering::Acquire);
                    let caps = CAPS_LOCK.load(Ordering::Acquire);
                    if let Some(ch) = scancode_to_ascii(sc, shift, caps) {
                        push_key_event(ch);
                    }
                }
            }
            _ => {}
        }
    }
    unsafe {
        Port::<u8>::new(0x20).write(0x20);
    }
}

// Lock-free PS/2 mouse packet assembler. The IRQ handler is the only writer, so plain atomics
// are enough and no byte can be dropped by a contended lock (the old `try_lock` path silently
// lost bytes, which permanently misaligned the 3-byte frame and killed one axis).
/// Latched button edges (bit0..2 = left/right/middle). Set by the IRQ on every press/release so a
/// press+release that completes between two compositor frames is never lost.
static MOUSE_PRESS_EDGES: AtomicU8 = AtomicU8::new(0);
static MOUSE_RELEASE_EDGES: AtomicU8 = AtomicU8::new(0);

/// Returns and clears the (pressed, released) button edge masks since the last call.
pub fn take_mouse_edges() -> (u8, u8) {
    (MOUSE_PRESS_EDGES.swap(0, Ordering::AcqRel), MOUSE_RELEASE_EDGES.swap(0, Ordering::AcqRel))
}

/// Raw, unaccelerated pointer movement & wheel deltas accumulated by the IRQ since the compositor last looked.
static MOUSE_DX: AtomicI64 = AtomicI64::new(0);
static MOUSE_DY: AtomicI64 = AtomicI64::new(0);
static MOUSE_DZ: AtomicI64 = AtomicI64::new(0);

/// Returns and clears the raw (dx, dy) counts received since the last call. The compositor applies
/// its own speed/acceleration curve to these.
pub fn take_mouse_delta() -> (i64, i64) {
    (MOUSE_DX.swap(0, Ordering::AcqRel), MOUSE_DY.swap(0, Ordering::AcqRel))
}

/// Returns and clears the accumulated vertical scroll-wheel delta (+ = scroll down, - = scroll up).
pub fn take_mouse_scroll() -> i32 {
    MOUSE_DZ.swap(0, Ordering::AcqRel) as i32
}

/// Returns `(ps2_mouse_id, packet_bytes)` (`(0x03/0x04, 4)` when scroll wheel is active).
pub fn mouse_wheel_info() -> (u8, u8) {
    (MOUSE_ID.load(Ordering::Relaxed), MOUSE_PACKET_LEN.load(Ordering::Relaxed))
}

/// Overrides the integrated pointer position (used by the compositor after filtering).
pub fn set_mouse_position(x: i64, y: i64) {
    MOUSE_X.store(x, Ordering::Relaxed);
    MOUSE_Y.store(y, Ordering::Relaxed);
}

static MOUSE_ID: AtomicU8 = AtomicU8::new(0);
static MOUSE_PACKET_LEN: AtomicU8 = AtomicU8::new(3);
static MOUSE_B0: AtomicU8 = AtomicU8::new(0);
static MOUSE_B1: AtomicU8 = AtomicU8::new(0);
static MOUSE_B2: AtomicU8 = AtomicU8::new(0);
static MOUSE_PHASE: AtomicU8 = AtomicU8::new(0);
static MOUSE_LAST_BYTE_TICK: AtomicU64 = AtomicU64::new(0);

#[inline]
fn finish_mouse_packet(pkt: legacy_drv_ps2::Ps2MousePacket) {
    let mw = MOUSE_MAX_W.load(Ordering::Relaxed).saturating_sub(1).max(0);
    let mh = MOUSE_MAX_H.load(Ordering::Relaxed).saturating_sub(1).max(0);
    let nx = (MOUSE_X.load(Ordering::Relaxed) + pkt.dx as i64).clamp(0, mw);
    let ny = (MOUSE_Y.load(Ordering::Relaxed) + pkt.dy as i64).clamp(0, mh);
    MOUSE_X.store(nx, Ordering::Relaxed);
    MOUSE_Y.store(ny, Ordering::Relaxed);
    MOUSE_DX.fetch_add(pkt.dx as i64, Ordering::Relaxed);
    MOUSE_DY.fetch_add(pkt.dy as i64, Ordering::Relaxed);
    if pkt.dz != 0 {
        MOUSE_DZ.fetch_add(pkt.dz as i64, Ordering::Relaxed);
    }
    let btns = (pkt.left as u8) | ((pkt.right as u8) << 1) | ((pkt.middle as u8) << 2);
    let prev = MOUSE_BTNS.swap(btns, Ordering::Relaxed);
    MOUSE_PRESS_EDGES.fetch_or(btns & !prev, Ordering::AcqRel);
    MOUSE_RELEASE_EDGES.fetch_or(prev & !btns, Ordering::AcqRel);
    MOUSE_PACKETS.fetch_add(1, Ordering::Relaxed);
}

extern "x86-interrupt" fn mouse_interrupt_handler(_stack_frame: InterruptStackFrame) {
    let byte = unsafe { Port::<u8>::new(0x60).read() };
    let now = KERNEL_TICKS.load(Ordering::Relaxed);
    let mut phase = MOUSE_PHASE.load(Ordering::Relaxed);
    // A gap of >3 ticks (30 ms) inside a frame means we lost sync: restart the frame.
    if phase != 0 && now.wrapping_sub(MOUSE_LAST_BYTE_TICK.load(Ordering::Relaxed)) > 3 {
        phase = 0;
    }
    MOUSE_LAST_BYTE_TICK.store(now, Ordering::Relaxed);
    let pkt_len = MOUSE_PACKET_LEN.load(Ordering::Relaxed);
    match phase {
        0 => {
            // Byte 0 always has bit 3 set; reject anything else so we re-align on the next byte.
            if (byte & 0x08) != 0 {
                MOUSE_B0.store(byte, Ordering::Relaxed);
                MOUSE_PHASE.store(1, Ordering::Relaxed);
            }
        }
        1 => {
            MOUSE_B1.store(byte, Ordering::Relaxed);
            MOUSE_PHASE.store(2, Ordering::Relaxed);
        }
        2 => {
            if pkt_len == 4 {
                MOUSE_B2.store(byte, Ordering::Relaxed);
                MOUSE_PHASE.store(3, Ordering::Relaxed);
            } else {
                MOUSE_PHASE.store(0, Ordering::Relaxed);
                let frame = [MOUSE_B0.load(Ordering::Relaxed), MOUSE_B1.load(Ordering::Relaxed), byte];
                #[cfg(feature = "mousedebug")]
                crate::serial::_print(format_args!("[mouse] {:02x} {:02x} {:02x}\n", frame[0], frame[1], frame[2]));
                if let Some(pkt) = decode_mouse_packet(frame) {
                    finish_mouse_packet(pkt);
                }
            }
        }
        _ => {
            MOUSE_PHASE.store(0, Ordering::Relaxed);
            let frame = [
                MOUSE_B0.load(Ordering::Relaxed),
                MOUSE_B1.load(Ordering::Relaxed),
                MOUSE_B2.load(Ordering::Relaxed),
                byte,
            ];
            #[cfg(feature = "mousedebug")]
            crate::serial::_print(format_args!("[mouse] {:02x} {:02x} {:02x} {:02x}\n", frame[0], frame[1], frame[2], frame[3]));
            let five_btn = MOUSE_ID.load(Ordering::Relaxed) == 0x04;
            if let Some(pkt) = decode_intellimouse_packet(frame, five_btn) {
                finish_mouse_packet(pkt);
            }
        }
    }
    unsafe {
        Port::<u8>::new(0xA0).write(0x20);
        Port::<u8>::new(0x20).write(0x20);
    }
}

pub const KEYMAPS: &[(&str, &str)] = &[
    ("us", "US English (QWERTY)"),
    ("it", "Italian (QWERTY)"),
    ("uk", "UK English (ISO)"),
    ("de", "German (QWERTZ)"),
    ("fr", "French (AZERTY)"),
];

static KEYMAP_ID: AtomicU8 = AtomicU8::new(0);

pub fn set_keymap(code: &str) -> bool {
    let c = code.trim();
    let id = if c.eq_ignore_ascii_case("us") {
        0
    } else if c.eq_ignore_ascii_case("it") {
        1
    } else if c.eq_ignore_ascii_case("uk") {
        2
    } else if c.eq_ignore_ascii_case("de") {
        3
    } else if c.eq_ignore_ascii_case("fr") {
        4
    } else {
        return false;
    };
    KEYMAP_ID.store(id, Ordering::Relaxed);
    true
}

pub fn current_keymap() -> &'static str {
    match KEYMAP_ID.load(Ordering::Relaxed) {
        1 => "it",
        2 => "uk",
        3 => "de",
        4 => "fr",
        _ => "us",
    }
}

pub fn scancode_to_ascii(sc: u8, shift: bool, caps: bool) -> Option<u8> {
    let km = KEYMAP_ID.load(Ordering::Relaxed);
    let upper = shift ^ caps;
    let letter = |lower: u8, up: u8| Some(if upper { up } else { lower });
    match sc {
        0x0E => return Some(b'\x08'),
        0x1C => return Some(b'\n'),
        0x39 => return Some(b' '),
        _ => {}
    }
    match km {
        1 => {
            // Italian (QWERTY) ASCII subset
            match sc {
                0x02 => Some(if shift { b'!' } else { b'1' }),
                0x03 => Some(if shift { b'"' } else { b'2' }),
                0x04 => Some(if shift { b'#' } else { b'3' }),
                0x05 => Some(if shift { b'$' } else { b'4' }),
                0x06 => Some(if shift { b'%' } else { b'5' }),
                0x07 => Some(if shift { b'&' } else { b'6' }),
                0x08 => Some(if shift { b'/' } else { b'7' }),
                0x09 => Some(if shift { b'(' } else { b'8' }),
                0x0A => Some(if shift { b')' } else { b'9' }),
                0x0B => Some(if shift { b'=' } else { b'0' }),
                0x0C => Some(if shift { b'?' } else { b'\'' }),
                0x0D => Some(if shift { b'^' } else { b'~' }),
                0x1A => Some(if shift { b'{' } else { b'[' }),
                0x1B => Some(if shift { b'*' } else { b'+' }),
                0x27 => Some(if shift { b';' } else { b'@' }),
                0x28 => Some(if shift { b':' } else { b'#' }),
                0x29 => Some(if shift { b'|' } else { b'\\' }),
                0x2B => Some(if shift { b'}' } else { b']' }),
                0x33 => Some(if shift { b';' } else { b',' }),
                0x34 => Some(if shift { b':' } else { b'.' }),
                0x35 => Some(if shift { b'_' } else { b'-' }),
                0x56 => Some(if shift { b'>' } else { b'<' }),
                _ => decode_qwerty_letters_and_us_fallback(sc, shift, upper),
            }
        }
        2 => {
            // UK English (ISO)
            match sc {
                0x03 => Some(if shift { b'"' } else { b'2' }),
                0x04 => Some(if shift { b'#' } else { b'3' }),
                0x28 => Some(if shift { b'@' } else { b'\'' }),
                0x29 => Some(if shift { b'~' } else { b'`' }),
                0x2B => Some(if shift { b'~' } else { b'#' }),
                0x56 => Some(if shift { b'|' } else { b'\\' }),
                _ => decode_qwerty_letters_and_us_fallback(sc, shift, upper),
            }
        }
        3 => {
            // German (QWERTZ) ASCII subset
            match sc {
                0x03 => Some(if shift { b'"' } else { b'2' }),
                0x07 => Some(if shift { b'&' } else { b'6' }),
                0x08 => Some(if shift { b'/' } else { b'7' }),
                0x09 => Some(if shift { b'(' } else { b'8' }),
                0x0A => Some(if shift { b')' } else { b'9' }),
                0x0B => Some(if shift { b'=' } else { b'0' }),
                0x0C => Some(if shift { b'?' } else { b'-' }),
                0x0D => Some(if shift { b'`' } else { b'^' }),
                0x15 => letter(b'z', b'Z'),
                0x1A => Some(if shift { b'{' } else { b'[' }),
                0x1B => Some(if shift { b'*' } else { b'+' }),
                0x2B => Some(if shift { b'\'' } else { b'#' }),
                0x2C => letter(b'y', b'Y'),
                0x33 => Some(if shift { b';' } else { b',' }),
                0x34 => Some(if shift { b':' } else { b'.' }),
                0x35 => Some(if shift { b'_' } else { b'-' }),
                0x56 => Some(if shift { b'>' } else { b'<' }),
                _ => decode_qwerty_letters_and_us_fallback(sc, shift, upper),
            }
        }
        4 => {
            // French (AZERTY) ASCII subset
            match sc {
                0x02 => Some(if shift { b'1' } else { b'&' }),
                0x03 => Some(if shift { b'2' } else { b'~' }),
                0x04 => Some(if shift { b'3' } else { b'"' }),
                0x05 => Some(if shift { b'4' } else { b'\'' }),
                0x06 => Some(if shift { b'5' } else { b'(' }),
                0x07 => Some(if shift { b'6' } else { b'-' }),
                0x08 => Some(if shift { b'7' } else { b'`' }),
                0x09 => Some(if shift { b'8' } else { b'_' }),
                0x0A => Some(if shift { b'9' } else { b'^' }),
                0x0B => Some(if shift { b'0' } else { b'@' }),
                0x0C => Some(if shift { b'_' } else { b')' }),
                0x0D => Some(if shift { b'+' } else { b'=' }),
                0x10 => letter(b'a', b'A'),
                0x11 => letter(b'z', b'Z'),
                0x1A => Some(if shift { b'[' } else { b'^' }),
                0x1B => Some(if shift { b'*' } else { b'$' }),
                0x1E => letter(b'q', b'Q'),
                0x27 => letter(b'm', b'M'),
                0x28 => Some(if shift { b'%' } else { b'\'' }),
                0x2B => Some(if shift { b'|' } else { b'*' }),
                0x2C => letter(b'w', b'W'),
                0x32 => Some(if shift { b'?' } else { b',' }),
                0x33 => Some(if shift { b'.' } else { b';' }),
                0x34 => Some(if shift { b'/' } else { b':' }),
                0x35 => Some(if shift { b'+' } else { b'!' }),
                0x56 => Some(if shift { b'>' } else { b'<' }),
                _ => decode_qwerty_letters_and_us_fallback(sc, shift, upper),
            }
        }
        _ => decode_qwerty_letters_and_us_fallback(sc, shift, upper),
    }
}

fn decode_qwerty_letters_and_us_fallback(sc: u8, shift: bool, upper: bool) -> Option<u8> {
    let letter = |lower: u8, up: u8| Some(if upper { up } else { lower });
    match sc {
        0x02 => Some(if shift { b'!' } else { b'1' }),
        0x03 => Some(if shift { b'@' } else { b'2' }),
        0x04 => Some(if shift { b'#' } else { b'3' }),
        0x05 => Some(if shift { b'$' } else { b'4' }),
        0x06 => Some(if shift { b'%' } else { b'5' }),
        0x07 => Some(if shift { b'^' } else { b'6' }),
        0x08 => Some(if shift { b'&' } else { b'7' }),
        0x09 => Some(if shift { b'*' } else { b'8' }),
        0x0A => Some(if shift { b'(' } else { b'9' }),
        0x0B => Some(if shift { b')' } else { b'0' }),
        0x0C => Some(if shift { b'_' } else { b'-' }),
        0x0D => Some(if shift { b'+' } else { b'=' }),
        0x10 => letter(b'q', b'Q'),
        0x11 => letter(b'w', b'W'),
        0x12 => letter(b'e', b'E'),
        0x13 => letter(b'r', b'R'),
        0x14 => letter(b't', b'T'),
        0x15 => letter(b'y', b'Y'),
        0x16 => letter(b'u', b'U'),
        0x17 => letter(b'i', b'I'),
        0x18 => letter(b'o', b'O'),
        0x19 => letter(b'p', b'P'),
        0x1A => Some(if shift { b'{' } else { b'[' }),
        0x1B => Some(if shift { b'}' } else { b']' }),
        0x1E => letter(b'a', b'A'),
        0x1F => letter(b's', b'S'),
        0x20 => letter(b'd', b'D'),
        0x21 => letter(b'f', b'F'),
        0x22 => letter(b'g', b'G'),
        0x23 => letter(b'h', b'H'),
        0x24 => letter(b'j', b'J'),
        0x25 => letter(b'k', b'K'),
        0x26 => letter(b'l', b'L'),
        0x27 => Some(if shift { b':' } else { b';' }),
        0x28 => Some(if shift { b'"' } else { b'\'' }),
        0x29 => Some(if shift { b'~' } else { b'`' }),
        0x2B => Some(if shift { b'|' } else { b'\\' }),
        0x2C => letter(b'z', b'Z'),
        0x2D => letter(b'x', b'X'),
        0x2E => letter(b'c', b'C'),
        0x2F => letter(b'v', b'V'),
        0x30 => letter(b'b', b'B'),
        0x31 => letter(b'n', b'N'),
        0x32 => letter(b'm', b'M'),
        0x33 => Some(if shift { b'<' } else { b',' }),
        0x34 => Some(if shift { b'>' } else { b'.' }),
        0x35 => Some(if shift { b'?' } else { b'/' }),
        0x56 => Some(if shift { b'|' } else { b'\\' }),
        _ => None,
    }
}

pub fn reboot_8042() -> ! {
    unsafe {
        Port::<u8>::new(0x64).write(0xFE);
    }
    loop {
        x86_64::instructions::hlt();
    }
}

extern "x86-interrupt" fn pic1_unused_handler(_stack_frame: InterruptStackFrame) {
    unsafe { Port::<u8>::new(0x20).write(0x20); }
}

extern "x86-interrupt" fn pic1_irq7_spurious_handler(_stack_frame: InterruptStackFrame) {
    unsafe {
        let mut cmd = Port::<u8>::new(0x20);
        cmd.write(0x0B); // Read In-Service Register (ISR)
        if (cmd.read() & 0x80) != 0 {
            cmd.write(0x20);
        }
    }
}

extern "x86-interrupt" fn pic2_unused_handler(_stack_frame: InterruptStackFrame) {
    unsafe {
        Port::<u8>::new(0xA0).write(0x20);
        Port::<u8>::new(0x20).write(0x20);
    }
}

extern "x86-interrupt" fn pic2_irq15_spurious_handler(_stack_frame: InterruptStackFrame) {
    unsafe {
        let mut cmd2 = Port::<u8>::new(0xA0);
        cmd2.write(0x0B);
        if (cmd2.read() & 0x80) != 0 {
            cmd2.write(0x20);
        }
        Port::<u8>::new(0x20).write(0x20);
    }
}

extern "x86-interrupt" fn catchall_vector_handler(_stack_frame: InterruptStackFrame) {
    match LAPIC_MODE.load(Ordering::Acquire) {
        2 => unsafe { Msr::new(0x80B).write(0) },
        1 => {
            let base = LAPIC_MMIO_VIRT.load(Ordering::Acquire);
            if base != 0 {
                unsafe { core::ptr::write_volatile((base + 0x0B0) as *mut u32, 0) };
            }
        }
        _ => {}
    }
}

extern "x86-interrupt" fn divide_error_handler(stack_frame: InterruptStackFrame) {
    panic!("DIVIDE ERROR #DE at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn debug_handler(stack_frame: InterruptStackFrame) {
    crate::kprintln!("[EXC] #DB at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn nmi_handler(stack_frame: InterruptStackFrame) {
    crate::kprintln!("[EXC] #NMI at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn breakpoint_handler(stack_frame: InterruptStackFrame) {
    crate::kprintln!("[EXC] #BP at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn overflow_handler(stack_frame: InterruptStackFrame) {
    panic!("OVERFLOW #OF at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn bound_range_handler(stack_frame: InterruptStackFrame) {
    panic!("BOUND RANGE #BR at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn invalid_opcode_handler(stack_frame: InterruptStackFrame) {
    panic!("INVALID OPCODE #UD at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn device_not_available_handler(_stack_frame: InterruptStackFrame) {
    unsafe { enable_fpu_sse(); }
}

extern "x86-interrupt" fn double_fault_handler(
    stack_frame: InterruptStackFrame,
    _error_code: u64,
) -> ! {
    panic!("DOUBLE FAULT: {:#?}", stack_frame);
}

extern "x86-interrupt" fn invalid_tss_handler(stack_frame: InterruptStackFrame, error_code: u64) {
    panic!("INVALID TSS #TS err={} IP={:?}", error_code, stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn segment_not_present_handler(stack_frame: InterruptStackFrame, error_code: u64) {
    panic!("SEGMENT NOT PRESENT #NP err={} IP={:?}", error_code, stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn stack_segment_fault_handler(stack_frame: InterruptStackFrame, error_code: u64) {
    panic!("STACK SEGMENT #SS err={} IP={:?}", error_code, stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn page_fault_handler(
    stack_frame: InterruptStackFrame,
    error_code: PageFaultErrorCode,
) {
    use x86_64::registers::control::Cr2;
    panic!(
        "PAGE FAULT at {:?} ({:?}) IP={:?}",
        Cr2::read(),
        error_code,
        stack_frame.instruction_pointer
    );
}

extern "x86-interrupt" fn gpf_handler(stack_frame: InterruptStackFrame, error_code: u64) {
    panic!("GPF err={} IP={:?}", error_code, stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn x87_fp_handler(stack_frame: InterruptStackFrame) {
    panic!("x87 FP ERROR #MF at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn alignment_check_handler(stack_frame: InterruptStackFrame, error_code: u64) {
    panic!("ALIGNMENT CHECK #AC err={} IP={:?}", error_code, stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn machine_check_handler(stack_frame: InterruptStackFrame) -> ! {
    panic!("MACHINE CHECK #MC at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn simd_fp_handler(stack_frame: InterruptStackFrame) {
    panic!("SIMD FP #XM at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn virtualization_handler(stack_frame: InterruptStackFrame) {
    panic!("VIRTUALIZATION #VE at {:?}", stack_frame.instruction_pointer);
}

extern "x86-interrupt" fn security_exception_handler(stack_frame: InterruptStackFrame, error_code: u64) {
    panic!("SECURITY EXCEPTION #SX err={} IP={:?}", error_code, stack_frame.instruction_pointer);
}
