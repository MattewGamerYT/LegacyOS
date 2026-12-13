#![no_std]

//! LegacyOS CMOS MC146818 Real-Time Clock & Timer Calibration Driver (`drv_rtc.kl`).

pub const CMOS_ADDR_PORT: u16 = 0x70;
pub const CMOS_DATA_PORT: u16 = 0x71;

pub const RTC_REG_SECONDS: u8 = 0x00;
pub const RTC_REG_MINUTES: u8 = 0x02;
pub const RTC_REG_HOURS: u8 = 0x04;
pub const RTC_REG_DAY: u8 = 0x07;
pub const RTC_REG_MONTH: u8 = 0x08;
pub const RTC_REG_YEAR: u8 = 0x09;
pub const RTC_REG_STATUS_A: u8 = 0x0A;
pub const RTC_REG_STATUS_B: u8 = 0x0B;

#[inline(always)]
pub const fn bcd_to_bin(bcd: u8) -> u8 {
    (bcd & 0x0F) + ((bcd >> 4) * 10)
}

#[inline(always)]
pub const fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[no_mangle]
pub extern "C" fn drv_rtc_abi_version() -> u32 {
    0x0001_0000
}
