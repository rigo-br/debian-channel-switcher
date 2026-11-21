use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const BACKUP_ROOT: &str = "/var/backups/debian-channel-switcher";
const MARKER: &str = "# Disabled by Debian Channel Switcher (original preserved): ";
const SECURITY_STANZA_MARKER: &str = "# DCS-managed-disabled-security-source";
const SECURITY_LINE_MARKER: &str = "# DCS-managed-security-disabled: ";
const CDROM_STANZA_MARKER: &str = "# DCS-managed-disabled-cdrom-source";

fn is_debian() -> bool {
    let data = fs::read_to_string("/etc/os-release").unwrap_or_default();
    data.lines().any(|l| l.trim() == "ID=debian")
}

fn apt_files() -> Vec<PathBuf> {
    let mut files = vec![PathBuf::from("/etc/apt/sources.list")];
    if let Ok(entries) = fs::read_dir("/etc/apt/sources.list.d") {
        let mut extra: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        extra.sort();
        files.extend(extra.into_iter().filter(|p| {
            matches!(p.extension().and_then(|s| s.to_str()), Some("list") | Some("sources"))
        }));
    }
    files.into_iter().filter(|p| p.is_file()).collect()
}

fn normalized_uri(uri: &str) -> &str {
    uri.trim().trim_end_matches('/')
}

fn is_security_uri(uri: &str) -> bool {
    matches!(normalized_uri(uri),
        "http://security.debian.org/debian-security" |
        "https://security.debian.org/debian-security" |
        "http://deb.debian.org/debian-security" |
        "https://deb.debian.org/debian-security"
    )
}

fn is_official_uri(uri: &str) -> bool {
    let u = normalized_uri(uri);
    is_security_uri(u) || matches!(u,
        "http://deb.debian.org/debian" |
        "https://deb.debian.org/debian" |
        "http://ftp.debian.org/debian" |
        "https://ftp.debian.org/debian"
    )
}

fn active_official_suites() -> Vec<String> {
    let mut suites = Vec::new();
    for path in apt_files() {
        let Ok(text) = fs::read_to_string(&path) else { continue; };
        if path.extension().and_then(|s| s.to_str()) == Some("sources") {
            for stanza in deb822_blocks(&text) {
                if stanza_enabled(&stanza) && stanza_is_official(&stanza) && !stanza_has_security_uri(&stanza) {
                    suites.extend(stanza_suites(&stanza));
                }
            }
        } else {
            for line in text.lines() {
                if let Some(suite) = line_official_suite(line) {
                    if !line_is_security_source(line) { suites.push(suite); }
                }
            }
        }
    }
    suites
}

fn release_identifies_active_testing(
    release_suite: Option<&str>,
    release_codename: Option<&str>,
    source_suite: &str,
    installed_codename: &str,
) -> bool {
    release_suite == Some("testing")
        && release_codename == Some(installed_codename)
        && (source_suite == "testing" || source_suite == installed_codename)
}

fn active_testing_codename() -> Option<String> {
    // Cached metadata is trusted only when its exact suite is still configured
    // in an enabled official source. This prevents an old Testing InRelease
    // from making a Sid codename source look like Testing.
    let installed_codename = fs::read_to_string("/etc/os-release").ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_CODENAME="))
        .map(|value| value.trim().trim_matches('"').to_string())?;
    let active_suites = active_official_suites();
    let candidates: Vec<&str> = active_suites.iter()
        .map(String::as_str)
        .filter(|suite| *suite == "testing" || *suite == installed_codename)
        .collect();
    if candidates.is_empty() { return None; }

    if fs::read_dir("/var/lib/apt/lists").is_err() { return None; }
    for candidate in candidates {
        for host_path in ["deb.debian.org_debian", "ftp.debian.org_debian"] {
            let expected = format!("{host_path}_dists_{candidate}_InRelease");
            let path = Path::new("/var/lib/apt/lists").join(&expected);
            if !path.is_file() { continue; }
            let text = fs::read_to_string(path).unwrap_or_default();
            let suite = text.lines().find_map(|line| line.strip_prefix("Suite: ")).map(str::trim);
            let codename = text.lines().find_map(|line| line.strip_prefix("Codename: ")).map(str::trim);
            if release_identifies_active_testing(suite, codename, candidate, &installed_codename) {
                return Some(installed_codename);
            }
        }
    }
    None
}


fn is_testing_suite_for_codename(suite: &str, testing_codename: Option<&str>) -> bool {
    if matches!(suite, "testing" | "testing-security" | "testing-updates") {
        return true;
    }
    let (base, suffix) = if let Some(base) = suite.strip_suffix("-security") {
        (base, "security")
    } else if let Some(base) = suite.strip_suffix("-updates") {
        (base, "updates")
    } else {
        (suite, "")
    };
    !base.is_empty()
        && matches!(suffix, "" | "security" | "updates")
        && testing_codename == Some(base)
}

fn is_testing_suite(suite: &str) -> bool {
    is_testing_suite_for_codename(suite, active_testing_codename().as_deref())
}

fn line_official_suite(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') { return None; }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.first().copied() != Some("deb") && tokens.first().copied() != Some("deb-src") {
        return None;
    }
    let uri_pos = tokens.iter().position(|t| is_official_uri(t))?;
    tokens.get(uri_pos + 1).map(|s| (*s).to_string())
}

fn line_is_security_source(line: &str) -> bool {
    let tokens: Vec<&str> = line.trim().split_whitespace().collect();
    tokens.iter().any(|token| is_security_uri(token))
}

fn deb822_field_values(stanza: &str, wanted: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut current = false;
    for line in stanza.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            if current {
                values.push(line.trim().to_string());
            }
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            current = name.trim().eq_ignore_ascii_case(wanted);
            if current {
                values.push(value.trim().to_string());
            }
        } else {
            current = false;
        }
    }
    values
}

// Deb822 URI values are whitespace-separated, except that APT's legacy
// cdrom URI syntax may contain spaces inside square brackets, e.g.
// cdrom://[Debian GNU/Linux]. Do not split inside that bracketed label.
fn split_deb822_uri_values(value: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut token = String::new();
    let mut bracket_depth = 0usize;

    for ch in value.chars() {
        match ch {
            '[' => {
                bracket_depth = bracket_depth.saturating_add(1);
                token.push(ch);
            }
            ']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                token.push(ch);
            }
            ch if ch.is_whitespace() && bracket_depth == 0 => {
                if !token.is_empty() {
                    values.push(std::mem::take(&mut token));
                }
            }
            _ => token.push(ch),
        }
    }
    if !token.is_empty() {
        values.push(token);
    }
    values
}

