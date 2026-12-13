#![no_std]

//! LegacyOS SMBus / ACPI Embedded Controller Driver (`drv_acpi_ec.kl`).
//! Supports Intel PIIX4 SMBus (8086:7113 in VirtualBox) & AMD FCH SMBus (1022:790B)
//! plus real I/O port probing of ACPI Embedded Controller (0x62 / 0x66).
//! Note: ACPI AML battery (_BST/_BIF) parsing is NOT implemented; this driver never
//! fabricates fake battery percentages.

pub const VENDOR_INTEL: u16 = 0x8086;
pub const DEV_PIIX4_PM_SMBUS: u16 = 0x7113;

pub const VENDOR_AMD: u16 = 0x1022;
pub const DEV_AMD_FCH_SMBUS: u16 = 0x790B;

pub const EC_PORT_DATA: u16 = 0x62;
pub const EC_PORT_CMD_STS: u16 = 0x66;

pub const EC_STS_OBF: u8 = 1 << 0;
pub const EC_STS_IBF: u8 = 1 << 1;
pub const EC_STS_BURST: u8 = 1 << 4;
pub const EC_STS_SCI_EVT: u8 = 1 << 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmbusChipset {
    IntelPiix4,
    AmdFch,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct EcStatusSnapshot {
    pub raw_status: u8,
    pub ec_present: bool,
    pub output_buffer_full: bool,
    pub input_buffer_full: bool,
    pub sci_pending: bool,
}

pub fn classify_smbus(vendor: u16, device: u16) -> SmbusChipset {
    match (vendor, device) {
        (VENDOR_INTEL, DEV_PIIX4_PM_SMBUS) => SmbusChipset::IntelPiix4,
        (VENDOR_AMD, DEV_AMD_FCH_SMBUS) => SmbusChipset::AmdFch,
        _ => SmbusChipset::Unknown,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PowerHardwareStatus {
    pub ec_present: bool,
    pub ec_raw_status: u8,
    pub output_buffer_full: bool,
    pub input_buffer_full: bool,
    pub sci_pending: bool,
    pub is_vm: bool,
    pub battery_pct: Option<u8>,
    pub ac_online: Option<bool>,
    pub charging: Option<bool>,
    pub detail: &'static str,
}

pub fn decode_ec_status(raw_status: u8) -> EcStatusSnapshot {
    // 0xFF typically means floating I/O bus (no hardware EC controller, common in VMs/desktops)
    let ec_present = raw_status != 0xFF;
    EcStatusSnapshot {
        raw_status,
        ec_present,
        output_buffer_full: ec_present && (raw_status & EC_STS_OBF) != 0,
        input_buffer_full: ec_present && (raw_status & EC_STS_IBF) != 0,
        sci_pending: ec_present && (raw_status & EC_STS_SCI_EVT) != 0,
    }
}

pub fn probe_power_hardware(raw_ec_status: u8, is_vm: bool) -> PowerHardwareStatus {
    let snap = decode_ec_status(raw_ec_status);
    let detail = if is_vm {
        "VM virtual power (ACPI AML battery telemetry NOT IMPLEMENTED)"
    } else if !snap.ec_present {
        "EC port 0x66 floating (0xFF) - no battery EC / desktop PSU"
    } else {
        "ACPI EC (0x62/0x66) responding; AML _BST battery read NOT IMPLEMENTED"
    };
    PowerHardwareStatus {
        ec_present: snap.ec_present,
        ec_raw_status: snap.raw_status,
        output_buffer_full: snap.output_buffer_full,
        input_buffer_full: snap.input_buffer_full,
        sci_pending: snap.sci_pending,
        is_vm,
        battery_pct: None,
        ac_online: if is_vm { Some(true) } else { None },
        charging: None,
        detail,
    }
}

#[no_mangle]
pub extern "C" fn drv_smbus_match(vendor: u16, device: u16) -> bool {
    classify_smbus(vendor, device) != SmbusChipset::Unknown
}
