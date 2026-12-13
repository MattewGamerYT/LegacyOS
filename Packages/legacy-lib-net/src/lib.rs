#![no_std]

//! LegacyOS Network Stack Core Library (`liblegacy_net.kl`).
//! Zero-copy Ethernet II, ARP, IPv4, ICMP Echo, and UDP frame builders/parsers
//! with RFC 1071 internet checksum verification.

pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;
pub const IP_PROTO_ICMP: u8 = 1;
pub const IP_PROTO_TCP: u8 = 6;
pub const IP_PROTO_UDP: u8 = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EthernetHeaderView {
    pub dst_mac: [u8; 6],
    pub src_mac: [u8; 6],
    pub ethertype: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4HeaderView {
    pub version: u8,
    pub ihl_bytes: u8,
    pub total_len: u16,
    pub ttl: u8,
    pub protocol: u8,
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
    pub checksum_valid: bool,
}

/// Computes RFC 1071 16-bit one's complement internet checksum.
pub fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        let word = u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        sum = sum.wrapping_add(word);
        i += 2;
    }
    if i < data.len() {
        sum = sum.wrapping_add((data[i] as u32) << 8);
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub fn parse_ethernet(frame: &[u8]) -> Option<(EthernetHeaderView, &[u8])> {
    if frame.len() < 14 {
        return None;
    }
    let mut dst_mac = [0u8; 6];
    let mut src_mac = [0u8; 6];
    dst_mac.copy_from_slice(&frame[0..6]);
    src_mac.copy_from_slice(&frame[6..12]);
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    Some((
        EthernetHeaderView {
            dst_mac,
            src_mac,
            ethertype,
        },
        &frame[14..],
    ))
}

pub fn parse_ipv4(packet: &[u8]) -> Option<(Ipv4HeaderView, &[u8])> {
    if packet.len() < 20 {
        return None;
    }
    let ver_ihl = packet[0];
    let version = ver_ihl >> 4;
    let ihl_bytes = (ver_ihl & 0x0F) * 4;
    if version != 4 || ihl_bytes < 20 || packet.len() < ihl_bytes as usize {
        return None;
    }
    let total_len = u16::from_be_bytes([packet[2], packet[3]]);
    let checksum_valid = internet_checksum(&packet[..ihl_bytes as usize]) == 0;
    let mut src_ip = [0u8; 4];
    let mut dst_ip = [0u8; 4];
    src_ip.copy_from_slice(&packet[12..16]);
    dst_ip.copy_from_slice(&packet[16..20]);

    let end = (total_len as usize).min(packet.len());
    let payload = if end > ihl_bytes as usize {
        &packet[ihl_bytes as usize..end]
    } else {
        &[]
    };

    Some((
        Ipv4HeaderView {
            version,
            ihl_bytes,
            total_len,
            ttl: packet[8],
            protocol: packet[9],
            src_ip,
            dst_ip,
            checksum_valid,
        },
        payload,
    ))
}

/// Builds an Ethernet II + ARP Request packet (42 bytes) into `out`.
pub fn build_arp_request(
    out: &mut [u8],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    target_ip: [u8; 4],
) -> Option<usize> {
    if out.len() < 42 {
        return None;
    }
    out[0..6].copy_from_slice(&[0xFF; 6]);
    out[6..12].copy_from_slice(&src_mac);
    out[12..14].copy_from_slice(&ETHERTYPE_ARP.to_be_bytes());
    // ARP payload (28 bytes)
    out[14..16].copy_from_slice(&1u16.to_be_bytes()); // HTYPE Ethernet
    out[16..18].copy_from_slice(&ETHERTYPE_IPV4.to_be_bytes()); // PTYPE IPv4
    out[18] = 6; // HLEN
    out[19] = 4; // PLEN
    out[20..22].copy_from_slice(&1u16.to_be_bytes()); // OPER Request
    out[22..28].copy_from_slice(&src_mac);
    out[28..32].copy_from_slice(&src_ip);
    out[32..38].copy_from_slice(&[0u8; 6]);
    out[38..42].copy_from_slice(&target_ip);
    Some(42)
}

#[no_mangle]
pub extern "C" fn net_abi_version() -> u32 {
    0x0001_0000
}

#[no_mangle]
pub extern "C" fn net_ipv4_checksum(ptr: *const u8, len: usize) -> u16 {
    if ptr.is_null() || len == 0 {
        return 0;
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
    internet_checksum(slice)
}