fn stanza_uris(stanza: &str) -> Vec<String> {
    deb822_field_values(stanza, "URIs")
        .into_iter()
        .flat_map(|value| split_deb822_uri_values(&value))
        .collect()
}

fn stanza_is_official(stanza: &str) -> bool {
    stanza_uris(stanza).iter().any(|u| is_official_uri(u))
}

fn stanza_has_mixed_uris(stanza: &str) -> bool {
    let uris = stanza_uris(stanza);
    uris.iter().any(|u| is_official_uri(u)) && uris.iter().any(|u| !is_official_uri(u))
}

fn stanza_enabled(stanza: &str) -> bool {
    !deb822_field_values(stanza, "Enabled")
        .iter()
        .any(|v| v.eq_ignore_ascii_case("no"))
}

fn is_managed_suite(suite: &str) -> bool {
    suite == "sid" || suite == "unstable" || is_testing_suite(suite)
}

fn stanza_suites(stanza: &str) -> Vec<String> {
    deb822_field_values(stanza, "Suites")
        .into_iter()
        .flat_map(|v| v.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect()
}

fn deb822_blocks(content: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = String::new();
    for line in content.split_inclusive('\n') {
        current.push_str(line);
        if line.trim().is_empty() {
            blocks.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() { blocks.push(current); }
    blocks
}

fn stanza_has_security_uri(stanza: &str) -> bool {
    stanza_uris(stanza).iter().any(|u| is_security_uri(u))
}

fn stanza_has_archive_uri(stanza: &str) -> bool {
    stanza_uris(stanza).iter().any(|u| !is_security_uri(u) && is_official_uri(u))
}

fn replace_deb822_suites(stanza: &str, target: &str) -> Result<String, String> {
    let security = stanza_has_security_uri(stanza);
    let managed_security_disabled = stanza.lines().any(|line| line.trim() == SECURITY_STANZA_MARKER);
    if security && stanza_has_archive_uri(stanza) {
        return Err("A Deb822 stanza combines Debian archive and security URIs. Split them into separate stanzas before switching; no files were changed.".into());
    }
    let suites = stanza_suites(stanza);
    if suites.is_empty() || suites.iter().any(|s| !is_managed_suite(s)) {
        return Err("An active official Debian Deb822 source uses an unsupported suite. Resolve it manually before switching; no files were changed.".into());
    }
    // Preserve auxiliary-suite semantics instead of collapsing every token.
    // Testing can have an updates pocket; Sid has no separate updates pocket.
    let mut mapped_suites: Vec<String> = Vec::new();
    for suite in &suites {
        let mapped = if security {
            if target == "testing" { "testing-security".to_string() } else { "sid".to_string() }
        } else if suite.ends_with("-updates") {
            if target == "testing" { "testing-updates".to_string() } else { "sid".to_string() }
        } else if suite.ends_with("-security") {
            if target == "testing" { "testing-security".to_string() } else { "sid".to_string() }
        } else {
            target.to_string()
        };
        if !mapped_suites.contains(&mapped) { mapped_suites.push(mapped); }
    }

    let newline = if stanza.contains("\r\n") { "\r\n" } else { "\n" };
    let trailing_len = stanza.chars().rev().take_while(|c| *c == '\n' || *c == '\r').count();
    let split_at = stanza.len().saturating_sub(trailing_len);
    let body = &stanza[..split_at];
    let trailing = &stanza[split_at..];
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    let mut out = Vec::new();
    let mut replacing = false;
    let mut found_suites = false;
    let mut enabled_field = false;
    for line in lines.drain(..) {
        if line.starts_with(' ') || line.starts_with('\t') {
            if replacing { continue; }
            out.push(line);
            continue;
        }
        replacing = false;
        if let Some((key, _)) = line.split_once(':') {
            let key = key.trim();
            if key.eq_ignore_ascii_case("Suites") {
                if !found_suites {
                    out.push(format!("Suites: {}", mapped_suites.join(" ")));
                    found_suites = true;
                }
                replacing = true;
                continue;
            }
            if key.eq_ignore_ascii_case("Enabled") {
                enabled_field = true;
                if security && target == "sid" {
                    out.push("Enabled: no".to_string());
                } else if security && target == "testing" && managed_security_disabled {
                    out.push("Enabled: yes".to_string());
                } else {
                    out.push(line);
                }
                continue;
            }
        }
        if line.trim() == SECURITY_STANZA_MARKER && security && target == "testing" {
            continue;
        }
        out.push(line);
    }
    if !found_suites {
        return Err("The active Deb822 stanza has no Suites field; no files were changed.".into());
    }
    if security && target == "sid" && !enabled_field {
        out.push("Enabled: no".to_string());
    }
    if security && target == "sid" && !managed_security_disabled {
        out.push(SECURITY_STANZA_MARKER.to_string());
    }
    if security && target == "testing" && managed_security_disabled && !enabled_field {
        out.push("Enabled: yes".to_string());
    }
    let mut result = out.join(newline);
    result.push_str(trailing);
    Ok(result)
}

fn is_cdrom_uri(uri: &str) -> bool {
    // APT accepts both cdrom:[...] and cdrom://[...] URI forms.
    uri.to_ascii_lowercase().starts_with("cdrom:")
}

fn stanza_has_cdrom_uri(stanza: &str) -> bool {
    stanza_uris(stanza).iter().any(|uri| is_cdrom_uri(uri))
}

fn disable_deb822_cdrom(stanza: &str) -> (String, bool) {
    if !stanza_has_cdrom_uri(stanza)
        || !stanza_enabled(stanza)
        || stanza.lines().any(|line| line.trim() == CDROM_STANZA_MARKER)
    {
        return (stanza.to_string(), false);
    }
    let newline = if stanza.contains("\r\n") { "\r\n" } else { "\n" };
    let trailing_len = stanza.chars().rev().take_while(|c| *c == '\n' || *c == '\r').count();
    let split_at = stanza.len().saturating_sub(trailing_len);
    let body = &stanza[..split_at];
    let trailing = &stanza[split_at..];
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    if let Some(index) = lines.iter().position(|line| {
        line.split_once(':').map(|(key, _)| key.trim().eq_ignore_ascii_case("Enabled")).unwrap_or(false)
    }) {
        lines[index] = "Enabled: no".to_string();
    } else {
        lines.push("Enabled: no".to_string());
    }
    lines.push(CDROM_STANZA_MARKER.to_string());
    let mut result = lines.join(newline);
    result.push_str(trailing);
    (result, true)
}

fn rewrite_deb822(content: &str, target: &str) -> Result<(String, bool), String> {
    let mut changed = false;
    let mut output = String::new();
    for block in deb822_blocks(content) {
        if stanza_has_cdrom_uri(&block) {
            if stanza_uris(&block).len() > 1 {
                return Err("A Deb822 stanza combines a CD-ROM URI with other repositories. Split the stanza before switching; no files were changed.".into());
            }
            let (updated, was_changed) = disable_deb822_cdrom(&block);
            changed |= was_changed;
            output.push_str(&updated);
            continue;
        }
        let managed_security_disabled = block.lines().any(|line| line.trim() == SECURITY_STANZA_MARKER);
        if (!stanza_enabled(&block) && !managed_security_disabled) || !stanza_is_official(&block) {
            output.push_str(&block);
            continue;
        }
        if stanza_has_mixed_uris(&block) {
            return Err("An active Deb822 stanza mixes official Debian and third-party URIs. Split it into separate stanzas before switching; no files were changed.".into());
        }
        let updated = replace_deb822_suites(&block, target)?;
        changed |= updated != block;
        output.push_str(&updated);
    }
    Ok((output, changed))
}

fn rewrite_one_line_sources(content: &str, target: &str) -> Result<(String, bool), String> {
    let newline = if content.contains("\r\n") { "\r\n" } else { "\n" };
    let mut changed = false;
    let mut out = Vec::new();
    for original_line in content.lines() {
        let restored_security_line = original_line.trim_start().starts_with(SECURITY_LINE_MARKER);
        if restored_security_line && target == "sid" {
            out.push(original_line.to_string());
            continue;
        }
        let line_storage;
        let line = if restored_security_line {
            line_storage = original_line.trim_start()[SECURITY_LINE_MARKER.len()..].to_string();
            line_storage.as_str()
        } else { original_line };
        let trimmed = line.trim_start();
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        let is_source_line = matches!(tokens.first().copied(), Some("deb") | Some("deb-src"));
        let is_cdrom = !trimmed.starts_with('#')
            && is_source_line
            && tokens.iter().skip(1).any(|token| is_cdrom_uri(token));
        if is_cdrom {
            out.push(format!("{MARKER}{line}"));
            changed = true;
            continue;
        }
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() || trimmed_line.starts_with('#') {
            out.push(line.to_string());
            continue;
        }
        let mut tokens: Vec<&str> = trimmed_line.split_whitespace().collect();
        if tokens.first().copied() != Some("deb") && tokens.first().copied() != Some("deb-src") {
            out.push(line.to_string());
            continue;
        }
        let Some(uri_pos) = tokens.iter().position(|t| is_official_uri(t)) else {
            out.push(line.to_string());
            continue;
        };
        let Some(suite_pos) = tokens.get(uri_pos + 1).map(|_| uri_pos + 1) else {
            return Err("An official one-line Debian source has no suite field; no files were changed.".into());
        };
        let suite = tokens[suite_pos];
        if !is_managed_suite(suite) {
            return Err(format!("Official Debian source uses unsupported suite '{}'. Resolve it manually before switching; no files were changed.", suite));
        }
        let security = is_security_uri(tokens[uri_pos]);
        if security && target == "sid" {
            out.push(format!("{SECURITY_LINE_MARKER}{line}"));
            changed = true;
            continue;
        }
        tokens[suite_pos] = if security { "testing-security" } else { target };
        let updated = tokens.join(" ");
        if updated != trimmed_line || restored_security_line { changed = true; }
        let indent = &line[..line.len() - line.trim_start().len()];
        out.push(format!("{indent}{updated}"));
    }
    let mut result = out.join(newline);
    if content.ends_with('\n') { result.push_str(newline); }
    Ok((result, changed))
}

fn file_has_active_archive_source(content: &str, is_sources: bool) -> bool {
    if is_sources {
        deb822_blocks(content).iter().any(|stanza| {
            stanza_enabled(stanza) && stanza_is_official(stanza) && !stanza_has_security_uri(stanza)
        })
    } else {
        content.lines().any(|line| {
            if line_official_suite(line).is_none() { return false; }
            let tokens: Vec<&str> = line.trim().split_whitespace().collect();
            tokens.iter().any(|token| is_official_uri(token) && !is_security_uri(token))
        })
    }
}

fn file_has_managed_official_source(content: &str, is_sources: bool) -> bool {
    if is_sources {
        deb822_blocks(content).iter().any(|stanza| {
            let managed_security_disabled = stanza.lines().any(|line| line.trim() == SECURITY_STANZA_MARKER);
            (stanza_enabled(stanza) || managed_security_disabled) && stanza_is_official(stanza)
        })
    } else {
        content.lines().any(|line| {
            line_official_suite(line).is_some()
                || line.trim_start().starts_with(SECURITY_LINE_MARKER)
        })
    }
}

fn status() -> &'static str {
    if !is_debian() { return "not-debian"; }
    let mut testing = false;
    let mut sid = false;
    let mut unsupported = false;

    for path in apt_files() {
        let text = fs::read_to_string(&path).unwrap_or_default();
        match path.extension().and_then(|s| s.to_str()) {
            Some("sources") => {
                for stanza in deb822_blocks(&text) {
                    if !stanza_enabled(&stanza) || !stanza_is_official(&stanza) { continue; }
                    if stanza_has_mixed_uris(&stanza) { unsupported = true; continue; }
                    if stanza_has_security_uri(&stanza) { continue; }
                    let suites = stanza_suites(&stanza);
                    if suites.is_empty() { unsupported = true; }
                    for suite in suites {
                        if suite == "sid" || suite == "unstable" { sid = true; }
                        else if is_testing_suite(&suite) { testing = true; }
                        else { unsupported = true; }
                    }
                }
            }
            _ => {
                for line in text.lines() {
                    if let Some(suite) = line_official_suite(line) {
                        if line_is_security_source(line) { continue; }
                        if suite == "sid" || suite == "unstable" { sid = true; }
                        else if is_testing_suite(&suite) { testing = true; }
                        else { unsupported = true; }
                    }
                }
            }
        }
    }


    if unsupported { return "unsupported"; }
    match (testing, sid) {
        (true, true) => "mixed",
        (true, false) => "testing",
        (false, true) => "sid",
        _ => "unknown",
    }
}

fn backup(path: &Path, stamp: &str) -> io::Result<()> {
    let rel = path.strip_prefix("/etc").unwrap_or(path);
    let dest = Path::new(BACKUP_ROOT).join(stamp).join(rel);
    if let Some(parent) = dest.parent() { fs::create_dir_all(parent)?; }
    fs::copy(path, dest)?;
    Ok(())
}

fn atomic_write(path: &Path, contents: &str) -> io::Result<()> {
    let tmp = path.with_extension(format!("dcs-tmp-{}", std::process::id()));
    let write_result = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        if let Ok(metadata) = fs::metadata(path) {
            fs::set_permissions(&tmp, metadata.permissions())?;
        }
        fs::rename(&tmp, path)?;
        // Directory fsync improves crash durability where supported. The rename
        // has already committed, so a directory-sync error must not report the
        // write as failed and leave the caller unaware that this file changed.
        if let Some(parent) = path.parent() {
            if let Ok(directory) = fs::File::open(parent) {
                let _ = directory.sync_all();
            }
        }
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}



// Linux advisory lock: prevents two GUI/backend instances from rewriting APT
// sources at the same time. The kernel releases it automatically on exit.
extern "C" { fn flock(fd: i32, operation: i32) -> i32; }

struct SwitchLock { _file: fs::File }

impl SwitchLock {
    fn acquire() -> Result<Self, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .open("/run/lock/debian-channel-switcher.lock")
            .map_err(|e| format!("Cannot open operation lock: {e}"))?;
        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;
        // SAFETY: fd is a live descriptor owned by `file`; flock does not
        // retain the pointer or descriptor beyond this call.
        let result = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if result != 0 {
            return Err("Another Debian Channel Switcher operation is already running. Wait for it to finish and retry.".into());
        }
        Ok(Self { _file: file })
    }
}


const LEGACY_LIST_NAME: &str = "debian-channel-switcher.list";
const CANONICAL_SOURCES_NAME: &str = "debian-channel-switcher.sources";
const MIGRATED_LINE_MARKER: &str = "# DCS-migrated-to-deb822: ";

fn set_stanza_enabled(stanza: &str, enabled: bool) -> String {
    let newline = if stanza.contains("\r\n") { "\r\n" } else { "\n" };
    let trailing_len = stanza.chars().rev().take_while(|c| *c == '\n' || *c == '\r').count();
    let split_at = stanza.len().saturating_sub(trailing_len);
    let body = &stanza[..split_at];
    let trailing = &stanza[split_at..];
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    let mut found = false;
    for line in &mut lines {
        if let Some((key, _)) = line.split_once(':') {
            if key.trim().eq_ignore_ascii_case("Enabled") {
                *line = format!("Enabled: {}", if enabled { "yes" } else { "no" });
                found = true;
                break;
            }
        }
    }
    if !found { lines.push(format!("Enabled: {}", if enabled { "yes" } else { "no" })); }
    let mut result = lines.join(newline);
    result.push_str(trailing);
    result
}

fn parse_legacy_official_line(line: &str, target: &str) -> Result<Option<String>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') { return Ok(None); }
    let mut tokens: Vec<String> = trimmed.split_whitespace().map(str::to_string).collect();
    if !matches!(tokens.first().map(String::as_str), Some("deb") | Some("deb-src")) { return Ok(None); }
    let source_type = tokens.remove(0);
    let mut option_fields: Vec<(String, String)> = Vec::new();
    if tokens.first().is_some_and(|t| t.starts_with('[')) {
        let mut option = tokens.remove(0);
        while !option.ends_with(']') && !tokens.is_empty() { option.push(' '); option.push_str(&tokens.remove(0)); }
        if !option.ends_with(']') { return Err("Malformed options in a legacy Debian source; migration was cancelled.".into()); }
        let inner = option.trim_start_matches('[').trim_end_matches(']');
        for item in inner.split_whitespace() {
            let Some((key, value)) = item.split_once('=') else {
                return Err(format!("Unsupported legacy source option '{}'; migration was cancelled to avoid losing settings.", item));
            };
            let field = match key.to_ascii_lowercase().as_str() {
                "arch" => "Architectures",
                "arch+" => "Architectures-Add",
                "arch-" => "Architectures-Remove",
                "lang" => "Languages",
                "target" => "Targets",
                "pdiffs" => "PDiffs",
                "by-hash" => "By-Hash",
                "signed-by" => "Signed-By",
                "trusted" => "Trusted",
                "check-valid-until" => "Check-Valid-Until",
                "valid-until-min" => "Valid-Until-Min",
                "valid-until-max" => "Valid-Until-Max",
                "allow-insecure" => "Allow-Insecure",
                "allow-weak" => "Allow-Weak",
                "allow-downgrade-to-insecure" => "Allow-Downgrade-To-Insecure",
                _ => return Err(format!("Legacy source option '{}' has no safe Deb822 mapping; migration was cancelled.", key)),
            };
            let normalized_value = if key.eq_ignore_ascii_case("arch") || key.eq_ignore_ascii_case("arch+") || key.eq_ignore_ascii_case("arch-") {
                value.replace(',', " ")
            } else { value.to_string() };
            option_fields.push((field.to_string(), normalized_value));
        }
    }
    if tokens.len() < 2 { return Err("Malformed legacy Debian source: URI or suite is missing.".into()); }
    let uri = tokens.remove(0);
    if !is_official_uri(&uri) { return Ok(None); }
    let _old_suite = tokens.remove(0);
    if tokens.is_empty() {
        return Err("The legacy official Debian source has no Components field; migration was cancelled to avoid creating an unusable Deb822 entry.".into());
    }
    let security = is_security_uri(&uri);
    let suite = if security { if target == "testing" { "testing-security" } else { "sid" } } else { target };
    let mut fields = vec![
        format!("Types: {source_type}"),
        format!("URIs: {uri}"),
        format!("Suites: {suite}"),
    ];
    if !tokens.is_empty() { fields.push(format!("Components: {}", tokens.join(" "))); }
    for (key, value) in option_fields { fields.push(format!("{key}: {value}")); }
    if security && target == "sid" {
        fields.push("Enabled: no".into());
        fields.push(SECURITY_STANZA_MARKER.into());
    }
    Ok(Some(format!("{}\n\n", fields.join("\n"))))
}

