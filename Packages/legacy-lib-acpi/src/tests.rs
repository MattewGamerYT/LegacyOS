use super::*;
use std::vec::Vec;

fn fadt(len: usize) -> Vec<u8> {
    let mut t = std::vec![0u8; len];
    t[0..4].copy_from_slice(b"FACP");
    t[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    t[40..44].copy_from_slice(&0x7FE1_0000u32.to_le_bytes()); // DSDT
    t[48..52].copy_from_slice(&0x00B2u32.to_le_bytes()); // SMI_CMD
    t[52] = 0xF0; // ACPI_ENABLE
    t[64..68].copy_from_slice(&0x0604u32.to_le_bytes()); // PM1a_CNT_BLK
    t
}

#[test]
fn sleep_command_encoding() {
    // SLP_TYP 5 is typical for S5 on QEMU/Intel: (5 << 10) | (1 << 13) = 0x3400.
    assert_eq!(sleep_command(5), 0x3400);
    assert_eq!(sleep_command(7), 0x3C00);
    assert_eq!(sleep_command(0), 0x2000);
    // Out-of-range types are masked to three bits instead of spilling into SLP_EN.
    assert_eq!(sleep_command(0xFF), 0x3C00);
}

#[test]
fn fadt_fields() {
    let f = parse_fadt(&fadt(244)).unwrap();
    assert_eq!((f.dsdt_phys, f.smi_cmd, f.acpi_enable, f.pm1a_cnt, f.pm1b_cnt), (0x7FE1_0000, 0xB2, 0xF0, 0x604, 0));
    assert_eq!(f.reset_port, None);
}

#[test]
fn x_dsdt_takes_precedence_when_present() {
    let mut t = fadt(244);
    t[140..148].copy_from_slice(&0x1_2345_6000u64.to_le_bytes());
    assert_eq!(parse_fadt(&t).unwrap().dsdt_phys, 0x1_2345_6000);
    // A zero X_DSDT falls back to the 32-bit pointer.
    t[140..148].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(parse_fadt(&t).unwrap().dsdt_phys, 0x7FE1_0000);
    // An old, short table has no X_DSDT field at all.
    assert_eq!(parse_fadt(&fadt(116)).unwrap().dsdt_phys, 0x7FE1_0000);
}

#[test]
fn reset_register_only_when_it_is_port_io() {
    let mut t = fadt(244);
    t[116] = 1; // system I/O
    t[120..128].copy_from_slice(&0xCF9u64.to_le_bytes());
    t[128] = 0x06;
    let f = parse_fadt(&t).unwrap();
    assert_eq!((f.reset_port, f.reset_value), (Some(0xCF9), 0x06));
    t[116] = 0; // system memory: not usable with port writes
    assert_eq!(parse_fadt(&t).unwrap().reset_port, None);
}

#[test]
fn fadt_rejects_garbage() {
    assert!(parse_fadt(b"XSDT").is_none());
    assert!(parse_fadt(&[]).is_none());
    let mut t = fadt(244);
    t[4..8].copy_from_slice(&9999u32.to_le_bytes()); // length larger than the data
    assert!(parse_fadt(&t).is_none());
    // A table too short to contain PM1a_CNT_BLK (offset 64) is rejected, not read out of bounds.
    let mut short = std::vec![0u8; 60];
    short[0..4].copy_from_slice(b"FACP");
    short[4..8].copy_from_slice(&60u32.to_le_bytes());
    assert!(parse_fadt(&short).is_none());
}

#[test]
fn s5_package_byte_encodings() {
    // Name(_S5_, Package(){ 0x05, 0x05, 0, 0 })  -- the QEMU/SeaBIOS form
    let q = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x04, 0x0A, 0x05, 0x0A, 0x05, 0x00, 0x00];
    assert_eq!(find_s5(&q), Some((5, 5)));
    // Name(\_S5, ...) with a root prefix and one-byte-integer constants 0/1 (ZeroOp/OneOp).
    let r = [0x08, 0x5C, b'_', b'S', b'5', b'_', 0x12, 0x05, 0x02, 0x01, 0x00];
    assert_eq!(find_s5(&r), Some((1, 0)));
    // Word and dword prefixed integers.
    let w = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x0A, 0x02, 0x0B, 0x03, 0x00, 0x0C, 0x07, 0x00, 0x00, 0x00];
    assert_eq!(find_s5(&w), Some((3, 7)));
    // Two-byte PkgLength (top bits 01).
    let l = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x41, 0x00, 0x02, 0x0A, 0x06, 0x0A, 0x02];
    assert_eq!(find_s5(&l), Some((6, 2)));
}

#[test]
fn s5_search_ignores_lookalikes() {
    // The string "_S5_" appearing in a method call or data (no NameOp before it) is not a definition.
    let call = [0x5B, 0x82, 0x10, b'_', b'S', b'5', b'_', 0x12, 0x04, 0x02, 0x0A, 0x05, 0x0A, 0x05];
    assert_eq!(find_s5(&call), None);
    // _S5_ that is not followed by a package.
    let nopkg = [0x08, b'_', b'S', b'5', b'_', 0x0A, 0x05];
    assert_eq!(find_s5(&nopkg), None);
    // Truncated package must not panic or read past the end.
    for cut in 0..14 {
        let full = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x04, 0x0A, 0x05, 0x0A, 0x05, 0x00, 0x00];
        let _ = find_s5(&full[..cut]);
    }
    // Values above 7 cannot be sleep types.
    let big = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x04, 0x0A, 0x20, 0x0A, 0x05, 0x00, 0x00];
    assert_eq!(find_s5(&big), None);
    // A later valid definition is found after a bogus one.
    let mut two = std::vec::Vec::new();
    two.extend_from_slice(&[0x5B, 0x82, b'_', b'S', b'5', b'_', 0x00]);
    two.extend_from_slice(&[0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x04, 0x0A, 0x04, 0x0A, 0x04, 0x00, 0x00]);
    assert_eq!(find_s5(&two), Some((4, 4)));
}

#[test]
fn enable_logic() {
    let f = parse_fadt(&fadt(244)).unwrap();
    assert_eq!(enable_step(&f, 0x0001), EnableStep::AlreadyEnabled);
    assert_eq!(enable_step(&f, 0x0000), EnableStep::WriteSmi { port: 0xB2, value: 0xF0 });
    let mut reduced = f;
    reduced.smi_cmd = 0;
    assert_eq!(enable_step(&reduced, 0), EnableStep::NotRequired);
}

#[test]
fn poweroff_plan() {
    let f = parse_fadt(&fadt(244)).unwrap();
    let p = plan_poweroff(&f, (5, 5)).unwrap();
    assert_eq!((p.pm1a_port, p.pm1a_value, p.pm1b), (0x604, 0x3400, None));
    let mut both = f;
    both.pm1b_cnt = 0x608;
    let p = plan_poweroff(&both, (5, 6)).unwrap();
    assert_eq!(p.pm1b, Some((0x608, sleep_command(6))));
    let mut none = f;
    none.pm1a_cnt = 0;
    assert_eq!(plan_poweroff(&none, (5, 5)), None);
    none.pm1a_cnt = 0x1_0000; // not a legal I/O port
    assert_eq!(plan_poweroff(&none, (5, 5)), None);
}
