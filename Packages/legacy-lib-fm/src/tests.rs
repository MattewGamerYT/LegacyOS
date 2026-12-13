use super::*;
use core::cmp::Ordering;
use std::string::String;
use std::vec;

fn idx(items: &[(&str, usize, bool)]) -> Vec<(String, usize, bool)> {
    items.iter().map(|(p, s, d)| (p.to_string(), *s, *d)).collect()
}

#[test]
fn path_normalisation() {
    assert_eq!(normalize("/a/b/../c/./d//e"), "/a/c/d/e");
    assert_eq!(normalize("a/b"), "/a/b");
    assert_eq!(normalize("/.."), "/");
    assert_eq!(normalize("/../../x"), "/x");
    assert_eq!(normalize(""), "/");
    assert_eq!(join("/etc", "rc.conf"), "/etc/rc.conf");
    assert_eq!(join("/etc", "/bin/ls"), "/bin/ls");
    assert_eq!(join("/", "x"), "/x");
    assert_eq!(parent("/a/b/c"), "/a/b");
    assert_eq!(parent("/a"), "/");
    assert_eq!(parent("/"), "/");
    assert_eq!(file_name("/a/b/c.txt"), "c.txt");
}

#[test]
fn breadcrumb_segments() {
    let b = breadcrumbs("/usr/local/bin");
    let labels: Vec<&str> = b.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, ["/", "usr", "local", "bin"]);
    assert_eq!(b[3].1, "/usr/local/bin");
    assert_eq!(breadcrumbs("/").len(), 1);
}

#[test]
fn system_folders_are_protected() {
    for p in ["/", "/bin", "/etc/", "//lib", "/pkg/../pkg"] {
        assert!(is_protected(p), "{}", p);
    }
    // Only the folders themselves are protected, not what is inside them.
    assert!(!is_protected("/etc/rc.conf"));
    assert!(!is_protected("/home/me"));
    assert!(!is_protected("/binary"));
}

#[test]
fn name_validation() {
    assert!(validate_name("notes.txt").is_ok());
    assert!(validate_name("").is_err());
    assert!(validate_name("..").is_err());
    assert!(validate_name("a/b").is_err());
    assert!(validate_name("bad\u{7}name").is_err());
    assert!(validate_name(&"x".repeat(121)).is_err());
    assert!(validate_name(&"x".repeat(120)).is_ok());
}

#[test]
fn unique_names_keep_the_extension() {
    let taken = ["a.txt", "a (2).txt", "dir", "dir (2)"];
    let e = |n: &str| taken.contains(&n);
    assert_eq!(unique_name("a.txt", e), "a (3).txt");
    assert_eq!(unique_name("fresh.txt", e), "fresh.txt");
    assert_eq!(unique_name("dir", e), "dir (3)");
    // A leading dot is part of the stem, not an extension.
    assert_eq!(unique_name(".bashrc", |n| n == ".bashrc"), ".bashrc (2)");
}

#[test]
fn listing_shows_direct_children_and_implicit_folders() {
    let i = idx(&[("/etc/rc.conf", 10, false), ("/etc/lib/a.manifest", 5, false), ("/etc/lib/b.manifest", 6, false), ("/bin/ls.ex", 99, false), ("/readme", 3, false), ("/etcetera/x", 1, false)]);
    let mut root = list_dir(&i, "/");
    sort_entries(&mut root, Sort::default());
    let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["bin", "etc", "etcetera", "readme"]);
    assert!(root[0].is_dir && root[1].is_dir && !root[3].is_dir);
    let etc = list_dir(&i, "/etc");
    assert_eq!(etc.len(), 2); // rc.conf and the implicit folder `lib`
    assert!(etc.iter().find(|e| e.name == "lib").unwrap().is_dir);
    // The prefix match must respect path boundaries: /etc must not pick up /etcetera.
    assert!(etc.iter().all(|e| e.path.starts_with("/etc/")));
    assert!(list_dir(&i, "/nothing").is_empty());
}

#[test]
fn explicit_directory_entry_wins_over_file_guess() {
    let i = idx(&[("/data", 0, true), ("/data/file", 5, false)]);
    let root = list_dir(&i, "/");
    assert_eq!(root.len(), 1);
    assert!(root[0].is_dir);
    assert_eq!(root[0].size, 0);
}

#[test]
fn natural_sort() {
    assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
    assert_eq!(natural_cmp("File2", "file10"), Ordering::Less);
    assert_eq!(natural_cmp("a", "B"), Ordering::Less);
    // Leading zeros do not change the number, so these compare equal.
    assert_eq!(natural_cmp("img007", "img7"), Ordering::Equal);
    assert_eq!(natural_cmp("img008", "img7"), Ordering::Greater);
    assert_eq!(natural_cmp("x", "x1"), Ordering::Less);
    let mut v: Vec<Entry> = ["z10", "z2", "Z1", "alpha"].iter().map(|n| Entry { name: n.to_string(), path: n.to_string(), is_dir: false, size: 0, kind: Kind::Other }).collect();
    sort_entries(&mut v, Sort::default());
    let n: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(n, ["alpha", "Z1", "z2", "z10"]);
}

#[test]
fn folders_first_and_descending() {
    let mk = |n: &str, d: bool, s: u64| Entry { name: n.to_string(), path: n.to_string(), is_dir: d, size: s, kind: Kind::of(n, d) };
    let mut v = vec![mk("b.txt", false, 5), mk("zdir", true, 0), mk("a.txt", false, 50), mk("adir", true, 0)];
    sort_entries(&mut v, Sort::default());
    assert_eq!(v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["adir", "zdir", "a.txt", "b.txt"]);
    sort_entries(&mut v, Sort { key: SortKey::Size, descending: true, folders_first: true });
    assert_eq!(v[2].name, "a.txt"); // largest file first among files
    sort_entries(&mut v, Sort { key: SortKey::Name, descending: false, folders_first: false });
    assert_eq!(v[0].name, "a.txt");
}

