#![no_std]

//! LegacyOS Bluetooth HCI driver core (`drv_bluetooth.kl`).
//!
//! Implements the Bluetooth Core Specification HCI packet layer (commands, events, ACL headers),
//! the standard HCI commands needed to bring up a controller and run inquiry, and the USB
//! Bluetooth class match (class 0xE0, subclass 0x01, protocol 0x01). Transport I/O is supplied by
//! the USB stack, so this crate builds/decodes real HCI bytes and does not simulate a controller.

pub const BT_ABI_VERSION: u32 = 0x0001_0000;

pub const USB_CLASS_WIRELESS: u8 = 0xE0;
pub const USB_SUBCLASS_RF: u8 = 0x01;
pub const USB_PROTOCOL_BLUETOOTH: u8 = 0x01;

pub const HCI_COMMAND_PKT: u8 = 0x01;
pub const HCI_ACL_PKT: u8 = 0x02;
pub const HCI_EVENT_PKT: u8 = 0x04;

/// Opcode = (OGF << 10) | OCF.
pub const fn opcode(ogf: u16, ocf: u16) -> u16 {
    (ogf << 10) | (ocf & 0x03FF)
}

pub const OP_RESET: u16 = opcode(0x03, 0x0003);
pub const OP_READ_BD_ADDR: u16 = opcode(0x04, 0x0009);
pub const OP_READ_LOCAL_VERSION: u16 = opcode(0x04, 0x0001);
pub const OP_READ_BUFFER_SIZE: u16 = opcode(0x04, 0x0005);
pub const OP_SET_EVENT_MASK: u16 = opcode(0x03, 0x0001);
pub const OP_WRITE_SCAN_ENABLE: u16 = opcode(0x03, 0x001A);
pub const OP_INQUIRY: u16 = opcode(0x01, 0x0001);
pub const OP_INQUIRY_CANCEL: u16 = opcode(0x01, 0x0002);
pub const OP_LE_SET_SCAN_PARAMS: u16 = opcode(0x08, 0x000B);
pub const OP_LE_SET_SCAN_ENABLE: u16 = opcode(0x08, 0x000C);

pub const EVT_INQUIRY_COMPLETE: u8 = 0x01;
pub const EVT_INQUIRY_RESULT: u8 = 0x02;
pub const EVT_COMMAND_COMPLETE: u8 = 0x0E;
pub const EVT_COMMAND_STATUS: u8 = 0x0F;
pub const EVT_LE_META: u8 = 0x3E;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum HciError {
    BufferTooSmall,
    Truncated,
    BadPacketType,
    LengthMismatch,
}

/// Encodes an HCI command packet (with the leading UART/USB-bulk packet indicator when `indicator`).
pub fn encode_command(out: &mut [u8], op: u16, params: &[u8], indicator: bool) -> Result<usize, HciError> {
    if params.len() > 255 {
        return Err(HciError::LengthMismatch);
    }
    let n = indicator as usize + 3 + params.len();
    if out.len() < n {
        return Err(HciError::BufferTooSmall);
    }
    let mut i = 0;
    if indicator {
        out[0] = HCI_COMMAND_PKT;
        i = 1;
    }
    out[i..i + 2].copy_from_slice(&op.to_le_bytes());
    out[i + 2] = params.len() as u8;
    out[i + 3..n].copy_from_slice(params);
    Ok(n)
}

pub fn encode_reset(out: &mut [u8]) -> Result<usize, HciError> {
    encode_command(out, OP_RESET, &[], true)
}

/// Inquiry with the General Inquiry Access Code (GIAC 0x9E8B33), `length` in units of 1.28 s.
pub fn encode_inquiry(out: &mut [u8], length: u8, max_responses: u8) -> Result<usize, HciError> {
    encode_command(out, OP_INQUIRY, &[0x33, 0x8B, 0x9E, length, max_responses], true)
}

pub fn encode_write_scan_enable(out: &mut [u8], inquiry_scan: bool, page_scan: bool) -> Result<usize, HciError> {
    encode_command(out, OP_WRITE_SCAN_ENABLE, &[(inquiry_scan as u8) | ((page_scan as u8) << 1)], true)
}

