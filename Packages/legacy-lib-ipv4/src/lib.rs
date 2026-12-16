#![no_std]

//! LegacyOS IPv4 protocol library (`liblegacy_ipv4.kl`): Ethernet II, ARP, IPv4, ICMP echo, UDP,
//! DHCP (client DISCOVER/REQUEST + OFFER/ACK parsing) and DNS A-record query/response.
//! Pure packet construction and parsing over caller buffers: no allocation.

use legacy_lib_crc::internet_checksum;

pub const IPV4_ABI_VERSION: u32 = 0x0001_0000;

pub const ETH_HDR: usize = 14;
pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;
pub const BROADCAST_MAC: [u8; 6] = [0xFF; 6];

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum NetError {
    BufferTooSmall,
    Truncated,
    BadChecksum,
    Unsupported,
    Malformed,
}

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_be_bytes());
}
fn get16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

pub fn write_eth(out: &mut [u8], dst: [u8; 6], src: [u8; 6], ethertype: u16) -> Result<usize, NetError> {
    if out.len() < ETH_HDR {
        return Err(NetError::BufferTooSmall);
    }
    out[0..6].copy_from_slice(&dst);
    out[6..12].copy_from_slice(&src);
    put16(out, 12, ethertype);
    Ok(ETH_HDR)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct EthHeader {
    pub dst: [u8; 6],
    pub src: [u8; 6],
    pub ethertype: u16,
}

pub fn parse_eth(frame: &[u8]) -> Result<(EthHeader, &[u8]), NetError> {
    if frame.len() < ETH_HDR {
        return Err(NetError::Truncated);
    }
    let mut dst = [0; 6];
    let mut src = [0; 6];
    dst.copy_from_slice(&frame[0..6]);
    src.copy_from_slice(&frame[6..12]);
    Ok((EthHeader { dst, src, ethertype: get16(frame, 12) }, &frame[ETH_HDR..]))
}

// ---------------------------------------------------------------- ARP
pub const ARP_LEN: usize = 28;
pub const ARP_REQUEST: u16 = 1;
pub const ARP_REPLY: u16 = 2;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Arp {
    pub op: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: [u8; 4],
    pub target_mac: [u8; 6],
    pub target_ip: [u8; 4],
}

pub fn write_arp(out: &mut [u8], a: &Arp) -> Result<usize, NetError> {
    if out.len() < ARP_LEN {
        return Err(NetError::BufferTooSmall);
    }
    put16(out, 0, 1); // Ethernet
    put16(out, 2, ETHERTYPE_IPV4);
    out[4] = 6;
    out[5] = 4;
    put16(out, 6, a.op);
    out[8..14].copy_from_slice(&a.sender_mac);
    out[14..18].copy_from_slice(&a.sender_ip);
    out[18..24].copy_from_slice(&a.target_mac);
    out[24..28].copy_from_slice(&a.target_ip);
    Ok(ARP_LEN)
}

pub fn parse_arp(p: &[u8]) -> Result<Arp, NetError> {
    if p.len() < ARP_LEN {
        return Err(NetError::Truncated);
    }
    if get16(p, 0) != 1 || get16(p, 2) != ETHERTYPE_IPV4 || p[4] != 6 || p[5] != 4 {
        return Err(NetError::Unsupported);
    }
    let mut a = Arp { op: get16(p, 6), sender_mac: [0; 6], sender_ip: [0; 4], target_mac: [0; 6], target_ip: [0; 4] };
    a.sender_mac.copy_from_slice(&p[8..14]);
    a.sender_ip.copy_from_slice(&p[14..18]);
    a.target_mac.copy_from_slice(&p[18..24]);
    a.target_ip.copy_from_slice(&p[24..28]);
    Ok(a)
}

// ---------------------------------------------------------------- IPv4
pub const IP_HDR: usize = 20;
pub const PROTO_ICMP: u8 = 1;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Ipv4Header {
    pub ttl: u8,
    pub protocol: u8,
    pub src: [u8; 4],
    pub dst: [u8; 4],
    pub total_len: u16,
    pub ident: u16,
}

pub fn write_ipv4(out: &mut [u8], h: &Ipv4Header) -> Result<usize, NetError> {
    if out.len() < IP_HDR {
        return Err(NetError::BufferTooSmall);
    }
    out[0] = 0x45;
    out[1] = 0;
    put16(out, 2, h.total_len);
    put16(out, 4, h.ident);
    put16(out, 6, 0x4000); // DF
    out[8] = h.ttl;
    out[9] = h.protocol;
    put16(out, 10, 0);
    out[12..16].copy_from_slice(&h.src);
    out[16..20].copy_from_slice(&h.dst);
    let c = internet_checksum(&out[..IP_HDR]);
    put16(out, 10, c);
    Ok(IP_HDR)
}

pub fn parse_ipv4(p: &[u8]) -> Result<(Ipv4Header, &[u8]), NetError> {
    if p.len() < IP_HDR {
        return Err(NetError::Truncated);
    }
    if p[0] >> 4 != 4 {
        return Err(NetError::Unsupported);
    }
    let ihl = ((p[0] & 0x0F) as usize) * 4;
    if ihl < IP_HDR || p.len() < ihl {
        return Err(NetError::Malformed);
    }
    if internet_checksum(&p[..ihl]) != 0 {
        return Err(NetError::BadChecksum);
    }
    let total = get16(p, 2) as usize;
    if total < ihl || total > p.len() {
        return Err(NetError::Truncated);
    }
    let mut src = [0; 4];
    let mut dst = [0; 4];
    src.copy_from_slice(&p[12..16]);
    dst.copy_from_slice(&p[16..20]);
    Ok((Ipv4Header { ttl: p[8], protocol: p[9], src, dst, total_len: total as u16, ident: get16(p, 4) }, &p[ihl..total]))
}

// ---------------------------------------------------------------- ICMP echo
pub fn write_icmp_echo(out: &mut [u8], reply: bool, ident: u16, seq: u16, payload: &[u8]) -> Result<usize, NetError> {
    let n = 8 + payload.len();
    if out.len() < n {
        return Err(NetError::BufferTooSmall);
    }
    out[0] = if reply { 0 } else { 8 };
    out[1] = 0;
    put16(out, 2, 0);
    put16(out, 4, ident);
    put16(out, 6, seq);
    out[8..n].copy_from_slice(payload);
    let c = internet_checksum(&out[..n]);
    put16(out, 2, c);
    Ok(n)
}

pub fn parse_icmp_echo(p: &[u8]) -> Result<(bool, u16, u16, &[u8]), NetError> {
    if p.len() < 8 {
        return Err(NetError::Truncated);
    }
    if internet_checksum(p) != 0 {
        return Err(NetError::BadChecksum);
    }
    match p[0] {
        0 => Ok((true, get16(p, 4), get16(p, 6), &p[8..])),
        8 => Ok((false, get16(p, 4), get16(p, 6), &p[8..])),
        _ => Err(NetError::Unsupported),
    }
}

// ---------------------------------------------------------------- UDP
pub const UDP_HDR: usize = 8;

fn udp_pseudo_checksum(src: [u8; 4], dst: [u8; 4], udp: &[u8]) -> u16 {
    // Sum pseudo header + segment in one's complement.
    let mut sum: u32 = 0;
    let add = |sum: &mut u32, b: &[u8]| {
        let mut it = b.chunks_exact(2);
        for c in &mut it {
            *sum += u16::from_be_bytes([c[0], c[1]]) as u32;
        }
        if let [l] = it.remainder() {
            *sum += (*l as u32) << 8;
        }
    };
    add(&mut sum, &src);
    add(&mut sum, &dst);
    sum += PROTO_UDP as u32;
    sum += udp.len() as u32;
    add(&mut sum, udp);
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let c = !(sum as u16);
    if c == 0 { 0xFFFF } else { c }
}

pub fn write_udp(out: &mut [u8], src_ip: [u8; 4], dst_ip: [u8; 4], sport: u16, dport: u16, payload: &[u8]) -> Result<usize, NetError> {
    let n = UDP_HDR + payload.len();
    if out.len() < n {
        return Err(NetError::BufferTooSmall);
    }
    put16(out, 0, sport);
    put16(out, 2, dport);
    put16(out, 4, n as u16);
    put16(out, 6, 0);
    out[UDP_HDR..n].copy_from_slice(payload);
    let c = udp_pseudo_checksum(src_ip, dst_ip, &out[..n]);
    put16(out, 6, c);
    Ok(n)
}

pub fn parse_udp<'a>(src_ip: [u8; 4], dst_ip: [u8; 4], p: &'a [u8]) -> Result<(u16, u16, &'a [u8]), NetError> {
    if p.len() < UDP_HDR {
        return Err(NetError::Truncated);
    }
    let len = get16(p, 4) as usize;
    if len < UDP_HDR || len > p.len() {
        return Err(NetError::Malformed);
    }
    if get16(p, 6) != 0 {
        // Verify: recompute with checksum field zeroed.
        let mut sum_ok = false;
        let mut tmp = [0u8; 2048];
        if len <= tmp.len() {
            tmp[..len].copy_from_slice(&p[..len]);
            let got = get16(&tmp, 6);
            tmp[6] = 0;
            tmp[7] = 0;
            sum_ok = udp_pseudo_checksum(src_ip, dst_ip, &tmp[..len]) == got;
        }
        if !sum_ok {
            return Err(NetError::BadChecksum);
        }
    }
    Ok((get16(p, 0), get16(p, 2), &p[UDP_HDR..len]))
}