fn deb822_source_identity_covers(existing: &str, generated: &str) -> bool {
    let tokens = |stanza: &str, field: &str| -> Vec<String> {
        deb822_field_values(stanza, field)
            .into_iter()
            .flat_map(|value| value.split_whitespace().map(str::to_string).collect::<Vec<_>>())
            .collect()
    };
    let existing_uris: Vec<String> = stanza_uris(existing).iter().map(|uri| uri.trim_end_matches('/').to_string()).collect();
    let generated_uris: Vec<String> = stanza_uris(generated).iter().map(|uri| uri.trim_end_matches('/').to_string()).collect();
    let required_options = ["Signed-By", "Architectures", "Architectures-Add", "Architectures-Remove", "Languages", "Targets", "PDiffs", "By-Hash", "Trusted", "Check-Valid-Until", "Valid-Until-Min", "Valid-Until-Max", "Allow-Insecure", "Allow-Weak", "Allow-Downgrade-To-Insecure"];
    stanza_is_official(existing)
        && tokens(generated, "Types").iter().all(|value| tokens(existing, "Types").contains(value))
        && generated_uris.iter().all(|uri| existing_uris.contains(uri))
        && tokens(generated, "Components").iter().all(|value| tokens(existing, "Components").contains(value))
        && required_options.iter().all(|field| {
            let generated_values = deb822_field_values(generated, field);
            generated_values.is_empty() || deb822_field_values(existing, field) == generated_values
        })
}

