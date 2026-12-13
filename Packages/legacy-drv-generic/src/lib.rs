#![no_std]

//! LegacyOS Generic x86_64 Hardware Fallback Driver (`drv_generic.kl`).
//! Provides universal class-based bindings when running on generic PCs outside
//! Oracle VirtualBox or bare-metal AMD platforms (GOP display, generic NIC, block, audio, USB).

pub const GENERIC_ABI_VERSION: u32 = 0x0001_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenericClassBinding {
    DisplayGopFallback,
    NetworkGeneric,
    StorageBlockFallback,
    AudioCodecFallback,
    UsbHostFallback,
    PciBridgeOrChipset,
    Unclassified,
}

pub fn classify_generic_pci(class_code: u8, subclass: u8) -> GenericClassBinding {
    match (class_code, subclass) {
        (0x03, _) => GenericClassBinding::DisplayGopFallback,
        (0x02, _) => GenericClassBinding::NetworkGeneric,
        (0x01, _) => GenericClassBinding::StorageBlockFallback,
        (0x04, _) => GenericClassBinding::AudioCodecFallback,
        (0x0C, 0x03) => GenericClassBinding::UsbHostFallback,
        (0x06, _) => GenericClassBinding::PciBridgeOrChipset,
        _ => GenericClassBinding::Unclassified,
    }
}

pub fn generic_binding_name(binding: GenericClassBinding) -> &'static str {
    match binding {
        GenericClassBinding::DisplayGopFallback => "generic-gop-fb",
        GenericClassBinding::NetworkGeneric => "generic-pci-nic",
        GenericClassBinding::StorageBlockFallback => "generic-block-io",
        GenericClassBinding::AudioCodecFallback => "generic-audio",
        GenericClassBinding::UsbHostFallback => "generic-usb-hci",
        GenericClassBinding::PciBridgeOrChipset => "generic-pci-bridge",
        GenericClassBinding::Unclassified => "generic-pci-dev",
    }
}

#[no_mangle]
pub extern "C" fn drv_generic_match(class_code: u8) -> bool {
    matches!(class_code, 0x01 | 0x02 | 0x03 | 0x04 | 0x06 | 0x0C)
}