// ---------------------------------------------------------------- TCP
pub const TCP_HDR: usize = 20;
pub const TCP_FIN: u8 = 0x01;
pub const TCP_SYN: u8 = 0x02;
pub const TCP_RST: u8 = 0x04;
pub const TCP_PSH: u8 = 0x08;
pub const TCP_ACK: u8 = 0x10;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct TcpHeader {
    pub sport: u16,
    pub dport: u16,
    pub seq: u32,
    pub ack: u32,
    pub data_offset_bytes: u8,
    pub flags: u8,
    pub window: u16,
}

fn tcp_pseudo_checksum(src: [u8; 4], dst: [u8; 4], tcp: &[u8], zero_csum_field: bool) -> u16 {
    let mut sum: u32 = 0;
    let add_slice = |sum: &mut u32, b: &[u8]| {
        let mut it = b.chunks_exact(2);
        for c in &mut it {
            *sum += u16::from_be_bytes([c[0], c[1]]) as u32;
        }
        if let [l] = it.remainder() {
            *sum += (*l as u32) << 8;
        }
    };
    add_slice(&mut sum, &src);
    add_slice(&mut sum, &dst);
    sum += PROTO_TCP as u32;
    sum += tcp.len() as u32;
    if zero_csum_field && tcp.len() >= 18 {
        add_slice(&mut sum, &tcp[..16]);
        add_slice(&mut sum, &tcp[18..]);
    } else {
        add_slice(&mut sum, tcp);
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub fn write_tcp(
    out: &mut [u8],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    payload: &[u8],
) -> Result<usize, NetError> {
    let n = TCP_HDR + payload.len();
    if out.len() < n {
        return Err(NetError::BufferTooSmall);
    }
    put16(out, 0, sport);
    put16(out, 2, dport);
    out[4..8].copy_from_slice(&seq.to_be_bytes());
    out[8..12].copy_from_slice(&ack.to_be_bytes());
    out[12] = 0x50; // 5 * 4 = 20-byte header
    out[13] = flags;
    put16(out, 14, window);
    put16(out, 16, 0);
    put16(out, 18, 0);
    out[TCP_HDR..n].copy_from_slice(payload);
    let c = tcp_pseudo_checksum(src_ip, dst_ip, &out[..n], false);
    put16(out, 16, c);
    Ok(n)
}

pub fn parse_tcp<'a>(src_ip: [u8; 4], dst_ip: [u8; 4], p: &'a [u8]) -> Result<(TcpHeader, &'a [u8]), NetError> {
    if p.len() < TCP_HDR {
        return Err(NetError::Truncated);
    }
    let data_offset_bytes = (p[12] >> 4) * 4;
    if (data_offset_bytes as usize) < TCP_HDR || (data_offset_bytes as usize) > p.len() {
        return Err(NetError::Malformed);
    }
    let got = get16(p, 16);
    if tcp_pseudo_checksum(src_ip, dst_ip, p, true) != got {
        return Err(NetError::BadChecksum);
    }
    let hdr = TcpHeader {
        sport: get16(p, 0),
        dport: get16(p, 2),
        seq: u32::from_be_bytes([p[4], p[5], p[6], p[7]]),
        ack: u32::from_be_bytes([p[8], p[9], p[10], p[11]]),
        data_offset_bytes,
        flags: p[13],
        window: get16(p, 14),
    };
    Ok((hdr, &p[data_offset_bytes as usize..]))
}

// ---------------------------------------------------------------- DHCP
pub const DHCP_MAGIC: [u8; 4] = [99, 130, 83, 99];
pub const DHCP_DISCOVER: u8 = 1;
pub const DHCP_OFFER: u8 = 2;
pub const DHCP_REQUEST: u8 = 3;
pub const DHCP_ACK: u8 = 5;

/// Builds a DHCP client message (DISCOVER or REQUEST). `requested`/`server` are used for REQUEST.
pub fn write_dhcp_client(out: &mut [u8], msg_type: u8, xid: u32, mac: [u8; 6], requested: Option<[u8; 4]>, server: Option<[u8; 4]>) -> Result<usize, NetError> {
    const FIXED: usize = 240;
    if out.len() < FIXED + 36 {
        return Err(NetError::BufferTooSmall);
    }
    out[..FIXED].fill(0);
    out[0] = 1; // BOOTREQUEST
    out[1] = 1; // Ethernet
    out[2] = 6;
    out[4..8].copy_from_slice(&xid.to_be_bytes());
    put16(out, 10, 0x8000); // broadcast flag
    out[28..34].copy_from_slice(&mac);
    out[236..240].copy_from_slice(&DHCP_MAGIC);
    let mut i = FIXED;
    out[i..i + 3].copy_from_slice(&[53, 1, msg_type]);
    i += 3;
    if let Some(r) = requested {
        out[i..i + 2].copy_from_slice(&[50, 4]);
        out[i + 2..i + 6].copy_from_slice(&r);
        i += 6;
    }
    if let Some(s) = server {
        out[i..i + 2].copy_from_slice(&[54, 4]);
        out[i + 2..i + 6].copy_from_slice(&s);
        i += 6;
    }
    out[i..i + 6].copy_from_slice(&[55, 4, 1, 3, 6, 51]); // mask, router, dns, lease
    i += 6;
    // Option 61: Client Identifier (type 1 = Ethernet + 6-byte MAC) for strict routers/DHCP servers.
    out[i..i + 3].copy_from_slice(&[61, 7, 1]);
    out[i + 3..i + 9].copy_from_slice(&mac);
    i += 9;
    out[i] = 255;
    i += 1;
    Ok(i)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
pub struct DhcpLease {
    pub msg_type: u8,
    pub xid: u32,
    pub your_ip: [u8; 4],
    pub siaddr: [u8; 4],
    pub server: [u8; 4],
    pub mask: [u8; 4],
    pub router: [u8; 4],
    pub dns: [u8; 4],
    pub lease_secs: u32,
}

pub fn parse_dhcp_server(p: &[u8]) -> Result<DhcpLease, NetError> {
    if p.len() < 241 {
        return Err(NetError::Truncated);
    }
    if p[0] != 2 || p[236..240] != DHCP_MAGIC {
        return Err(NetError::Malformed);
    }
    let mut l = DhcpLease { xid: u32::from_be_bytes([p[4], p[5], p[6], p[7]]), ..Default::default() };
    l.your_ip.copy_from_slice(&p[16..20]);
    l.siaddr.copy_from_slice(&p[20..24]);
    let mut i = 240;
    while i < p.len() {
        let code = p[i];
        if code == 255 {
            break;
        }
        if code == 0 {
            i += 1;
            continue;
        }
        if i + 1 >= p.len() {
            return Err(NetError::Truncated);
        }
        let len = p[i + 1] as usize;
        if i + 2 + len > p.len() {
            return Err(NetError::Truncated);
        }
        let v = &p[i + 2..i + 2 + len];
        match (code, len) {
            (53, 1) => l.msg_type = v[0],
            (54, 4) => l.server.copy_from_slice(v),
            (1, 4) => l.mask.copy_from_slice(v),
            (3, n) if n >= 4 => l.router.copy_from_slice(&v[..4]),
            (6, n) if n >= 4 => l.dns.copy_from_slice(&v[..4]),
            (51, 4) => l.lease_secs = u32::from_be_bytes([v[0], v[1], v[2], v[3]]),
            _ => {}
        }
        i += 2 + len;
    }
    if l.msg_type == 0 {
        return Err(NetError::Malformed);
    }
    Ok(l)
}

// ---------------------------------------------------------------- DNS (A records)
pub fn write_dns_query(out: &mut [u8], id: u16, name: &str) -> Result<usize, NetError> {
    if out.len() < 12 + name.len() + 6 {
        return Err(NetError::BufferTooSmall);
    }
    put16(out, 0, id);
    put16(out, 2, 0x0100); // RD
    put16(out, 4, 1);
    put16(out, 6, 0);
    put16(out, 8, 0);
    put16(out, 10, 0);
    let mut i = 12;
    for label in name.split('.') {
        let l = label.len();
        if l == 0 || l > 63 {
            return Err(NetError::Malformed);
        }
        out[i] = l as u8;
        out[i + 1..i + 1 + l].copy_from_slice(label.as_bytes());
        i += 1 + l;
    }
    out[i] = 0;
    i += 1;
    put16(out, i, 1); // A
    put16(out, i + 2, 1); // IN
    Ok(i + 4)
}

fn skip_name(p: &[u8], mut i: usize) -> Result<usize, NetError> {
    loop {
        let l = *p.get(i).ok_or(NetError::Truncated)? as usize;
        if l == 0 {
            return Ok(i + 1);
        }
        if l & 0xC0 == 0xC0 {
            return if i + 2 <= p.len() { Ok(i + 2) } else { Err(NetError::Truncated) };
        }
        i += 1 + l;
    }
}

/// Returns the first A record's address in a DNS response with matching `id`.
pub fn parse_dns_a(p: &[u8], id: u16) -> Result<[u8; 4], NetError> {
    if p.len() < 12 {
        return Err(NetError::Truncated);
    }
    if get16(p, 0) != id || get16(p, 2) & 0x8000 == 0 {
        return Err(NetError::Malformed);
    }
    if get16(p, 2) & 0x000F != 0 {
        return Err(NetError::Unsupported); // RCODE != NOERROR
    }
    let (qd, an) = (get16(p, 4), get16(p, 6));
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(p, i)? + 4;
    }
    for _ in 0..an {
        i = skip_name(p, i)?;
        if i + 10 > p.len() {
            return Err(NetError::Truncated);
        }
        let (ty, rdlen) = (get16(p, i), get16(p, i + 8) as usize);
        i += 10;
        if i + rdlen > p.len() {
            return Err(NetError::Truncated);
        }
        if ty == 1 && rdlen == 4 {
            return Ok([p[i], p[i + 1], p[i + 2], p[i + 3]]);
        }
        i += rdlen;
    }
    Err(NetError::Unsupported)
}

#[no_mangle]
pub extern "C" fn ipv4_abi_version() -> u32 {
    IPV4_ABI_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eth_roundtrip() {
        let mut b = [0u8; 64];
        let n = write_eth(&mut b, BROADCAST_MAC, [2, 0, 0, 0, 0, 1], ETHERTYPE_ARP).unwrap();
        let (h, rest) = parse_eth(&b[..n + 4]).unwrap();
        assert_eq!(h.ethertype, ETHERTYPE_ARP);
        assert_eq!(h.dst, BROADCAST_MAC);
        assert_eq!(rest.len(), 4);
        assert_eq!(parse_eth(&b[..5]), Err(NetError::Truncated));
    }

    #[test]
    fn arp_roundtrip() {
        let a = Arp { op: ARP_REQUEST, sender_mac: [2, 0, 0, 0, 0, 1], sender_ip: [10, 0, 2, 15], target_mac: [0; 6], target_ip: [10, 0, 2, 2] };
        let mut b = [0u8; 28];
        write_arp(&mut b, &a).unwrap();
        assert_eq!(parse_arp(&b).unwrap(), a);
        b[4] = 8;
        assert_eq!(parse_arp(&b), Err(NetError::Unsupported));
    }

    fn ip_packet(proto: u8, payload: &[u8]) -> ([u8; 256], usize) {
        let mut b = [0u8; 256];
        let h = Ipv4Header { ttl: 64, protocol: proto, src: [10, 0, 2, 15], dst: [10, 0, 2, 2], total_len: (IP_HDR + payload.len()) as u16, ident: 7 };
        write_ipv4(&mut b, &h).unwrap();
        b[IP_HDR..IP_HDR + payload.len()].copy_from_slice(payload);
        (b, IP_HDR + payload.len())
    }

    #[test]
    fn ipv4_checksum_and_parse() {
        let (b, n) = ip_packet(PROTO_ICMP, &[1, 2, 3, 4]);
        let (h, pl) = parse_ipv4(&b[..n]).unwrap();
        assert_eq!(h.src, [10, 0, 2, 15]);
        assert_eq!(h.protocol, PROTO_ICMP);
        assert_eq!(pl, &[1, 2, 3, 4]);
        let mut bad = b;
        bad[12] ^= 0xFF;
        assert_eq!(parse_ipv4(&bad[..n]).unwrap_err(), NetError::BadChecksum);
    }

    #[test]
    fn icmp_echo_roundtrip_and_corruption() {
        let mut b = [0u8; 64];
        let n = write_icmp_echo(&mut b, false, 0x1234, 9, b"legacyos").unwrap();
        let (reply, id, seq, pl) = parse_icmp_echo(&b[..n]).unwrap();
        assert!(!reply);
        assert_eq!((id, seq, pl), (0x1234, 9, &b"legacyos"[..]));
        b[9] ^= 1;
        assert_eq!(parse_icmp_echo(&b[..n]).unwrap_err(), NetError::BadChecksum);
    }

    #[test]
    fn udp_roundtrip_and_checksum() {
        let (s, d) = ([10, 0, 2, 15], [10, 0, 2, 3]);
        let mut b = [0u8; 128];
        let n = write_udp(&mut b, s, d, 5353, 53, b"hello").unwrap();
        let (sp, dp, pl) = parse_udp(s, d, &b[..n]).unwrap();
        assert_eq!((sp, dp, pl), (5353, 53, &b"hello"[..]));
        b[9] ^= 0x40;
        assert_eq!(parse_udp(s, d, &b[..n]).unwrap_err(), NetError::BadChecksum);
        assert!(parse_udp([1, 1, 1, 1], d, &b[..n]).is_err());
    }

    #[test]
    fn dhcp_discover_and_offer_parse() {
        let mac = [0x52, 0x54, 0, 0x12, 0x34, 0x56];
        let mut b = [0u8; 400];
        let n = write_dhcp_client(&mut b, DHCP_DISCOVER, 0xDEADBEEF, mac, None, None).unwrap();
        assert_eq!(&b[236..240], &DHCP_MAGIC);
        assert_eq!(b[240..243], [53, 1, DHCP_DISCOVER]);
        assert_eq!(b[n - 1], 255);
        // Craft a server OFFER from the discover.
        let mut o = [0u8; 400];
        o[..n].copy_from_slice(&b[..n]);
        o[0] = 2;
        o[16..20].copy_from_slice(&[10, 0, 2, 15]);
        let mut i = 240;
        for opt in [&[53u8, 1, DHCP_OFFER][..], &[54, 4, 10, 0, 2, 2], &[1, 4, 255, 255, 255, 0], &[3, 4, 10, 0, 2, 2], &[6, 4, 10, 0, 2, 3], &[51, 4, 0, 0, 0x0E, 0x10], &[255]] {
            o[i..i + opt.len()].copy_from_slice(opt);
            i += opt.len();
        }
        let l = parse_dhcp_server(&o[..i]).unwrap();
        assert_eq!(l.msg_type, DHCP_OFFER);
        assert_eq!(l.xid, 0xDEADBEEF);
        assert_eq!((l.your_ip, l.mask, l.router, l.dns), ([10, 0, 2, 15], [255, 255, 255, 0], [10, 0, 2, 2], [10, 0, 2, 3]));
        assert_eq!(l.lease_secs, 3600);
        // A client packet is not a server message.
        assert!(parse_dhcp_server(&b[..n]).is_err());
    }

    #[test]
    fn dns_query_and_response() {
        let mut q = [0u8; 128];
        let n = write_dns_query(&mut q, 0xBEEF, "example.com").unwrap();
        assert_eq!(&q[12..25], b"\x07example\x03com\x00");
        // Build response: echo question, add one A answer with a compression pointer.
        let mut r = [0u8; 160];
        r[..n].copy_from_slice(&q[..n]);
        r[2] = 0x81;
        r[3] = 0x80;
        r[7] = 1;
        let mut i = n;
        r[i..i + 12].copy_from_slice(&[0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        i += 12;
        r[i..i + 4].copy_from_slice(&[93, 184, 216, 34]);
        i += 4;
        assert_eq!(parse_dns_a(&r[..i], 0xBEEF).unwrap(), [93, 184, 216, 34]);
        assert!(parse_dns_a(&r[..i], 0x1111).is_err());
        assert!(write_dns_query(&mut q, 1, "bad..name").is_err());
        r[3] = 0x83; // NXDOMAIN
        assert_eq!(parse_dns_a(&r[..i], 0xBEEF).unwrap_err(), NetError::Unsupported);
    }
}