pub fn encode_le_scan_enable(out: &mut [u8], enable: bool, filter_duplicates: bool) -> Result<usize, HciError> {
    encode_command(out, OP_LE_SET_SCAN_ENABLE, &[enable as u8, filter_duplicates as u8], true)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Event<'a> {
    pub code: u8,
    pub params: &'a [u8],
}

/// Decodes an HCI event packet. Accepts the optional leading 0x04 indicator.
pub fn decode_event(buf: &[u8]) -> Result<Event<'_>, HciError> {
    let b = match buf.first() {
        Some(&HCI_EVENT_PKT) => &buf[1..],
        Some(_) if buf.len() >= 2 && buf[0] != HCI_COMMAND_PKT && buf[0] != HCI_ACL_PKT => buf,
        Some(_) => return Err(HciError::BadPacketType),
        None => return Err(HciError::Truncated),
    };
    if b.len() < 2 {
        return Err(HciError::Truncated);
    }
    let plen = b[1] as usize;
    if b.len() < 2 + plen {
        return Err(HciError::Truncated);
    }
    if b.len() != 2 + plen {
        return Err(HciError::LengthMismatch);
    }
    Ok(Event { code: b[0], params: &b[2..] })
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct CommandComplete<'a> {
    pub num_packets: u8,
    pub opcode: u16,
    pub status: u8,
    pub return_params: &'a [u8],
}

pub fn parse_command_complete<'a>(e: &Event<'a>) -> Result<CommandComplete<'a>, HciError> {
    if e.code != EVT_COMMAND_COMPLETE || e.params.len() < 4 {
        return Err(HciError::Truncated);
    }
    Ok(CommandComplete { num_packets: e.params[0], opcode: u16::from_le_bytes([e.params[1], e.params[2]]), status: e.params[3], return_params: &e.params[4..] })
}

/// BD_ADDR comes back little-endian over HCI; this returns it in display order.
pub fn parse_bd_addr(cc: &CommandComplete<'_>) -> Option<[u8; 6]> {
    if cc.opcode != OP_READ_BD_ADDR || cc.status != 0 || cc.return_params.len() < 6 {
        return None;
    }
    let p = cc.return_params;
    Some([p[5], p[4], p[3], p[2], p[1], p[0]])
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct InquiryResult {
    pub bd_addr: [u8; 6],
    pub class_of_device: u32,
    pub clock_offset: u16,
}

/// Parses an Inquiry Result event (0x02) with one or more responses.
pub fn parse_inquiry_results<'a>(e: &Event<'a>, out: &mut [InquiryResult]) -> Result<usize, HciError> {
    if e.code != EVT_INQUIRY_RESULT || e.params.is_empty() {
        return Err(HciError::Truncated);
    }
    let n = e.params[0] as usize;
    let body = &e.params[1..];
    if body.len() < n * 14 {
        return Err(HciError::Truncated);
    }
    let mut written = 0;
    for i in 0..n.min(out.len()) {
        let r = &body[i * 14..(i + 1) * 14];
        out[i] = InquiryResult {
            bd_addr: [r[5], r[4], r[3], r[2], r[1], r[0]],
            class_of_device: r[9] as u32 | ((r[10] as u32) << 8) | ((r[11] as u32) << 16),
            clock_offset: u16::from_le_bytes([r[12], r[13]]),
        };
        written += 1;
    }
    Ok(written)
}

/// Major device class from the 24-bit Class of Device.
pub fn major_device_class(cod: u32) -> &'static str {
    match (cod >> 8) & 0x1F {
        1 => "Computer",
        2 => "Phone",
        3 => "LAN/Network access point",
        4 => "Audio/Video",
        5 => "Peripheral (keyboard/mouse)",
        6 => "Imaging",
        7 => "Wearable",
        8 => "Toy",
        9 => "Health",
        _ => "Uncategorized",
    }
}

#[no_mangle]
pub extern "C" fn drv_bluetooth_match(class: u8, subclass: u8, protocol: u8) -> bool {
    class == USB_CLASS_WIRELESS && subclass == USB_SUBCLASS_RF && protocol == USB_PROTOCOL_BLUETOOTH
}