fn migrate_managed_legacy_list(
    list_content: &str,
    existing_sources: Option<&str>,
    target: &str,
) -> Result<(String, String), String> {
    if !list_content.lines().any(|line| line.trim() == "# Managed by Debian Channel Switcher. Manual edits may be overwritten.") {
        return Err("The legacy .list file is not marked as managed by Debian Channel Switcher; migration was refused.".into());
    }
    let has_active_managed = list_content.lines().any(|line| line_official_suite(line).is_some());
    if !has_active_managed { return Err("No active official source was found in the managed legacy .list file.".into()); }

    let mut sources = existing_sources.unwrap_or("").to_string();
    let mut generated_blocks: Vec<String> = Vec::new();
    for line in list_content.lines() {
        let raw = line.trim_start();
        let candidate = if let Some(rest) = raw.strip_prefix(SECURITY_LINE_MARKER) { rest } else { raw };
        if let Some(stanza) = parse_legacy_official_line(candidate, target)? {
            generated_blocks.push(stanza);
        }
    }
    if generated_blocks.is_empty() {
        return Err("No migratable official Debian entries were found in the legacy .list file.".into());
    }

    let mut enabled_blocks = String::new();
    for block in deb822_blocks(&sources) {
        let matches_legacy = generated_blocks.iter().any(|generated| deb822_source_identity_covers(&block, generated));
        if matches_legacy && !stanza_enabled(&block)
            && !block.lines().any(|line| line.trim() == SECURITY_STANZA_MARKER)
        {
            enabled_blocks.push_str(&set_stanza_enabled(&block, true));
        } else {
            enabled_blocks.push_str(&block);
        }
    }
    sources = enabled_blocks;

    // Merge missing legacy entries rather than assuming that any existing
    // official stanza represents every entry in the old .list file.
    for generated in generated_blocks {
        let same_identity = deb822_blocks(&sources).iter().any(|existing| deb822_source_identity_covers(existing, &generated));
        if !same_identity { sources.push_str(&generated); }
    }
    let (sources, _) = rewrite_deb822(&sources, target)?;

    let newline = if list_content.contains("\r\n") { "\r\n" } else { "\n" };
    let mut migrated_lines = Vec::new();
    for line in list_content.lines() {
        if line_official_suite(line).is_some() {
            migrated_lines.push(format!("{MIGRATED_LINE_MARKER}{line}"));
        } else if line.trim_start().starts_with(SECURITY_LINE_MARKER) {
            migrated_lines.push(format!("{MIGRATED_LINE_MARKER}{line}"));
        } else {
            migrated_lines.push(line.to_string());
        }
    }
    let mut migrated_list = migrated_lines.join(newline);
    if list_content.ends_with('\n') { migrated_list.push_str(newline); }
    Ok((migrated_list, sources))
}

