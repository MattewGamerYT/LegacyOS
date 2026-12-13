#![no_std]

//! LegacyOS file manager core (`liblegacy_fm.kl`): path handling, directory listing from a flat
//! path index, sorting, navigation history, clipboard planning and human-readable sizes. It never
//! touches storage itself, so every rule here is unit tested on the host.

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub const FM_ABI_VERSION: u32 = 0x0001_0000;

// ------------------------------------------------------------------------------------ paths

/// Collapses `.`/`..`/duplicate slashes into an absolute path. Never escapes the root.
pub fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return String::from("/");
    }
    let mut out = String::new();
    for p in parts {
        out.push('/');
        out.push_str(p);
    }
    out
}

pub fn join(dir: &str, name: &str) -> String {
    if name.starts_with('/') {
        return normalize(name);
    }
    normalize(&alloc::format!("{}/{}", dir, name))
}

pub fn parent(path: &str) -> String {
    let p = normalize(path);
    match p.rfind('/') {
        Some(0) | None => String::from("/"),
        Some(i) => p[..i].to_string(),
    }
}

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Breadcrumb segments: `(label, absolute path)` from the root down.
pub fn breadcrumbs(path: &str) -> Vec<(String, String)> {
    let p = normalize(path);
    let mut out = alloc::vec![(String::from("/"), String::from("/"))];
    let mut acc = String::new();
    for seg in p.split('/').filter(|s| !s.is_empty()) {
        acc.push('/');
        acc.push_str(seg);
        out.push((seg.to_string(), acc.clone()));
    }
    out
}

/// Top-level folders the system itself depends on. Renaming, moving or deleting them (or anything
/// that would replace them) breaks boot, so the file manager refuses.
pub const PROTECTED: [&str; 10] = ["/", "/bin", "/etc", "/lib", "/pkg", "/home", "/usr", "/var", "/tmp", "/mnt"];

pub fn is_protected(path: &str) -> bool {
    let p = normalize(path);
    PROTECTED.iter().any(|q| *q == p)
}

/// A name that may be used for a new file or folder.
pub fn validate_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("The name cannot be empty.");
    }
    if name == "." || name == ".." {
        return Err("That name is reserved.");
    }
    if name.contains('/') {
        return Err("A name cannot contain '/'.");
    }
    if name.len() > 120 {
        return Err("The name is too long.");
    }
    if name.bytes().any(|b| b < 32 || b == 127) {
        return Err("The name contains control characters.");
    }
    Ok(())
}

/// `base`, then `base (2)`, `base (3)`... until `exists` says the name is free. The extension stays last.
pub fn unique_name(base: &str, exists: impl Fn(&str) -> bool) -> String {
    if !exists(base) {
        return base.to_string();
    }
    let (stem, ext) = match base.rfind('.') {
        Some(i) if i > 0 => (&base[..i], &base[i..]),
        _ => (base, ""),
    };
    for n in 2..10_000 {
        let cand = alloc::format!("{} ({}){}", stem, n, ext);
        if !exists(&cand) {
            return cand;
        }
    }
    base.to_string()
}

// ------------------------------------------------------------------------------------ listing

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Folder,
    Executable,
    Library,
    Package,
    Text,
    Config,
    Image,
    Other,
}

impl Kind {
    pub fn of(name: &str, is_dir: bool) -> Self {
        if is_dir {
            return Kind::Folder;
        }
        let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        match ext.to_ascii_lowercase().as_str() {
            "ex" => Kind::Executable,
            "kl" => Kind::Library,
            "rpkg" => Kind::Package,
            "txt" | "md" | "log" | "rs" | "c" | "h" | "py" | "sh" | "toml" | "json" | "xml" | "html" | "css" | "js" => Kind::Text,
            "conf" | "cfg" | "ini" | "manifest" => Kind::Config,
            "png" | "jpg" | "jpeg" | "bmp" | "gif" | "svg" => Kind::Image,
            _ => Kind::Other,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Kind::Folder => "Folder",
            Kind::Executable => "Program",
            Kind::Library => "Library",
            Kind::Package => "Package",
            Kind::Text => "Text file",
            Kind::Config => "Configuration",
            Kind::Image => "Image",
            Kind::Other => "File",
        }
    }
}

