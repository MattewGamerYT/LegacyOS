#![no_std]

//! LegacyOS PC Speaker / PIT Channel 2 Audio Synthesizer Driver (`drv_pcspkr.kl`).

pub const PIT_BASE_HZ: u32 = 1_193_182;
pub const PIT_CMD_PORT: u16 = 0x43;
pub const PIT_CH2_DATA_PORT: u16 = 0x42;
pub const PPI_SPEAKER_PORT: u16 = 0x61;

pub fn pit_divisor_for_hz(freq_hz: u32) -> u16 {
    let clamped = freq_hz.clamp(20, 20_000);
    (PIT_BASE_HZ / clamped).clamp(1, 0xFFFF) as u16
}

#[no_mangle]
pub extern "C" fn drv_pcspkr_divisor(freq_hz: u32) -> u16 {
    pit_divisor_for_hz(freq_hz)
}
