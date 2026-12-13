#![no_std]

//! LegacyOS Multi-User Authentication & Admin/Root RBAC Library (`liblegacy_auth.kl`).
//! Stores `/etc/passwd` (metadata + roles) and `/etc/shadow` (salted 1024-round digests).

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub const AUTH_ABI_VERSION: u32 = 0x0001_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserRole {
    Standard,
    Admin,
}

#[derive(Debug, Clone)]
pub struct UserRecord {
    pub username: String,
    pub full_name: String,
    pub uid: u32,
    pub role: UserRole,
    pub home: String,
}

#[derive(Debug, Clone)]
pub struct SessionContext {
    pub username: String,
    pub full_name: String,
    pub uid: u32,
    pub role: UserRole,
    pub is_root: bool,
}

impl SessionContext {
    pub fn bootstrap_shell() -> Self {
        Self {
            username: String::from("legacyos"),
            full_name: String::from("System Bring-Up Console"),
            uid: 0,
            role: UserRole::Admin,
            is_root: false,
        }
    }
}

/// Computes a salted 64-bit iterative digest (1024 rounds FNV-1a + Murmur mix) for `/etc/shadow`.
pub fn hash_password(salt: u64, password: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ salt;
    for round in 0..1024u64 {
        h ^= round.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for &b in password.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
    }
    h
}

pub fn parse_passwd(text: &str) -> Vec<UserRecord> {
    let mut users = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 5 {
            let username = String::from(parts[0]);
            let uid = parts[1].parse::<u32>().unwrap_or(1000);
            let role = if parts[2].eq_ignore_ascii_case("admin") {
                UserRole::Admin
            } else {
                UserRole::Standard
            };
            let full_name = String::from(parts[3]);
            let home = String::from(parts[4]);
            if !username.is_empty() {
                users.push(UserRecord {
                    username,
                    full_name,
                    uid,
                    role,
                    home,
                });
            }
        }
    }
    users
}

pub fn serialize_passwd(users: &[UserRecord]) -> String {
    let mut out = String::from("# LegacyOS /etc/passwd — username:uid:role:full_name:home\n");
    for u in users {
        let role_str = match u.role {
            UserRole::Admin => "admin",
            UserRole::Standard => "user",
        };
        out.push_str(&format!(
            "{}:{}:{}:{}:{}\n",
            u.username, u.uid, role_str, u.full_name, u.home
        ));
    }
    out
}

pub fn verify_shadow_password(shadow_txt: &str, username: &str, password: &str) -> bool {
    for line in shadow_txt.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 3 && parts[0] == username {
            let salt = u64::from_str_radix(parts[1], 16).unwrap_or(0);
            let expected = u64::from_str_radix(parts[2], 16).unwrap_or(0);
            let actual = hash_password(salt, password);
            // Constant-time bitwise comparison
            let diff = actual ^ expected;
            return diff == 0;
        }
    }
    false
}

pub fn upsert_shadow_entry(shadow_txt: &str, username: &str, salt: u64, password: &str) -> String {
    let digest = hash_password(salt, password);
    let new_line = format!("{}:{:016x}:{:016x}", username, salt, digest);
    let mut out = String::from("# LegacyOS /etc/shadow — username:salt_hex:hash_hex\n");
    let mut replaced = false;
    for line in shadow_txt.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((u, _)) = t.split_once(':') {
            if u == username {
                out.push_str(&new_line);
                out.push('\n');
                replaced = true;
                continue;
            }
        }
        out.push_str(t);
        out.push('\n');
    }
    if !replaced {
        out.push_str(&new_line);
        out.push('\n');
    }
    out
}

pub fn is_valid_username(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 24
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

pub fn sanitize_field(s: &str) -> String {
    let mut out = String::new();
    for ch in s.trim().chars() {
        if ch != ':' && ch != '\n' && ch != '\r' {
            out.push(ch);
        }
    }
    out
}

pub fn has_any_admin(passwd_txt: &str) -> bool {
    parse_passwd(passwd_txt)
        .iter()
        .any(|u| u.role == UserRole::Admin)
}

pub fn next_uid(users: &[UserRecord]) -> u32 {
    users
        .iter()
        .map(|u| u.uid)
        .max()
        .map(|m| m + 1)
        .unwrap_or(1000)
        .max(1000)
}

pub fn authenticate_login(
    passwd_txt: &str,
    shadow_txt: &str,
    username: &str,
    password: &str,
    as_root: bool,
) -> Result<SessionContext, &'static str> {
    let users = parse_passwd(passwd_txt);
    let rec = users
        .into_iter()
        .find(|u| u.username == username)
        .ok_or("unknown username (create user first with 'create user')")?;

    if !verify_shadow_password(shadow_txt, username, password) {
        return Err("authentication failed: incorrect password");
    }

    if as_root && rec.role != UserRole::Admin {
        return Err("permission denied: '--root' requires an administrator account");
    }

    Ok(SessionContext {
        username: rec.username,
        full_name: rec.full_name,
        uid: if as_root { 0 } else { rec.uid },
        role: rec.role,
        is_root: as_root,
    })
}

#[no_mangle]
pub extern "C" fn auth_abi_version() -> u32 {
    AUTH_ABI_VERSION
}
