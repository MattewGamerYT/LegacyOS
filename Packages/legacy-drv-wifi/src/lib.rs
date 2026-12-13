#![no_std]

//! LegacyOS Wi-Fi adapter identification (`drv_wifi.kl`).
//!
//! Identifies PCI/PCIe 802.11 adapters by vendor/device ID and reports their *real* state.
//! Associating to an access point additionally needs the vendor's firmware image, an 802.11 MAC
//! layer and a WPA2/WPA3 supplicant. None of those exist in LegacyOS yet, so `state()` returns
//! `FirmwareRequired` rather than ever claiming a scan or a connection succeeded.

pub const VENDOR_INTEL: u16 = 0x8086;
pub const VENDOR_REALTEK: u16 = 0x10EC;
pub const VENDOR_ATHEROS: u16 = 0x168C;
pub const VENDOR_BROADCOM: u16 = 0x14E4;
pub const VENDOR_MEDIATEK: u16 = 0x14C3;
pub const VENDOR_RALINK: u16 = 0x1814;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiState {
    /// Chipset recognised; the vendor firmware image is not loaded, so the radio cannot be used.
    FirmwareRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WifiAdapter {
    pub vendor: u16,
    pub device: u16,
    pub family: &'static str,
    pub standard: &'static str,
    pub firmware_hint: &'static str,
}

/// PCI class 0x02 (network), subclass 0x80 (other) is how 802.11 NICs enumerate on most systems.
pub fn is_wireless_class(class: u8, subclass: u8) -> bool {
    class == 0x02 && subclass == 0x80
}

pub fn identify(vendor: u16, device: u16) -> WifiAdapter {
    let (family, standard, fw) = match vendor {
        VENDOR_INTEL => match device {
            0x2723 | 0x2725 | 0x4DF0 | 0x51F0 | 0x51F1 | 0x54F0 | 0x7A70 | 0x7E40 | 0x272B => ("Intel Wi-Fi 6/6E (AX200/AX201/AX210/AX211)", "802.11ax", "iwlwifi ucode (iwlwifi-*-*.ucode)"),
            0x24F3 | 0x24FD | 0x2526 | 0x31DC | 0x9DF0 | 0xA370 => ("Intel Wireless-AC (8265/9260/9560)", "802.11ac", "iwlwifi ucode"),
            0x08B1 | 0x08B2 | 0x095A | 0x095B | 0x3165 | 0x3166 => ("Intel Wireless 7260/7265/3165", "802.11ac", "iwlwifi ucode"),
            0x272E | 0x2727 | 0xE340 | 0xE440 => ("Intel Wi-Fi 7 (BE200/BE201)", "802.11be", "iwlwifi ucode"),
            _ => ("Intel Wireless adapter", "802.11", "iwlwifi ucode"),
        },
        VENDOR_REALTEK => match device {
            0x8821 | 0xB822 | 0xC821 | 0xC822 | 0xC82F | 0xC852 => ("Realtek RTL88xx 802.11ac/ax", "802.11ac/ax", "rtw88/rtw89 firmware"),
            0x8179 | 0x8176 | 0x8178 | 0x818B | 0x8188 | 0x8191 => ("Realtek RTL81xx 802.11n", "802.11n", "rtlwifi firmware"),
            _ => ("Realtek WLAN adapter", "802.11", "rtlwifi/rtw firmware"),
        },
        VENDOR_ATHEROS => match device {
            0x003C | 0x0032 | 0x0034 | 0x003E | 0x0042 | 0x0046 | 0x0050 => ("Qualcomm Atheros QCA9xxx/AR9xxx", "802.11n/ac", "ath9k/ath10k firmware"),
            0x1101 | 0x1103 | 0x1107 => ("Qualcomm WCN6855/WCN785x (ath11k/ath12k)", "802.11ax", "ath11k/ath12k firmware + board-2.bin"),
            _ => ("Qualcomm Atheros WLAN", "802.11", "ath firmware"),
        },
        VENDOR_BROADCOM => ("Broadcom BCM43xx WLAN", "802.11a/b/g/n/ac", "brcmfmac/b43 firmware"),
        VENDOR_MEDIATEK => ("MediaTek MT76xx/MT79xx Wi-Fi", "802.11ac/ax/be", "mt76 firmware"),
        VENDOR_RALINK => ("Ralink/MediaTek RT28xx/RT3xxx", "802.11n", "rt2800 firmware"),
        _ => ("PCI wireless LAN adapter", "802.11", "vendor firmware"),
    };
    WifiAdapter { vendor, device, family, standard, firmware_hint: fw }
}

pub fn state(_a: &WifiAdapter) -> WifiState {
    WifiState::FirmwareRequired
}

pub fn status_text(a: &WifiAdapter) -> &'static str {
    match state(a) {
        WifiState::FirmwareRequired => "Adapter detected, firmware not loaded: scanning and connecting are unavailable",
    }
}

#[no_mangle]
pub extern "C" fn drv_wifi_match(class: u8, subclass: u8) -> bool {
    is_wireless_class(class, subclass)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_match() {
        assert!(drv_wifi_match(0x02, 0x80));
        assert!(!drv_wifi_match(0x02, 0x00)); // Ethernet
        assert!(!drv_wifi_match(0x03, 0x80));
    }

    #[test]
    fn identification() {
        let a = identify(VENDOR_INTEL, 0x2723);
        assert_eq!(a.standard, "802.11ax");
        assert!(a.family.contains("AX200"));
        assert_eq!(identify(VENDOR_INTEL, 0x24FD).standard, "802.11ac");
        assert!(identify(VENDOR_REALTEK, 0xC822).firmware_hint.contains("rtw"));
        assert!(identify(0xDEAD, 1).family.contains("wireless"));
    }

    #[test]
    fn never_claims_connectivity() {
        for (v, d) in [(VENDOR_INTEL, 0x2723), (VENDOR_REALTEK, 0xC822), (VENDOR_ATHEROS, 0x003C), (VENDOR_BROADCOM, 0x43A0), (0, 0)] {
            let a = identify(v, d);
            assert_eq!(state(&a), WifiState::FirmwareRequired);
            assert!(status_text(&a).contains("unavailable"));
        }
    }
}
