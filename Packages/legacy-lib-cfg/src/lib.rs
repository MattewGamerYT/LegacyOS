#![no_std]

//! LegacyOS Configuration & XML Repository Parser (`liblegacy_cfg.kl`).
//! Parses `/etc/download-repo.xml`, `/etc/rc.conf`, `/etc/sysctl.conf`, `/etc/fstab`, and `/etc/loader.conf`.

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub const CFG_ABI_VERSION: u32 = 0x0002_0000;

#[derive(Debug, Clone)]
pub struct RepoEntry {
    pub id: String,
    pub url: String,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct RepoPackageItem {
    pub name: String,
    pub kind: String,
    pub url: String,
    pub repo_id: String,
}

#[derive(Debug, Clone)]
pub struct DownloadRepoConfig {
    pub repos: Vec<RepoEntry>,
    pub items: Vec<RepoPackageItem>,
}

fn extract_xml_attr(tag: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pat = format!("{}={}", attr, quote);
        if let Some(pos) = tag.find(&pat) {
            let after = &tag[pos + pat.len()..];
            if let Some(end) = after.find(quote) {
                return Some(String::from(&after[..end]));
            }
        }
    }
    None
}

/// Parses `/etc/download-repo.xml` into repository endpoints and `.rpkg`/`.kl` items.
pub fn parse_download_repo_xml(xml: &str) -> DownloadRepoConfig {
    let mut repos = Vec::new();
    let mut items = Vec::new();

    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('>') else {
            break;
        };
        let tag = after_open[..close].trim();
        rest = &after_open[close + 1..];

        if tag.starts_with('!') || tag.starts_with('?') || tag.starts_with('/') {
            continue;
        }

        if tag.starts_with("repo ") || tag == "repo" {
            let id = extract_xml_attr(tag, "id").unwrap_or_else(|| String::from("default"));
            let url = extract_xml_attr(tag, "url").unwrap_or_default();
            let enabled = extract_xml_attr(tag, "enabled")
                .map(|v| v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("yes"))
                .unwrap_or(true);
            if !url.is_empty() {
                repos.push(RepoEntry { id, url, enabled });
            }
        } else if tag.starts_with("package ") || tag.starts_with("library ") {
            let default_kind = if tag.starts_with("library ") { ".kl" } else { ".rpkg" };
            let name = extract_xml_attr(tag, "name").unwrap_or_default();
            let kind = extract_xml_attr(tag, "type").unwrap_or_else(|| String::from(default_kind));
            let url = extract_xml_attr(tag, "url").unwrap_or_default();
            let repo_id = extract_xml_attr(tag, "repo").unwrap_or_else(|| String::from("custom"));
            if !name.is_empty() && !url.is_empty() {
                items.push(RepoPackageItem {
                    name,
                    kind,
                    url,
                    repo_id,
                });
            }
        }
    }

    DownloadRepoConfig { repos, items }
}

/// Adds a `.rpkg` or `.kl` download link to `/etc/download-repo.xml`.
pub fn append_repo_item_xml(
    xml: &str,
    name: &str,
    ext_kind: &str,
    url: &str,
    repo_id: &str,
) -> String {
    let tag_name = if ext_kind == ".kl" { "library" } else { "package" };
    let entry_line = format!(
        "    <{} name=\"{}\" type=\"{}\" repo=\"{}\" url=\"{}\" />\n",
        tag_name, name, ext_kind, repo_id, url
    );
    if let Some(pos) = xml.rfind("</packages>") {
        let mut out = String::with_capacity(xml.len() + entry_line.len());
        out.push_str(&xml[..pos]);
        out.push_str(&entry_line);
        out.push_str(&xml[pos..]);
        out
    } else if let Some(pos) = xml.rfind("</legacyos-repo>") {
        let mut out = String::with_capacity(xml.len() + entry_line.len());
        out.push_str(&xml[..pos]);
        out.push_str(&entry_line);
        out.push_str(&xml[pos..]);
        out
    } else {
        let mut out = String::from(xml);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&entry_line);
        out
    }
}

/// Updates the `url="..."` attribute of a matching `<repo id="..." .../>` element.
pub fn update_repo_url_xml(xml: &str, repo_id: &str, new_url: &str) -> (String, bool) {
    let mut out = String::with_capacity(xml.len() + new_url.len());
    let mut changed = false;

    for line in xml.split_inclusive('\n') {
        if !changed && line.contains("<repo ") {
            if let Some(found_id) = extract_xml_attr(line, "id") {
                if found_id == repo_id {
                    if let Some(url_start) = line.find("url=\"") {
                        let rest = &line[url_start + 5..];
                        if let Some(url_end) = rest.find('"') {
                            out.push_str(&line[..url_start + 5]);
                            out.push_str(new_url);
                            out.push_str(&rest[url_end..]);
                            changed = true;
                            continue;
                        }
                    }
                }
            }
        }
        out.push_str(line);
    }

    (out, changed)
}

/// Parses `key=value` or `key="value"` config lines (`/etc/rc.conf`, `/etc/sysctl.conf`).
pub fn parse_kv_config(text: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if !key.is_empty() {
                pairs.push((String::from(key), String::from(val)));
            }
        }
    }
    pairs
}

pub fn get_kv_value(text: &str, key: &str) -> Option<String> {
    parse_kv_config(text)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

/// Updates or appends a key=value setting inside `/etc/rc.conf` or `/etc/sysctl.conf`.
pub fn set_kv_value(text: &str, key: &str, val: &str, quoted: bool) -> String {
    let mut out = String::with_capacity(text.len() + key.len() + val.len() + 8);
    let formatted = if quoted {
        format!("{}=\"{}\"", key, val)
    } else {
        format!("{}={}", key, val)
    };
    let mut updated = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if !updated && !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim() == key {
                    out.push_str(&formatted);
                    out.push('\n');
                    updated = true;
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !updated {
        out.push_str(&formatted);
        out.push('\n');
    }
    out
}

#[no_mangle]
pub extern "C" fn cfg_abi_version() -> u32 {
    CFG_ABI_VERSION
}
