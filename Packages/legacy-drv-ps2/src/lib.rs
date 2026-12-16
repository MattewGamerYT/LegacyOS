#![no_std]

//! LegacyOS i8042 PS/2 Keyboard & Mouse HID Driver (`drv_ps2.kl`).
//! Decodes 3-byte PS/2 mouse packets (buttons, 9-bit signed X/Y deltas)
//! for VirtualBox & legacy PS/2 pointer hardware.

pub const PS2_DATA_PORT: u16 = 0x60;
pub const PS2_STATUS_PORT: u16 = 0x64;
pub const PS2_CMD_PORT: u16 = 0x64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ps2MousePacket {
    pub left: bool,
    pub right: bool,
    pub middle: bool,
    pub dx: i16,
    pub dy: i16,
    pub dz: i8,
}

/// Decodes a standard 3-byte PS/2 mouse report (`pkt[0]` must have bit 3 set).
pub fn decode_mouse_packet(pkt: [u8; 3]) -> Option<Ps2MousePacket> {
    if (pkt[0] & 0x08) == 0 {
        return None;
    }
    // Discard overflowed packets
    if (pkt[0] & 0xC0) != 0 {
        return None;
    }
    let dx = if (pkt[0] & 0x10) != 0 {
        (pkt[1] as i16) - 256
    } else {
        pkt[1] as i16
    };
    let dy = if (pkt[0] & 0x20) != 0 {
        (pkt[2] as i16) - 256
    } else {
        pkt[2] as i16
    };
    Some(Ps2MousePacket {
        left: (pkt[0] & 0x01) != 0,
        right: (pkt[0] & 0x02) != 0,
        middle: (pkt[0] & 0x04) != 0,
        dx,
        dy: -dy, // Invert PS/2 Cartesian Y to screen-down coordinates
        dz: 0,
    })
}

/// Decodes a 4-byte PS/2 IntelliMouse (`five_button = false`, ID `0x03`) or IntelliMouse Explorer
/// (`five_button = true`, ID `0x04`) packet including signed vertical wheel delta `dz` (+ = down).
pub fn decode_intellimouse_packet(pkt: [u8; 4], five_button: bool) -> Option<Ps2MousePacket> {
    let mut base = decode_mouse_packet([pkt[0], pkt[1], pkt[2]])?;
    base.dz = if five_button {
        // Explorer ID 0x04 stores a 4-bit two's-complement wheel delta in bits 3:0; bits 5:4 are X1/X2.
        let raw = (pkt[3] & 0x0F) as i8;
        if (raw & 0x08) != 0 { raw - 16 } else { raw }
    } else {
        pkt[3] as i8
    };
    Some(base)
}

#[no_mangle]
pub extern "C" fn drv_ps2_abi_version() -> u32 {
    0x0001_0000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_positive_x_and_y() {
        // status: bit3 set, no sign bits. dx=+10, dy(cartesian)=+5 => screen dy=-5
        let p = decode_mouse_packet([0x08, 10, 5]).unwrap();
        assert_eq!((p.dx, p.dy, p.dz), (10, -5, 0));
    }

    #[test]
    fn decodes_negative_x_and_y() {
        // x sign (0x10) and y sign (0x20): dx=-3, dy=-4 => screen dy=+4
        let p = decode_mouse_packet([0x08 | 0x10 | 0x20, 253, 252]).unwrap();
        assert_eq!((p.dx, p.dy), (-3, 4));
    }

    #[test]
    fn decodes_intellimouse_wheel_three_and_five_button() {
        let down = decode_intellimouse_packet([0x08, 0, 0, 1], false).unwrap();
        let up = decode_intellimouse_packet([0x08, 0, 0, 0xFF], false).unwrap();
        assert_eq!((down.dz, up.dz), (1, -1));

        // 5-button mode has extra button bits in upper nibble while wheel stays signed 4-bit.
        let exp_down = decode_intellimouse_packet([0x08, 2, 0, 0x12], true).unwrap();
        let exp_up = decode_intellimouse_packet([0x08, 0, 0, 0x2F], true).unwrap();
        assert_eq!((exp_down.dx, exp_down.dz, exp_up.dz), (2, 2, -1));
    }

    #[test]
    fn x_and_y_are_independent() {
        let only_x = decode_mouse_packet([0x08, 40, 0]).unwrap();
        assert_eq!((only_x.dx, only_x.dy), (40, 0));
        let only_y = decode_mouse_packet([0x08, 0, 40]).unwrap();
        assert_eq!((only_y.dx, only_y.dy), (0, -40));
    }

    #[test]
    fn buttons_decode() {
        let p = decode_mouse_packet([0x08 | 0x01 | 0x04, 0, 0]).unwrap();
        assert!(p.left && p.middle && !p.right);
    }

    #[test]
    fn rejects_bad_sync_and_overflow() {
        assert!(decode_mouse_packet([0x00, 1, 1]).is_none());
        assert!(decode_mouse_packet([0x08 | 0x40, 1, 1]).is_none());
        assert!(decode_mouse_packet([0x08 | 0x80, 1, 1]).is_none());
        assert!(decode_intellimouse_packet([0x00, 0, 0, 1], false).is_none());
    }
}