fn switch(target: &str) -> Result<(), String> {
    if !is_debian() { return Err("This application only supports Debian.".into()); }
    if target != "testing" && target != "sid" { return Err("Unknown target channel.".into()); }
    let _lock = SwitchLock::acquire()?;

    let files = apt_files();
    let legacy_list_path = PathBuf::from("/etc/apt/sources.list.d").join(LEGACY_LIST_NAME);
    let canonical_sources_path = PathBuf::from("/etc/apt/sources.list.d").join(CANONICAL_SOURCES_NAME);
    let legacy_list = files.iter().find(|p| **p == legacy_list_path);
    let canonical_sources = files.iter().find(|p| **p == canonical_sources_path);
    let mut changed_files: Vec<(PathBuf, Option<String>, String)> = Vec::new();
    let mut has_active_official = false;
    let should_migrate = if let Some(path) = legacy_list {
        let metadata = fs::symlink_metadata(path).map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("{} is a symbolic link. Resolve it manually before migrating managed sources; no files were changed.", path.display()));
        }
        if let Ok(source_metadata) = fs::symlink_metadata(&canonical_sources_path) {
            if source_metadata.file_type().is_symlink() || !source_metadata.is_file() {
                return Err(format!("{} is not a regular file. Resolve it manually before migrating managed sources; no files were changed.", canonical_sources_path.display()));
            }
        }
        let content = fs::read_to_string(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        content.lines().any(|line| line_official_suite(line).is_some())
            && content.lines().any(|line| line.trim() == "# Managed by Debian Channel Switcher. Manual edits may be overwritten.")
    } else { false };

    if should_migrate {
        let list_path = legacy_list.unwrap();
        let list_content = fs::read_to_string(list_path).map_err(|e| format!("Cannot read {}: {e}", list_path.display()))?;
        let sources_content = if let Some(path) = canonical_sources {
            Some(fs::read_to_string(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?)
        } else { None };
        let (new_list, new_sources) = migrate_managed_legacy_list(&list_content, sources_content.as_deref(), target)?;
        has_active_official = file_has_active_archive_source(&new_sources, true);
        // Activate/create the Deb822 source first; only then disable the old
        // .list entries. A crash between writes can at worst leave duplicate
        // equivalent entries, never leave the machine without its archive.
        if sources_content.as_deref() != Some(new_sources.as_str()) {
            changed_files.push((canonical_sources_path.clone(), sources_content, new_sources));
        }
        if new_list != list_content { changed_files.push((list_path.clone(), Some(list_content), new_list)); }
    }

    for path in &files {
        if should_migrate && (path == &legacy_list_path || path == &canonical_sources_path) { continue; }
        let metadata = fs::symlink_metadata(path).map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
        let content = fs::read_to_string(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        let is_sources = path.extension().and_then(|s| s.to_str()) == Some("sources");
        let contains_managed_source = file_has_managed_official_source(&content, is_sources);
        if metadata.file_type().is_symlink() {
            if contains_managed_source {
                return Err(format!("{} is a symbolic link containing an official Debian source. Resolve it manually before switching; no files were changed.", path.display()));
            }
            continue;
        }
        let (new_content, changed) = if is_sources {
            rewrite_deb822(&content, target)
        } else {
            rewrite_one_line_sources(&content, target)
        }.map_err(|e| format!("Cannot safely process {}: {e}", path.display()))?;
        has_active_official |= file_has_active_archive_source(&new_content, is_sources);
        if changed { changed_files.push((path.clone(), Some(content), new_content)); }
    }

    if !has_active_official {
        return Err("No active official Debian archive repository would remain after this change. No files were changed.".into());
    }
    if changed_files.is_empty() {
        println!("Official Debian repositories are already configured for {target}; no changes were needed.");
        return Ok(());
    }

    let stamp = format!("{}-{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_nanos());
    for (path, original, _) in &changed_files {
        if original.is_some() {
            backup(path, &stamp).map_err(|e| format!("Backup failed for {}: {e}", path.display()))?;
        }
    }

    let mut written: Vec<(PathBuf, Option<String>)> = Vec::new();
    for (path, original, new_content) in &changed_files {
        if let Err(e) = atomic_write(path, new_content) {
            let mut rollback_errors = Vec::new();
            for (done_path, old_content) in written.iter().rev() {
                let restore_result = if let Some(old) = old_content {
                    atomic_write(done_path, old)
                } else {
                    fs::remove_file(done_path)
                };
                if let Err(restore_error) = restore_result {
                    rollback_errors.push(format!("{}: {}", done_path.display(), restore_error));
                }
            }
            if rollback_errors.is_empty() {
                return Err(format!("Could not update {}: {e}. All previously changed files were restored.", path.display()));
            }
            return Err(format!("Could not update {}: {e}. IMPORTANT: rollback was incomplete for: {}. Restore the originals from {BACKUP_ROOT}/{stamp} before running apt update.", path.display(), rollback_errors.join("; ")));
        }
        written.push((path.clone(), original.clone()));
    }

    println!("Switched official Debian repositories to {target}. Legacy DCS .list entries were migrated to the canonical Deb822 .sources file where applicable. Third-party sources were preserved. Backup: {BACKUP_ROOT}/{stamp}");
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("status") => {
            println!("{}", status());
        }
        Some("switch") if args.len() == 2 => {
            if !is_root() {
                eprintln!("Administrative privileges are required.");
                std::process::exit(1);
            }
            if let Err(e) = switch(&args[1]) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("Usage: dcs-backend status | switch <testing|sid>");
            std::process::exit(2);
        }
    }
}

fn is_root() -> bool {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deb822_reads_folded_suites_and_uris() {
        let s = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\n testing-updates\nComponents: main\n\n";
        assert!(stanza_is_official(s));
        assert_eq!(stanza_suites(s), vec!["testing", "testing-updates"]);
    }

    #[test]
    fn deb822_switch_preserves_signed_by_components_and_types() {
        let s = "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: sid\nComponents: main contrib non-free non-free-firmware\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n";
        let (out, changed) = rewrite_deb822(s, "testing").unwrap();
        assert!(changed);
        assert!(out.contains("Suites: testing\n"));
        assert!(out.contains("Components: main contrib non-free non-free-firmware"));
        assert!(out.contains("Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg"));
        assert!(out.contains("Types: deb"));
    }

    #[test]
    fn deb822_refuses_mixed_managed_and_unmanaged_suites() {
        let s = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: sid stable\nComponents: main\n\n";
        assert!(replace_deb822_suites(s, "testing").is_err());
    }

    #[test]
    fn deb822_handles_crlf_and_keeps_block_separation() {
        let s = "Types: deb\r\nURIs: http://deb.debian.org/debian\r\nSuites: sid\r\nComponents: main\r\n\r\n";
        let (out, changed) = rewrite_deb822(s, "testing").unwrap();
        assert!(changed);
        assert!(out.contains("Suites: testing\r\n"));
        assert!(out.contains("Components: main\r\n"));
    }

    #[test]
    fn one_line_switch_preserves_options_and_components() {
        let s = "deb [arch=amd64 signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] http://deb.debian.org/debian sid main contrib\n";
        let (out, changed) = rewrite_one_line_sources(s, "testing").unwrap();
        assert!(changed);
        assert!(out.contains("signed-by=/usr/share/keyrings/debian-archive-keyring.gpg"));
        assert!(out.contains("debian testing main contrib"));
    }

    #[test]
    fn one_line_sources_preserve_crlf_line_endings() {
        let source = "deb http://deb.debian.org/debian sid main\r\ndeb-src http://deb.debian.org/debian sid main\r\n";
        let (updated, changed) = rewrite_one_line_sources(source, "testing").unwrap();
        assert!(changed);
        assert!(!updated.contains("sid"));
        assert!(updated.contains("deb http://deb.debian.org/debian testing main\r\n"));
        assert!(!updated.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn one_line_sources_preserve_missing_final_newline() {
        let source = "deb http://deb.debian.org/debian sid main";
        let (updated, changed) = rewrite_one_line_sources(source, "testing").unwrap();
        assert!(changed);
        assert_eq!(updated, "deb http://deb.debian.org/debian testing main");
        assert!(!updated.ends_with('\n'));
    }

    #[test]
    fn cdrom_sources_are_disabled_and_preserved_during_switch() {
        let source = "deb cdrom://[Debian GNU/Linux] forky main non-free-firmware\ndeb http://deb.debian.org/debian sid main\n";
        let (updated, changed) = rewrite_one_line_sources(source, "testing").unwrap();
        assert!(changed);
        assert!(updated.contains("# Disabled by Debian Channel Switcher (original preserved): deb cdrom://"));
        assert!(updated.contains("deb http://deb.debian.org/debian testing main"));
    }

    #[test]
    fn deb822_uri_parser_keeps_spaces_inside_cdrom_brackets() {
        assert_eq!(
            split_deb822_uri_values("cdrom://[Debian GNU/Linux] http://deb.debian.org/debian"),
            vec!["cdrom://[Debian GNU/Linux]", "http://deb.debian.org/debian"]
        );
        assert_eq!(
            split_deb822_uri_values("cdrom:[Debian GNU/Linux]"),
            vec!["cdrom:[Debian GNU/Linux]"]
        );
    }

    #[test]
    fn deb822_cdrom_source_is_disabled_and_preserved() {
        let source = "Types: deb\nURIs: cdrom://[Debian GNU/Linux]\nSuites: forky\nComponents: main\n\n";
        let (updated, changed) = rewrite_deb822(source, "sid").unwrap();
        assert!(changed);
        assert!(updated.contains("URIs: cdrom://[Debian GNU/Linux]"));
        assert!(updated.contains("Enabled: no"));
        assert!(updated.contains(CDROM_STANZA_MARKER));
    }

    #[test]
    fn deb822_disables_legacy_cdrom_scheme_without_double_slash() {
        let source = "Types: deb\nURIs: cdrom:[Debian GNU/Linux]\nSuites: sid\nComponents: main\n\n";
        let (updated, changed) = rewrite_deb822(source, "sid").unwrap();
        assert!(changed);
        assert!(updated.contains("Enabled: no"));
        assert!(updated.contains("cdrom:[Debian GNU/Linux]"));
    }

    #[test]
    fn one_line_disables_cdrom_uri_after_source_options() {
        let source = "deb [arch=amd64] cdrom:[Debian GNU/Linux] forky main\ndeb http://deb.debian.org/debian sid main\n";
        let (updated, changed) = rewrite_one_line_sources(source, "testing").unwrap();
        assert!(changed);
        assert!(updated.contains("# Disabled by Debian Channel Switcher (original preserved): deb [arch=amd64] cdrom:"));
        assert!(updated.contains("deb http://deb.debian.org/debian testing main"));
    }

    #[test]
    fn deb822_mixed_cdrom_and_network_uris_are_refused() {
        let source = "Types: deb\nURIs: cdrom://[Debian GNU/Linux] http://deb.debian.org/debian\nSuites: sid\nComponents: main\n\n";
        assert!(rewrite_deb822(source, "testing").is_err());
    }

    #[test]
    fn disabled_deb822_cdrom_source_is_not_modified_again() {
        let source = "Types: deb\nURIs: cdrom://[Debian GNU/Linux]\nSuites: forky\nComponents: main\nEnabled: no\n# DCS-managed-disabled-cdrom-source\n\n";
        let (updated, changed) = rewrite_deb822(source, "testing").unwrap();
        assert!(!changed);
        assert_eq!(updated, source);
    }

    #[test]
    fn deb_debian_org_security_uri_is_official_and_classified_as_security() {
        for uri in [
            "http://deb.debian.org/debian-security",
            "https://deb.debian.org/debian-security/",
            "http://security.debian.org/debian-security",
            "https://security.debian.org/debian-security/",
        ] {
            assert!(is_official_uri(uri), "URI not recognized as official: {uri}");
            assert!(is_security_uri(uri), "URI not recognized as security: {uri}");
        }
    }

    #[test]
    fn deb_debian_org_security_source_is_disabled_for_sid_and_restored() {
        let source = "deb https://deb.debian.org/debian-security testing-security main\n";
        let (sid, changed) = rewrite_one_line_sources(source, "sid").unwrap();
        assert!(changed);
        assert!(sid.starts_with(SECURITY_LINE_MARKER));
        let (testing, changed_back) = rewrite_one_line_sources(&sid, "testing").unwrap();
        assert!(changed_back);
        assert!(testing.starts_with("deb https://deb.debian.org/debian-security testing-security main"));
    }

    #[test]
    fn deb822_deb_debian_org_security_uri_is_disabled_for_sid() {
        let source = "Types: deb\nURIs: https://deb.debian.org/debian-security/\nSuites: testing-security\nComponents: main\n\n";
        let (sid, changed) = rewrite_deb822(source, "sid").unwrap();
        assert!(changed);
        assert!(sid.contains("Enabled: no"));
        assert!(sid.contains(SECURITY_STANZA_MARKER));
        let (testing, restored) = rewrite_deb822(&sid, "testing").unwrap();
        assert!(restored);
        assert!(testing.contains("Suites: testing-security"));
        assert!(testing.contains("Enabled: yes"));
    }

    #[test]
    fn security_source_is_disabled_for_sid_and_restored_for_testing() {
        let s = "deb http://security.debian.org/debian-security testing-security main\n";
        let (sid, _) = rewrite_one_line_sources(s, "sid").unwrap();
        assert!(sid.starts_with(SECURITY_LINE_MARKER));
        let (testing, changed) = rewrite_one_line_sources(&sid, "testing").unwrap();
        assert!(changed);
        assert!(testing.starts_with("deb http://security.debian.org/debian-security testing-security main"));
    }

    #[test]
    fn deb822_security_source_can_be_restored_after_sid() {
        let s = "Types: deb\nURIs: http://security.debian.org/debian-security/\nSuites: testing-security\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n";
        let (sid, changed) = rewrite_deb822(s, "sid").unwrap();
        assert!(changed);
        assert!(sid.contains("Enabled: no"));
        assert!(sid.contains(SECURITY_STANZA_MARKER));
        let (testing, changed_back) = rewrite_deb822(&sid, "testing").unwrap();
        assert!(changed_back);
        assert!(testing.contains("Suites: testing-security"));
        assert!(testing.contains("Enabled: yes"));
        assert!(!testing.contains(SECURITY_STANZA_MARKER));
        assert!(testing.contains("Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg"));
    }

    #[test]
    fn stale_testing_metadata_does_not_classify_an_unconfigured_suite() {
        assert!(!release_identifies_active_testing(Some("testing"), Some("forky"), "sid", "forky"));
    }

    #[test]
    fn testing_metadata_must_match_the_active_source_suite() {
        assert!(release_identifies_active_testing(Some("testing"), Some("forky"), "forky", "forky"));
        assert!(release_identifies_active_testing(Some("testing"), Some("forky"), "testing", "forky"));
        assert!(!release_identifies_active_testing(Some("unstable"), Some("forky"), "forky", "forky"));
        assert!(!release_identifies_active_testing(Some("testing"), Some("duke"), "forky", "forky"));
    }

    #[test]
    fn stable_codename_is_not_assumed_to_be_testing() {
        assert!(!is_testing_suite_for_codename("bookworm", None));
        assert!(!is_testing_suite_for_codename("bookworm-security", None));
    }

    #[test]
    fn current_testing_codename_and_auxiliary_suites_are_recognized() {
        assert!(is_testing_suite_for_codename("forky", Some("forky")));
        assert!(is_testing_suite_for_codename("forky-security", Some("forky")));
        assert!(is_testing_suite_for_codename("forky-updates", Some("forky")));
        assert!(is_testing_suite_for_codename("testing-security", None));
        assert!(!is_testing_suite_for_codename("forky", Some("duke")));
    }

    #[test]
    fn deb822_preserves_testing_updates_suite_when_switching_to_testing() {
        let source = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: sid testing-updates\nComponents: main\n\n";
        let (updated, changed) = rewrite_deb822(source, "testing").unwrap();
        assert!(changed);
        assert!(updated.contains("Suites: testing testing-updates\n"));
    }

    #[test]
    fn deb822_maps_updates_pocket_to_main_sid_without_invalid_sid_updates() {
        let source = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing testing-updates\nComponents: main\n\n";
        let (updated, changed) = rewrite_deb822(source, "sid").unwrap();
        assert!(changed);
        assert!(updated.contains("Suites: sid\n"));
        assert!(!updated.contains("sid-updates"));
    }

    #[test]
    fn deb822_deduplicates_suites_after_mapping() {
        let source = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: sid testing testing-updates\nComponents: main\n\n";
        let (updated, _) = rewrite_deb822(source, "testing").unwrap();
        assert_eq!(stanza_suites(&updated), vec!["testing", "testing-updates"]);
    }

    #[test]
    fn symlink_source_classifier_ignores_unrelated_third_party_entries() {
        let source = "deb https://example.org/repo stable main\n";
        assert!(!file_has_managed_official_source(source, false));
    }

    #[test]
    fn symlink_source_classifier_detects_official_debian_entries() {
        let source = "deb http://deb.debian.org/debian sid main\n";
        assert!(file_has_managed_official_source(source, false));
    }

    #[test]
    fn symlink_source_classifier_detects_managed_disabled_security_entries() {
        let source = "# DCS-managed-security-disabled: deb http://security.debian.org/debian-security testing-security main\n";
        assert!(file_has_managed_official_source(source, false));
    }

    #[test]
    fn deb822_detects_mixed_official_and_third_party_uris() {
        let s = "Types: deb\nURIs: http://deb.debian.org/debian https://example.org/repo\nSuites: testing\nComponents: main\n\n";
        assert!(stanza_has_mixed_uris(s));
    }

    #[test]
    fn security_source_does_not_define_the_primary_channel() {
        let security_line = "deb http://security.debian.org/debian-security testing-security main";
        let archive_line = "deb http://deb.debian.org/debian sid main";
        assert!(line_is_security_source(security_line));
        assert!(!line_is_security_source(archive_line));
    }

    #[test]
    fn security_only_configuration_is_not_treated_as_an_active_archive() {
        let security = "Types: deb\nURIs: http://security.debian.org/debian-security\nSuites: testing-security\nComponents: main\n\n";
        let archive = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: sid\nComponents: main\n\n";
        assert!(!file_has_active_archive_source(security, true));
        assert!(file_has_active_archive_source(archive, true));
    }

    #[test]
    fn legacy_managed_list_migrates_to_existing_deb822_and_disables_list_entries() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\n# Debian Sid\ndeb http://deb.debian.org/debian sid main contrib non-free non-free-firmware\n";
        let sources = "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: sid\nComponents: main contrib non-free non-free-firmware\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\nEnabled: no\n";
        let (new_list, new_sources) = migrate_managed_legacy_list(list, Some(sources), "testing").unwrap();
        assert!(new_list.contains(MIGRATED_LINE_MARKER));
        assert!(!new_list.lines().any(|line| line_official_suite(line).is_some()));
        assert!(new_sources.contains("Suites: testing"));
        assert!(new_sources.contains("Enabled: yes"));
        assert!(new_sources.contains("Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg"));
        assert_eq!(deb822_blocks(&new_sources).iter().filter(|block| stanza_is_official(block)).count(), 1);
    }

    #[test]
    fn legacy_managed_list_creates_deb822_when_missing_and_preserves_options() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\ndeb [arch=amd64 signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] http://deb.debian.org/debian sid main contrib\n";
        let (new_list, new_sources) = migrate_managed_legacy_list(list, None, "testing").unwrap();
        assert!(new_list.contains(MIGRATED_LINE_MARKER));
        assert!(new_sources.contains("Types: deb"));
        assert!(new_sources.contains("Suites: testing"));
        assert!(new_sources.contains("Architectures: amd64"));
        assert!(new_sources.contains("Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg"));
    }

    #[test]
    fn legacy_migration_refuses_unknown_options_instead_of_losing_them() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\ndeb [foo=bar] http://deb.debian.org/debian sid main\n";
        assert!(migrate_managed_legacy_list(list, None, "testing").is_err());
    }

    #[test]
    fn migration_preserves_unrelated_third_party_lines_in_legacy_file() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\ndeb http://deb.debian.org/debian sid main\ndeb https://example.org/repo stable main\n";
        let (new_list, new_sources) = migrate_managed_legacy_list(list, None, "sid").unwrap();
        assert!(new_list.contains("deb https://example.org/repo stable main"));
        assert!(!new_list.lines().any(|line| line_official_suite(line).is_some()));
        assert!(new_sources.contains("URIs: http://deb.debian.org/debian"));
    }

    #[test]
    fn migration_does_not_enable_unrelated_disabled_official_stanzas() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\ndeb http://deb.debian.org/debian sid main\n";
        let sources = "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: sid\nComponents: main\nEnabled: no\n\nTypes: deb\nURIs: http://ftp.debian.org/debian/\nSuites: sid\nComponents: main\nEnabled: no\n";
        let (_, migrated) = migrate_managed_legacy_list(list, Some(sources), "testing").unwrap();
        let blocks = deb822_blocks(&migrated);
        assert!(blocks[0].contains("Enabled: yes"));
        assert!(blocks[1].contains("Enabled: no"));
        assert!(blocks[1].contains("ftp.debian.org"));
    }

}
