#![no_std]

//! LegacyOS ACPI power-state helpers (`liblegacy_acpi.kl`).
//!
//! Everything needed to power the machine off through the firmware's own tables, as pure parsing
//! code: decode the FADT fields that matter, find the `_S5_` sleep-type values inside the DSDT's AML,
//! and compute the value to write to the PM1 control registers (ACPI specification 6.x, section 4.8
//! "ACPI Hardware Register Interface" and 7.3.4 "_Sx").

pub const ACPI_ABI_VERSION: u32 = 0x0001_0000;

/// `SLP_EN` bit of PM1x_CNT.
pub const SLP_EN: u16 = 1 << 13;
/// `SLP_TYP` field position in PM1x_CNT.
pub const SLP_TYP_SHIFT: u16 = 10;
/// `SCI_EN` bit of PM1x_CNT: set when the chipset is in ACPI mode.
pub const SCI_EN: u16 = 1;

/// Value to write to PM1x_CNT to enter the sleep state with type `slp_typ` (0..=7).
pub const fn sleep_command(slp_typ: u8) -> u16 {
    ((slp_typ as u16 & 7) << SLP_TYP_SHIFT) | SLP_EN
}

/// The fields of the Fixed ACPI Description Table that power control needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fadt {
    pub dsdt_phys: u64,
    pub smi_cmd: u32,
    pub acpi_enable: u8,
    pub pm1a_cnt: u32,
    pub pm1b_cnt: u32,
    /// `RESET_REG` I/O port, when the firmware offers one.
    pub reset_port: Option<u16>,
    pub reset_value: u8,
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// Parses a FADT given as the raw table bytes (header included).
pub fn parse_fadt(t: &[u8]) -> Option<Fadt> {
    if t.get(0..4)? != b"FACP" {
        return None;
    }
    let len = u32_at(t, 4)? as usize;
    if len < 76 || len > t.len() {
        return None;
    }
    let dsdt32 = u32_at(t, 40)? as u64;
    // X_DSDT (offset 140) supersedes DSDT when present and non-zero (revision 2+ tables, length >= 148).
    let dsdt = if len >= 148 { u64_at(t, 140).filter(|&x| x != 0).unwrap_or(dsdt32) } else { dsdt32 };
    let mut reset_port = None;
    let mut reset_value = 0;
    // RESET_REG is a Generic Address Structure at offset 116; address space 1 = system I/O.
    if len >= 129 && t[116] == 1 && t.get(128).copied().is_some() {
        if let Some(addr) = u64_at(t, 120) {
            if addr != 0 && addr <= 0xFFFF {
                reset_port = Some(addr as u16);
                reset_value = t[128];
            }
        }
    }
    Some(Fadt { dsdt_phys: dsdt, smi_cmd: u32_at(t, 48)?, acpi_enable: *t.get(52)?, pm1a_cnt: u32_at(t, 64)?, pm1b_cnt: u32_at(t, 68)?, reset_port, reset_value })
}

/// Sleep type values from the `_S5_` package: `(SLP_TYPa, SLP_TYPb)`.
pub type S5 = (u8, u8);

/// Reads one AML integer constant: ZeroOp, OneOp, BytePrefix (0x0A), WordPrefix (0x0B), DWordPrefix (0x0C).
/// Returns the value and the number of bytes consumed.
fn aml_integer(b: &[u8]) -> Option<(u32, usize)> {
    match *b.first()? {
        0x00 => Some((0, 1)),
        0x01 => Some((1, 1)),
        0xFF => Some((0xFFFF_FFFF, 1)), // OnesOp
        0x0A => Some((*b.get(1)? as u32, 2)),
        0x0B => Some((u16::from_le_bytes([*b.get(1)?, *b.get(2)?]) as u32, 3)),
        0x0C => Some((u32::from_le_bytes(b.get(1..5)?.try_into().ok()?), 5)),
        _ => None,
    }
}

/// Finds `_S5_` in the AML of a DSDT/SSDT and decodes its package.
///
/// The object looks like `NameOp(08) '_S5_' PackageOp(12) PkgLength NumElements Integer Integer ...`.
/// A name may be preceded by a root (`\`) or parent prefix, so the byte before `_S5_` is checked
/// for `08` directly or `08 5C`.
pub fn find_s5(aml: &[u8]) -> Option<S5> {
    let mut i = 0;
    while i + 4 <= aml.len() {
        if &aml[i..i + 4] == b"_S5_" {
            let named = (i >= 1 && aml[i - 1] == 0x08) || (i >= 2 && aml[i - 2] == 0x08 && aml[i - 1] == 0x5C);
            if named {
                if let Some(s5) = decode_s5_package(&aml[i + 4..]) {
                    return Some(s5);
                }
            }
        }
        i += 1;
    }
    None
}

fn decode_s5_package(b: &[u8]) -> Option<S5> {
    if *b.first()? != 0x12 {
        return None; // not a PackageOp
    }
    // PkgLength: the top two bits of the first byte give the number of *extra* length bytes.
    let extra = (*b.get(1)? >> 6) as usize;
    let mut p = 2 + extra;
    let elements = *b.get(p)?;
    if elements < 2 {
        return None;
    }
    p += 1;
    let (a, n) = aml_integer(b.get(p..)?)?;
    p += n;
    let (b2, _) = aml_integer(b.get(p..)?)?;
    if a > 7 || b2 > 7 {
        return None;
    }
    Some((a as u8, b2 as u8))
}

/// What to do to put the chipset in ACPI mode before using PM1 registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnableStep {
    /// `SCI_EN` is already set, nothing to do.
    AlreadyEnabled,
    /// Write `value` to the SMI command port, then wait for `SCI_EN`.
    WriteSmi { port: u16, value: u8 },
    /// No SMI command port: the platform is hardware-reduced / already in ACPI mode.
    NotRequired,
}

pub fn enable_step(f: &Fadt, pm1a_value: u16) -> EnableStep {
    if pm1a_value & SCI_EN != 0 {
        EnableStep::AlreadyEnabled
    } else if f.smi_cmd != 0 && f.acpi_enable != 0 && f.smi_cmd <= 0xFFFF {
        EnableStep::WriteSmi { port: f.smi_cmd as u16, value: f.acpi_enable }
    } else {
        EnableStep::NotRequired
    }
}

/// A complete plan for powering off: which ports to write and with what.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerOff {
    pub pm1a_port: u16,
    pub pm1a_value: u16,
    pub pm1b: Option<(u16, u16)>,
}

pub fn plan_poweroff(f: &Fadt, s5: S5) -> Option<PowerOff> {
    if f.pm1a_cnt == 0 || f.pm1a_cnt > 0xFFFF {
        return None;
    }
    let pm1b = if f.pm1b_cnt != 0 && f.pm1b_cnt <= 0xFFFF { Some((f.pm1b_cnt as u16, sleep_command(s5.1))) } else { None };
    Some(PowerOff { pm1a_port: f.pm1a_cnt as u16, pm1a_value: sleep_command(s5.0), pm1b })
}

#[no_mangle]
pub extern "C" fn acpi_abi_version() -> u32 {
    ACPI_ABI_VERSION
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests;