#[no_mangle]
pub extern "C" fn bt_abi_version() -> u32 {
    BT_ABI_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opcodes_match_spec() {
        assert_eq!(OP_RESET, 0x0C03);
        assert_eq!(OP_READ_BD_ADDR, 0x1009);
        assert_eq!(OP_INQUIRY, 0x0401);
        assert_eq!(OP_LE_SET_SCAN_ENABLE, 0x200C);
        assert_eq!(OP_WRITE_SCAN_ENABLE, 0x0C1A);
    }

    #[test]
    fn command_encoding() {
        let mut b = [0u8; 16];
        let n = encode_reset(&mut b).unwrap();
        assert_eq!(&b[..n], &[0x01, 0x03, 0x0C, 0x00]);
        let n = encode_inquiry(&mut b, 8, 0).unwrap();
        assert_eq!(&b[..n], &[0x01, 0x01, 0x04, 0x05, 0x33, 0x8B, 0x9E, 8, 0]);
        let n = encode_write_scan_enable(&mut b, true, true).unwrap();
        assert_eq!(&b[..n], &[0x01, 0x1A, 0x0C, 0x01, 0x03]);
        assert_eq!(encode_command(&mut b[..2], OP_RESET, &[], true), Err(HciError::BufferTooSmall));
    }

    #[test]
    fn command_complete_and_bdaddr() {
        // Event: Command Complete for Read BD_ADDR, status 0, address 00:1A:7D:DA:71:13 (LE on the wire)
        let pkt = [0x04, 0x0E, 0x0A, 0x01, 0x09, 0x10, 0x00, 0x13, 0x71, 0xDA, 0x7D, 0x1A, 0x00];
        let e = decode_event(&pkt).unwrap();
        let cc = parse_command_complete(&e).unwrap();
        assert_eq!((cc.opcode, cc.status), (OP_READ_BD_ADDR, 0));
        assert_eq!(parse_bd_addr(&cc), Some([0x00, 0x1A, 0x7D, 0xDA, 0x71, 0x13]));
        let failed = [0x04, 0x0E, 0x04, 0x01, 0x09, 0x10, 0x01];
        let cc2 = parse_command_complete(&decode_event(&failed).unwrap()).unwrap();
        assert_eq!(parse_bd_addr(&cc2), None);
    }

    #[test]
    fn event_framing_errors() {
        assert_eq!(decode_event(&[]), Err(HciError::Truncated));
        assert_eq!(decode_event(&[0x04, 0x0E]), Err(HciError::Truncated));
        assert_eq!(decode_event(&[0x04, 0x0E, 0x05, 1, 2]), Err(HciError::Truncated));
        assert_eq!(decode_event(&[0x04, 0x01, 0x01, 0, 0]), Err(HciError::LengthMismatch));
        assert_eq!(decode_event(&[0x02, 0x00, 0x00]), Err(HciError::BadPacketType));
    }

    #[test]
    fn inquiry_results() {
        let mut p = [0u8; 1 + 2 + 1 + 28];
        p[0] = 0x04;
        p[1] = EVT_INQUIRY_RESULT;
        p[2] = 29;
        p[3] = 2;
        for (k, addr) in [[1u8, 2, 3, 4, 5, 6], [7, 8, 9, 10, 11, 12]].iter().enumerate() {
            let r = &mut p[4 + k * 14..4 + (k + 1) * 14];
            r[..6].copy_from_slice(addr);
            r[9] = 0x04;
            r[10] = 0x02; // major class = Phone (2)
            r[11] = 0x5A;
            r[12] = 0x34;
            r[13] = 0x12;
        }
        let e = decode_event(&p).unwrap();
        let mut res = [InquiryResult { bd_addr: [0; 6], class_of_device: 0, clock_offset: 0 }; 4];
        let n = parse_inquiry_results(&e, &mut res).unwrap();
        assert_eq!(n, 2);
        assert_eq!(res[0].bd_addr, [6, 5, 4, 3, 2, 1]);
        assert_eq!(res[1].clock_offset, 0x1234);
        assert_eq!(major_device_class(res[0].class_of_device), "Phone");
    }

    #[test]
    fn usb_class_match() {
        assert!(drv_bluetooth_match(0xE0, 0x01, 0x01));
        assert!(!drv_bluetooth_match(0xE0, 0x01, 0x02));
        assert!(!drv_bluetooth_match(0x03, 0x01, 0x01));
    }
}