/// Builds the entries directly inside `dir` from a flat `(path, size, is_dir)` index. Folders that
/// only exist implicitly (a file lives below them) are listed too.
pub fn list_dir(index: &[(String, usize, bool)], dir: &str) -> Vec<Entry> {
    let dir = normalize(dir);
    let prefix = if dir == "/" { String::from("/") } else { alloc::format!("{}/", dir) };
    let mut out: Vec<Entry> = Vec::new();
    for (p, size, is_dir) in index {
        let Some(rest) = p.strip_prefix(prefix.as_str()) else { continue };
        if rest.is_empty() {
            continue;
        }
        let (name, nested) = match rest.find('/') {
            Some(i) => (&rest[..i], true),
            None => (rest, false),
        };
        let path = join(&dir, name);
        let folder = nested || *is_dir;
        match out.iter_mut().find(|e| e.name == name) {
            Some(e) => {
                if folder {
                    e.is_dir = true;
                    e.kind = Kind::Folder;
                    e.size = 0;
                }
            }
            None => out.push(Entry { name: name.to_string(), path, is_dir: folder, size: if folder { 0 } else { *size as u64 }, kind: Kind::of(name, folder) }),
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
    pub folders_first: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self { key: SortKey::Name, descending: false, folders_first: true }
    }
}

/// Case-insensitive natural comparison: `file2` sorts before `file10`.
pub fn natural_cmp(a: &str, b: &str) -> core::cmp::Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let si = i;
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let (na, nb) = (trim_zeros(&a[si..i]), trim_zeros(&b[sj..j]));
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != core::cmp::Ordering::Equal {
                return ord;
            }
        } else {
            let (ca, cb) = (a[i].to_ascii_lowercase(), b[j].to_ascii_lowercase());
            if ca != cb {
                return ca.cmp(&cb);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|&&c| c == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

pub fn sort_entries(entries: &mut [Entry], s: Sort) {
    entries.sort_by(|a, b| {
        if s.folders_first && a.is_dir != b.is_dir {
            return if a.is_dir { core::cmp::Ordering::Less } else { core::cmp::Ordering::Greater };
        }
        let ord = match s.key {
            SortKey::Name => natural_cmp(&a.name, &b.name),
            SortKey::Size => a.size.cmp(&b.size).then_with(|| natural_cmp(&a.name, &b.name)),
            SortKey::Kind => a.kind.cmp(&b.kind).then_with(|| natural_cmp(&a.name, &b.name)),
        };
        if s.descending { ord.reverse() } else { ord }
    });
}

/// Case-insensitive substring filter.
pub fn matches_filter(name: &str, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let (n, f) = (name.as_bytes(), filter.as_bytes());
    if f.len() > n.len() {
        return false;
    }
    n.windows(f.len()).any(|w| w.eq_ignore_ascii_case(f))
}

// ------------------------------------------------------------------------------------ sizes

/// `1536` -> `1.5 KiB`. Exact bytes below 1 KiB; one truncated decimal above, in the largest unit
/// that keeps the number at or above 1.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return alloc::format!("{} B", bytes);
    }
    // Work in tenths of the chosen unit: bytes * 10 / 1024^unit, widened so nothing overflows.
    let mut unit = 1;
    while unit < UNITS.len() - 1 && bytes >= 1u64 << (10 * (unit + 1)) {
        unit += 1;
    }
    let tenths = (bytes as u128 * 10) >> (10 * unit);
    alloc::format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
}

pub fn mode_string(mode: u16, is_dir: bool) -> String {
    let mut s = String::with_capacity(10);
    s.push(if is_dir { 'd' } else { '-' });
    for shift in [6, 3, 0] {
        s.push(if mode >> shift & 4 != 0 { 'r' } else { '-' });
        s.push(if mode >> shift & 2 != 0 { 'w' } else { '-' });
        s.push(if mode >> shift & 1 != 0 { 'x' } else { '-' });
    }
    s
}

// ------------------------------------------------------------------------------------ history

/// Browser-style back/forward stack.
#[derive(Debug, Default)]
pub struct History {
    back: Vec<String>,
    forward: Vec<String>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }
    /// Record leaving `from` for a new location (clears the forward stack).
    pub fn visit(&mut self, from: &str) {
        if self.back.last().map(|s| s.as_str()) != Some(from) {
            self.back.push(from.to_string());
        }
        self.forward.clear();
    }
    pub fn go_back(&mut self, current: &str) -> Option<String> {
        let p = self.back.pop()?;
        self.forward.push(current.to_string());
        Some(p)
    }
    pub fn go_forward(&mut self, current: &str) -> Option<String> {
        let p = self.forward.pop()?;
        self.back.push(current.to_string());
        Some(p)
    }
    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }
    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

// ------------------------------------------------------------------------------------ clipboard

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipMode {
    Copy,
    Cut,
}

#[derive(Debug, Clone, Default)]
pub struct Clipboard {
    pub mode: Option<ClipMode>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteOp {
    pub from: String,
    pub to: String,
    pub is_move: bool,
}

impl Clipboard {
    pub fn set(&mut self, mode: ClipMode, paths: Vec<String>) {
        self.mode = Some(mode);
        self.paths = paths;
    }
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Plans a paste into `dest`. Refuses to paste a folder into itself or its own descendants and
    /// picks unused names so nothing is overwritten.
    pub fn plan_paste(&self, dest: &str, exists: impl Fn(&str) -> bool) -> Result<Vec<PasteOp>, &'static str> {
        let mode = self.mode.ok_or("Nothing to paste.")?;
        let dest = normalize(dest);
        let mut ops: Vec<PasteOp> = Vec::new();
        for src in &self.paths {
            let src = normalize(src);
            if dest == src || dest.starts_with(&alloc::format!("{}/", src)) {
                return Err("A folder cannot be pasted into itself.");
            }
            let name = file_name(&src);
            // Moving a file into the folder it already lives in changes nothing.
            if mode == ClipMode::Cut && parent(&src) == dest {
                continue;
            }
            let taken = |n: &str| exists(&join(&dest, n)) || ops.iter().any(|o: &PasteOp| o.to == join(&dest, n));
            let final_name = unique_name(name, taken);
            ops.push(PasteOp { from: src.clone(), to: join(&dest, &final_name), is_move: mode == ClipMode::Cut });
        }
        Ok(ops)
    }
}

#[no_mangle]
pub extern "C" fn fm_abi_version() -> u32 {
    FM_ABI_VERSION
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests;