#[test]
fn kinds_by_extension() {
    assert_eq!(Kind::of("ls.ex", false), Kind::Executable);
    assert_eq!(Kind::of("liblegacy_gfx.kl", false), Kind::Library);
    assert_eq!(Kind::of("core.rpkg", false), Kind::Package);
    assert_eq!(Kind::of("NOTES.TXT", false), Kind::Text);
    assert_eq!(Kind::of("rc.conf", false), Kind::Config);
    assert_eq!(Kind::of("pic.PNG", false), Kind::Image);
    assert_eq!(Kind::of("Makefile", false), Kind::Other);
    assert_eq!(Kind::of("anything.ex", true), Kind::Folder);
}

#[test]
fn filter_is_case_insensitive_substring() {
    assert!(matches_filter("README.md", "read"));
    assert!(matches_filter("README.md", ".MD"));
    assert!(matches_filter("anything", ""));
    assert!(!matches_filter("a", "ab"));
    assert!(!matches_filter("notes", "xyz"));
}

#[test]
fn human_sizes() {
    assert_eq!(human_size(0), "0 B");
    assert_eq!(human_size(1023), "1023 B");
    assert_eq!(human_size(1024), "1.0 KiB");
    assert_eq!(human_size(1536), "1.5 KiB");
    assert_eq!(human_size(1024 * 1024 - 1), "1023.9 KiB"); // just under a MiB stays in KiB
    assert_eq!(human_size(1024 * 1024), "1.0 MiB");
    assert_eq!(human_size(5 * 1024 * 1024 + 512 * 1024), "5.5 MiB");
    assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GiB");
    // The largest value stays in the largest unit instead of running off the table.
    // 2^64 bytes is 2^24 TiB; u64::MAX is one byte less, and the decimal is truncated, not rounded.
    assert_eq!(human_size(u64::MAX), "16777215.9 TiB");
    assert_eq!(human_size(1024u64.pow(4)), "1.0 TiB");
}

#[test]
fn permission_strings() {
    assert_eq!(mode_string(0o755, true), "drwxr-xr-x");
    assert_eq!(mode_string(0o644, false), "-rw-r--r--");
    assert_eq!(mode_string(0o600, false), "-rw-------");
    assert_eq!(mode_string(0o000, false), "----------");
}

#[test]
fn history_back_forward() {
    let mut h = History::new();
    assert!(!h.can_back() && !h.can_forward());
    h.visit("/");
    h.visit("/etc");
    assert_eq!(h.go_back("/etc/lib").as_deref(), Some("/etc"));
    assert!(h.can_forward());
    assert_eq!(h.go_back("/etc").as_deref(), Some("/"));
    assert_eq!(h.go_forward("/").as_deref(), Some("/etc"));
    // Navigating somewhere new discards the forward history.
    h.visit("/etc");
    assert!(!h.can_forward());
    assert_eq!(h.go_back("/bin").as_deref(), Some("/etc"));
    // Revisiting the same place does not stack duplicates.
    let mut d = History::new();
    d.visit("/a");
    d.visit("/a");
    assert_eq!(d.go_back("/b").as_deref(), Some("/a"));
    assert!(!d.can_back());
}

#[test]
fn paste_plans() {
    let mut c = Clipboard::default();
    assert_eq!(c.plan_paste("/x", |_| false), Err("Nothing to paste."));
    c.set(ClipMode::Copy, vec!["/etc/rc.conf".into(), "/bin/ls.ex".into()]);
    let ops = c.plan_paste("/home", |_| false).unwrap();
    assert_eq!(ops, vec![PasteOp { from: "/etc/rc.conf".into(), to: "/home/rc.conf".into(), is_move: false }, PasteOp { from: "/bin/ls.ex".into(), to: "/home/ls.ex".into(), is_move: false }]);
    // Existing target: the copy gets a fresh name instead of overwriting.
    let ops = c.plan_paste("/home", |p| p == "/home/rc.conf").unwrap();
    assert_eq!(ops[0].to, "/home/rc (2).conf");
    // Two sources with the same name pasted together must not collide with each other.
    let mut same = Clipboard::default();
    same.set(ClipMode::Copy, vec!["/a/f.txt".into(), "/b/f.txt".into()]);
    let ops = same.plan_paste("/dst", |_| false).unwrap();
    assert_eq!((ops[0].to.as_str(), ops[1].to.as_str()), ("/dst/f.txt", "/dst/f (2).txt"));
}

#[test]
fn cut_paste_rules() {
    let mut c = Clipboard::default();
    c.set(ClipMode::Cut, vec!["/a/f.txt".into()]);
    let ops = c.plan_paste("/b", |_| false).unwrap();
    assert!(ops[0].is_move);
    // Cutting a file and pasting into its own folder is a no-op.
    assert!(c.plan_paste("/a", |_| false).unwrap().is_empty());
}

#[test]
fn cannot_paste_a_folder_into_itself() {
    let mut c = Clipboard::default();
    c.set(ClipMode::Copy, vec!["/usr".into()]);
    assert!(c.plan_paste("/usr", |_| false).is_err());
    assert!(c.plan_paste("/usr/local", |_| false).is_err());
    assert!(c.plan_paste("/usr/local/bin", |_| false).is_err());
    // A sibling whose name merely starts the same is fine.
    assert!(c.plan_paste("/usrlocal", |_| false).is_ok());
}
