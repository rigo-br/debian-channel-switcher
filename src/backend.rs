use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[path = "backend/mirrors.rs"]
mod mirrors;

const BACKUP_ROOT: &str = "/var/backups/debian-channel-switcher";
const MARKER: &str = "# Disabled by Debian Channel Switcher (original preserved): ";
const SECURITY_STANZA_MARKER: &str = "# DCS-managed-disabled-security-source";
const UPDATES_ONLY_MARKER: &str = "# DCS-preserved-testing-updates-only";
const UPDATES_WITH_MAIN_MARKER: &str = "# DCS-preserved-testing-updates-with-main";
const SECURITY_LINE_MARKER: &str = "# DCS-managed-security-disabled: ";
const CDROM_STANZA_MARKER: &str = "# DCS-managed-disabled-cdrom-source";
const GPGV: &str = "/usr/bin/gpgv";
const DEBIAN_ARCHIVE_KEYRING: &str = "/usr/share/keyrings/debian-archive-keyring.gpg";

fn is_debian() -> Result<bool, String> {
    let data = fs::read_to_string("/etc/os-release")
        .map_err(|error| format!("Cannot read /etc/os-release: {error}"))?;
    Ok(data.lines().any(|line| line.trim() == "ID=debian"))
}

fn apt_files() -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let main_list = PathBuf::from("/etc/apt/sources.list");
    match fs::symlink_metadata(&main_list) {
        Ok(link_metadata) => {
            let metadata = if link_metadata.file_type().is_symlink() {
                fs::metadata(&main_list).map_err(|error| {
                    format!(
                        "Cannot resolve APT source symlink {}: {error}",
                        main_list.display()
                    )
                })?
            } else {
                link_metadata
            };
            if metadata.is_file() {
                files.push(main_list);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Cannot inspect {}: {error}", main_list.display())),
    }

    let source_dir = PathBuf::from("/etc/apt/sources.list.d");
    match fs::read_dir(&source_dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|error| {
                    format!("Cannot enumerate {}: {error}", source_dir.display())
                })?;
                let path = entry.path();
                if !matches!(
                    path.extension().and_then(|value| value.to_str()),
                    Some("list") | Some("sources")
                ) {
                    continue;
                }
                let link_metadata = fs::symlink_metadata(&path)
                    .map_err(|error| format!("Cannot inspect {}: {error}", path.display()))?;
                let metadata = if link_metadata.file_type().is_symlink() {
                    fs::metadata(&path).map_err(|error| {
                        format!(
                            "Cannot resolve APT source symlink {}: {error}",
                            path.display()
                        )
                    })?
                } else {
                    link_metadata
                };
                if metadata.is_file() {
                    files.push(path);
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Cannot read {}: {error}", source_dir.display())),
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn apt_list_prefix(uri: &str, legacy_list: bool) -> Option<String> {
    // Match APT's URItoFileName() behaviour for HTTP(S) archive URIs.
    // Legacy .list uses ParseQuoteWord, which decodes %XX before URI parsing;
    // Deb822 .sources passes URI values directly to the URI parser. Both then
    // drop scheme/user/password, quote unsafe bytes, and replace '/' with '_'.
    let raw_uri = uri.trim();
    // Literal query and fragment delimiters are not handled by this mapper.
    // Encoded delimiters remain path data after APT token decoding.
    if raw_uri.contains('?') || raw_uri.contains('#') {
        return None;
    }

    let decoded = if legacy_list {
        decode_apt_uri_escapes(raw_uri.as_bytes())
    } else {
        raw_uri.as_bytes().to_vec()
    };
    // ParseQuoteWord decodes these delimiters in legacy .list entries before
    // APT parses the URI. Their resulting query/fragment semantics are not
    // represented by the cache-prefix mapper, so reject them conservatively.
    if legacy_list && decoded.iter().any(|byte| matches!(byte, b'?' | b'#')) {
        return None;
    }
    let scheme_end = decoded.windows(3).position(|part| part == b"://")?;
    let scheme = &decoded[..scheme_end];
    if !scheme.eq_ignore_ascii_case(b"http") && !scheme.eq_ignore_ascii_case(b"https") {
        return None;
    }
    let rest = &decoded[scheme_end + 3..];

    // Locate the path separator without treating a slash inside an IPv6
    // bracketed literal as the end of the authority.
    let mut in_brackets = false;
    let mut path_start = None;
    for (index, byte) in rest.iter().copied().enumerate() {
        match byte {
            b'[' => in_brackets = true,
            b']' => in_brackets = false,
            b'/' if !in_brackets => {
                path_start = Some(index);
                break;
            }
            _ => {}
        }
    }
    let (authority, path) = match path_start {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, b"/".as_slice()), // APT normalizes an empty path to '/'.
    };

    // APT discards user information before serializing a cache filename.
    let authority = match authority.iter().rposition(|byte| *byte == b'@') {
        Some(index) => &authority[index + 1..],
        None => authority,
    };
    if authority.is_empty() || authority.iter().any(u8::is_ascii_whitespace) {
        return None;
    }

    // APT removes IPv6 brackets from Host before URItoFileName() serializes
    // it. A numeric port is retained and normalized as a decimal integer.
    let mut host_and_port = Vec::with_capacity(authority.len());
    if authority.first() == Some(&b'[') {
        let close = authority.iter().position(|byte| *byte == b']')?;
        let host = &authority[1..close];
        if host.is_empty() {
            return None;
        }
        host_and_port.extend_from_slice(host);
        let suffix = &authority[close + 1..];
        if !suffix.is_empty() {
            let port = suffix.strip_prefix(b":")?;
            let port = std::str::from_utf8(port).ok()?.parse::<u16>().ok()?;
            if port == 0 {
                return None;
            }
            host_and_port.extend_from_slice(format!(":{port}").as_bytes());
        }
    } else if let Some(colon) = authority.iter().rposition(|byte| *byte == b':') {
        let host = &authority[..colon];
        if host.is_empty() || host.contains(&b':') {
            return None; // Require brackets for IPv6 literals.
        }
        let port = std::str::from_utf8(&authority[colon + 1..])
            .ok()?
            .parse::<u16>()
            .ok()?;
        if port == 0 {
            return None;
        }
        host_and_port.extend_from_slice(host);
        host_and_port.extend_from_slice(format!(":{port}").as_bytes());
    } else {
        host_and_port.extend_from_slice(authority);
    }

    const QUOTED: &[u8] = br#"\|{}[]<>"^~_=!@#$%^&*"#;
    let mut input = Vec::with_capacity(host_and_port.len() + path.len());
    input.extend_from_slice(&host_and_port);
    input.extend_from_slice(path.strip_suffix(b"/").unwrap_or(path));

    let mut filename = String::with_capacity(input.len());
    for byte in input {
        if byte == b'/' {
            filename.push('_');
        } else if QUOTED.contains(&byte) || byte == b'%' || byte <= 0x20 || byte >= 0x7f {
            use std::fmt::Write as _;
            let _ = write!(filename, "%{byte:02x}");
        } else {
            filename.push(char::from(byte));
        }
    }

    if filename.is_empty() {
        return None;
    }
    Some(format!("{filename}_dists_"))
}

fn decode_apt_uri_escapes(input: &[u8]) -> Vec<u8> {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let mut decoded = Vec::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if input[index] == b'%' && index + 2 < input.len() {
            if let (Some(high), Some(low)) =
                (hex_value(input[index + 1]), hex_value(input[index + 2]))
            {
                decoded.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        decoded.push(input[index]);
        index += 1;
    }
    decoded
}

fn uncommented_apt_line(line: &str) -> &str {
    line.split_once('#')
        .map(|(source, _)| source)
        .unwrap_or(line)
        .trim()
}

fn release_field<'a>(release: &'a str, field: &str) -> Option<&'a str> {
    release.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case(field).then(|| value.trim())
    })
}

fn verify_debian_inrelease(path: &Path) -> bool {
    if !Path::new(GPGV).is_file() || !Path::new(DEBIAN_ARCHIVE_KEYRING).is_file() {
        return false;
    }

    Command::new(GPGV)
        .arg("--quiet")
        // gpgv ignores its default keyring whenever --keyring is supplied.
        // Do not pass --no-default-keyring: it is a gpg option, not gpgv.
        .arg("--keyring")
        .arg(DEBIAN_ARCHIVE_KEYRING)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn release_has_debian_identity(release: &str, uri: &str) -> bool {
    // Debian's primary archive uses Label: Debian. The separate security
    // archive intentionally uses Label: Debian-Security. Keep these identities
    // URI-specific so a signed security Release cannot be mistaken for the main
    // archive (or vice versa).
    let expected_label = if is_security_uri(uri) {
        "Debian-Security"
    } else {
        "Debian"
    };

    release_field(release, "Origin") == Some("Debian")
        && release_field(release, "Label") == Some(expected_label)
}

fn cached_debian_release(uri: &str, suite: Option<&str>, legacy_list: bool) -> Option<String> {
    let prefix = apt_list_prefix(uri, legacy_list)?;
    let entries = fs::read_dir("/var/lib/apt/lists").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(&prefix) || !name.ends_with("_InRelease") {
            continue;
        }
        let candidate = name.strip_prefix(&prefix)?.strip_suffix("_InRelease")?;
        if suite.is_some_and(|expected| expected != candidate) {
            continue;
        }
        let path = entry.path();
        // Do not trust Origin/Label alone: validate the clear-signed InRelease
        // against Debian's archive keyring, excluding the user's global keys.
        if !verify_debian_inrelease(&path) {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        if !release_has_debian_identity(&text, uri) {
            continue;
        }
        return Some(text);
    }
    None
}

fn uri_authority_and_path(uri: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = uri.trim().split_once("://")?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return None;
    }
    if rest.contains('?') || rest.contains('#') {
        return None;
    }
    let slash = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..slash];
    let path = if slash == rest.len() {
        "/"
    } else {
        &rest[slash..]
    };
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return None;
    }
    Some((authority, path.trim_end_matches('/')))
}

fn is_security_uri(uri: &str) -> bool {
    uri_authority_and_path(uri).is_some_and(|(_, path)| path.ends_with("/debian-security"))
}

fn is_known_debian_archive_uri(uri: &str) -> bool {
    let Some((authority, path)) = uri_authority_and_path(uri) else {
        return false;
    };

    // Canonical trust-anchor classification is intentionally limited to a
    // plain DNS authority: no credentials, non-default port, or IP literal.
    // Regional mirrors are recognized only through signed cached metadata.
    if authority.contains('@') || authority.contains(':') || authority.starts_with('[') {
        return false;
    }
    let host = authority.to_ascii_lowercase();
    matches!(
        (host.as_str(), path),
        ("deb.debian.org", "/debian")
            | ("ftp.debian.org", "/debian")
            | ("security.debian.org", "/debian-security")
            | ("deb.debian.org", "/debian-security")
    )
}

// Exact canonical Debian endpoints are explicit trust anchors. Their cached
// InRelease is checked by APT itself; this application performs an additional
// local signature check only for regional or otherwise non-canonical mirrors.
fn needs_cached_signature_verification(uri: &str) -> bool {
    !is_known_debian_archive_uri(uri)
}

fn is_official_uri(uri: &str, legacy_list: bool) -> bool {
    // The canonical Debian endpoints are an explicit trust anchor. Regional
    // and institutional mirrors must prove archive identity with a signed
    // InRelease validated against debian-archive-keyring.
    is_known_debian_archive_uri(uri) || cached_debian_release(uri, None, legacy_list).is_some()
}

fn archive_source_pairs_from_content(
    content: &str,
    is_sources: bool,
) -> Vec<(String, String, bool)> {
    let mut sources = Vec::new();
    if is_sources {
        for stanza in deb822_blocks(content) {
            if !stanza_enabled(&stanza) {
                continue;
            }
            let suites = stanza_suites(&stanza);
            for uri in stanza_uris(&stanza)
                .into_iter()
                .filter(|uri| is_official_uri(uri, false))
            {
                if suites.is_empty() {
                    sources.push((uri, String::new(), false));
                } else {
                    sources.extend(
                        suites
                            .iter()
                            .map(|suite| (uri.clone(), suite.clone(), false)),
                    );
                }
            }
        }
    } else {
        for line in content.lines() {
            let trimmed = uncommented_apt_line(line);
            if trimmed.is_empty() {
                continue;
            }
            let tokens: Vec<&str> = trimmed.split_whitespace().collect();
            if !matches!(tokens.first().copied(), Some("deb") | Some("deb-src")) {
                continue;
            }
            let Some(uri_pos) = tokens.iter().position(|token| is_official_uri(token, true)) else {
                continue;
            };
            let Some(uri) = tokens.get(uri_pos) else {
                continue;
            };
            let suite = tokens.get(uri_pos + 1).copied().unwrap_or("");
            sources.push(((*uri).to_string(), suite.to_string(), true));
        }
    }
    sources.sort();
    sources.dedup();
    sources
}

fn configured_archive_sources() -> Result<Vec<(String, String, bool)>, String> {
    let mut sources = Vec::new();
    for path in apt_files()? {
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
        let is_sources = path.extension().and_then(|value| value.to_str()) == Some("sources");
        sources.extend(archive_source_pairs_from_content(&text, is_sources));
    }
    sources.sort();
    sources.dedup();
    Ok(sources)
}

fn validate_official_source_signatures() -> Result<(), String> {
    let sources = configured_archive_sources()?;
    if sources.is_empty() {
        return Err("No verifiable Debian archive source was found. Refresh APT metadata and check the configured Debian sources; no files were changed.".into());
    }

    for (uri, suite, legacy_list) in sources {
        if suite.is_empty() {
            return Err(format!(
                "The Debian source '{}' has no suite field. Correct the APT source before switching; no files were changed.",
                uri
            ));
        }
        if !needs_cached_signature_verification(&uri) {
            continue;
        }
        if cached_debian_release(&uri, Some(&suite), legacy_list).is_none() {
            return Err(format!(
                "The cached InRelease for '{}' (suite '{}') failed Debian archive validation: metadata may be missing or stale, its signature may be invalid, or its signed Origin/Label may not match this repository. Run 'sudo apt update' and inspect APT errors; no files were changed.",
                uri, suite
            ));
        }
    }
    Ok(())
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
    let installed_codename = fs::read_to_string("/etc/os-release")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_CODENAME="))
        .map(|value| value.trim().trim_matches('"').to_string())?;
    // Match each cached Release to the exact URI + suite pair configured in
    // that source. Do not let stale metadata from a different mirror classify
    // an otherwise unrelated source as Testing.
    let Ok(sources) = configured_archive_sources() else {
        return None;
    };
    for (uri, candidate, legacy_list) in sources {
        if candidate != "testing" && candidate != installed_codename {
            continue;
        }
        let Some(text) = cached_debian_release(&uri, Some(&candidate), legacy_list) else {
            continue;
        };
        let suite = release_field(&text, "Suite");
        let codename = release_field(&text, "Codename");
        if release_identifies_active_testing(suite, codename, &candidate, &installed_codename) {
            return Some(installed_codename);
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

fn line_official_suite(line: &str) -> Option<String> {
    let trimmed = uncommented_apt_line(line);
    if trimmed.is_empty() {
        return None;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.first().copied() != Some("deb") && tokens.first().copied() != Some("deb-src") {
        return None;
    }
    let uri_pos = tokens.iter().position(|t| is_official_uri(t, true))?;
    tokens.get(uri_pos + 1).map(|s| (*s).to_string())
}

fn line_is_security_source(line: &str) -> bool {
    let tokens: Vec<&str> = uncommented_apt_line(line).split_whitespace().collect();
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
    stanza_uris(stanza)
        .iter()
        .any(|u| is_official_uri(u, false))
}

fn stanza_has_mixed_uris(stanza: &str) -> bool {
    let uris = stanza_uris(stanza);
    uris.iter().any(|u| is_official_uri(u, false))
        && uris.iter().any(|u| !is_official_uri(u, false))
}

fn stanza_enabled(stanza: &str) -> bool {
    !deb822_field_values(stanza, "Enabled")
        .iter()
        .any(|v| v.eq_ignore_ascii_case("no"))
}

fn is_managed_suite_for_codename(suite: &str, testing_codename: Option<&str>) -> bool {
    suite == "sid" || suite == "unstable" || is_testing_suite_for_codename(suite, testing_codename)
}

fn map_suite_for_target(suite: &str, security_uri: bool, target: &str) -> String {
    if security_uri || suite.ends_with("-security") {
        if target == "testing" {
            "testing-security".to_string()
        } else {
            "sid".to_string()
        }
    } else if suite.ends_with("-updates") {
        if target == "testing" {
            "testing-updates".to_string()
        } else {
            "sid".to_string()
        }
    } else {
        target.to_string()
    }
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
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks
}

fn stanza_has_security_uri(stanza: &str) -> bool {
    stanza_uris(stanza).iter().any(|u| is_security_uri(u))
}

fn stanza_has_archive_uri(stanza: &str) -> bool {
    stanza_uris(stanza)
        .iter()
        .any(|u| !is_security_uri(u) && is_official_uri(u, false))
}

#[cfg(test)]
fn replace_deb822_suites(stanza: &str, target: &str) -> Result<String, String> {
    let testing_codename = active_testing_codename();
    replace_deb822_suites_for_codename(stanza, target, testing_codename.as_deref())
}

fn replace_deb822_suites_for_codename(
    stanza: &str,
    target: &str,
    testing_codename: Option<&str>,
) -> Result<String, String> {
    let security = stanza_has_security_uri(stanza);
    let managed_security_disabled = stanza
        .lines()
        .any(|line| line.trim() == SECURITY_STANZA_MARKER);
    let preserved_updates_only = stanza
        .lines()
        .any(|line| line.trim() == UPDATES_ONLY_MARKER);
    let preserved_updates_with_main = stanza
        .lines()
        .any(|line| line.trim() == UPDATES_WITH_MAIN_MARKER);

    if security && stanza_has_archive_uri(stanza) {
        return Err("A Deb822 stanza combines Debian archive and security URIs. Split them into separate stanzas before switching; no files were changed.".into());
    }
    let suites = stanza_suites(stanza);
    if suites.is_empty()
        || suites
            .iter()
            .any(|suite| !is_managed_suite_for_codename(suite, testing_codename))
    {
        return Err("An active official Debian Deb822 source uses an unsupported suite. Resolve it manually before switching; no files were changed.".into());
    }

    // Sid has no updates pocket. Retain the original Testing pocket semantics
    // in a DCS comment so a later switch back can restore the correct suites.
    let has_updates_pocket = suites.iter().any(|suite| suite.ends_with("-updates"));
    let updates_only = suites.iter().all(|suite| suite.ends_with("-updates"));
    let mut mapped_suites: Vec<String> = if target == "testing" && preserved_updates_only {
        vec!["testing-updates".to_string()]
    } else if target == "testing" && preserved_updates_with_main {
        vec!["testing".to_string(), "testing-updates".to_string()]
    } else {
        Vec::new()
    };

    if mapped_suites.is_empty() {
        for suite in &suites {
            let mapped = map_suite_for_target(suite, security, target);
            if !mapped_suites.contains(&mapped) {
                mapped_suites.push(mapped);
            }
        }
    }

    let newline = if stanza.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_len = stanza
        .chars()
        .rev()
        .take_while(|character| *character == '\n' || *character == '\r')
        .count();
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
            if replacing {
                continue;
            }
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

        if security && target == "testing" && line.trim() == SECURITY_STANZA_MARKER {
            continue;
        }
        if target == "testing"
            && matches!(line.trim(), UPDATES_ONLY_MARKER | UPDATES_WITH_MAIN_MARKER)
        {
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

    if !security
        && target == "sid"
        && has_updates_pocket
        && !preserved_updates_only
        && !preserved_updates_with_main
    {
        out.push(if updates_only {
            UPDATES_ONLY_MARKER.to_string()
        } else {
            UPDATES_WITH_MAIN_MARKER.to_string()
        });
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
        || stanza
            .lines()
            .any(|line| line.trim() == CDROM_STANZA_MARKER)
    {
        return (stanza.to_string(), false);
    }
    let newline = if stanza.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_len = stanza
        .chars()
        .rev()
        .take_while(|c| *c == '\n' || *c == '\r')
        .count();
    let split_at = stanza.len().saturating_sub(trailing_len);
    let body = &stanza[..split_at];
    let trailing = &stanza[split_at..];
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    if let Some(index) = lines.iter().position(|line| {
        line.split_once(':')
            .map(|(key, _)| key.trim().eq_ignore_ascii_case("Enabled"))
            .unwrap_or(false)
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

// Build a conservative semantic identity for a stanza that has already passed
// the current transaction's official-source and mixed-URI checks. Keeping this
// helper independent of APT's cache avoids a second InRelease lookup after the
// suite rewrite, which could otherwise make mirror deduplication inconsistent.
// Field order and insignificant whitespace do not affect Deb822 meaning.
// Comments are merged when equivalent sources are consolidated, and manually
// disabled stanzas are deliberately excluded from deduplication.
fn deb822_identity_value(name: &str, value: &str) -> String {
    let mut tokens: Vec<String> = value.split_whitespace().map(str::to_string).collect();
    if matches!(
        name,
        "types"
            | "suites"
            | "components"
            | "architectures"
            | "architectures-add"
            | "architectures-remove"
            | "languages"
            | "languages-add"
            | "languages-remove"
            | "targets"
    ) {
        tokens.sort();
        tokens.dedup();
    }
    tokens.join(" ")
}

fn deb822_dedup_identity(stanza: &str) -> Option<String> {
    let dcs_managed_disabled = stanza
        .lines()
        .any(|line| matches!(line.trim(), SECURITY_STANZA_MARKER | CDROM_STANZA_MARKER));
    if !stanza_enabled(stanza) && !dcs_managed_disabled {
        return None;
    }

    let mut fields: Vec<(String, String)> = Vec::new();
    let mut current_field: Option<(String, String)> = None;
    for line in stanza.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            if let Some(field) = current_field.take() {
                fields.push(field);
            }
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            let Some((_, value)) = current_field.as_mut() else {
                return None;
            };
            if !value.is_empty() {
                value.push(' ');
            }
            value.push_str(line.trim());
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            if let Some(field) = current_field.take() {
                fields.push(field);
            }
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            current_field = Some((
                name.to_ascii_lowercase(),
                value.split_whitespace().collect::<Vec<_>>().join(" "),
            ));
        } else {
            // Do not merge malformed or unknown Deb822 content based on a
            // partial identity; leave such stanzas untouched.
            return None;
        }
    }
    if let Some(field) = current_field {
        fields.push(field);
    }
    for (name, value) in &mut fields {
        *value = deb822_identity_value(name, value);
    }
    fields.sort();

    let mut identity = String::new();
    for (name, value) in fields {
        identity.push_str(&format!(
            "F{}:{}{}:{};",
            name.len(),
            name,
            value.len(),
            value
        ));
    }
    Some(identity)
}

fn updates_marker_mode(stanza: &str) -> Option<&'static str> {
    if stanza
        .lines()
        .any(|line| line.trim() == UPDATES_WITH_MAIN_MARKER)
    {
        Some("with-main")
    } else if stanza
        .lines()
        .any(|line| line.trim() == UPDATES_ONLY_MARKER)
    {
        Some("only")
    } else {
        None
    }
}

fn set_updates_marker(stanza: &str, mode: Option<&str>) -> String {
    let newline = if stanza.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_len = stanza
        .chars()
        .rev()
        .take_while(|character| *character == '\n' || *character == '\r')
        .count();
    let split_at = stanza.len().saturating_sub(trailing_len);
    let mut lines: Vec<String> = stanza[..split_at].lines().map(str::to_string).collect();
    lines.retain(|line| !matches!(line.trim(), UPDATES_ONLY_MARKER | UPDATES_WITH_MAIN_MARKER));
    match mode {
        Some("only") => lines.push(UPDATES_ONLY_MARKER.to_string()),
        Some("with-main") => lines.push(UPDATES_WITH_MAIN_MARKER.to_string()),
        _ => {}
    }
    let mut result = lines.join(newline);
    result.push_str(&stanza[split_at..]);
    result
}

fn merge_deb822_duplicate_stanzas(existing: &str, duplicate: &str) -> String {
    let existing_mode = updates_marker_mode(existing);
    let duplicate_mode = updates_marker_mode(duplicate);
    let merged_mode = match (existing_mode, duplicate_mode) {
        (None, None) => None,
        (Some("only"), Some("only")) => Some("only"),
        (Some("with-main"), _) | (_, Some("with-main")) => Some("with-main"),
        _ => Some("with-main"),
    };

    let mut merged = existing.to_string();
    let mut new_comments = Vec::new();
    for line in duplicate.lines() {
        let trimmed = line.trim();
        if !line.starts_with('#')
            || matches!(trimmed, UPDATES_ONLY_MARKER | UPDATES_WITH_MAIN_MARKER)
            || merged
                .lines()
                .any(|existing_line| existing_line.trim() == trimmed)
            || new_comments
                .iter()
                .any(|comment: &String| comment == trimmed)
        {
            continue;
        }
        new_comments.push(trimmed.to_string());
    }

    if !new_comments.is_empty() {
        let newline = if merged.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let trailing_len = merged
            .chars()
            .rev()
            .take_while(|character| *character == '\n' || *character == '\r')
            .count();
        let split_at = merged.len().saturating_sub(trailing_len);
        let mut body = merged[..split_at].to_string();
        for comment in new_comments {
            if !body.is_empty() {
                body.push_str(newline);
            }
            body.push_str(&comment);
        }
        body.push_str(&merged[split_at..]);
        merged = body;
    }

    set_updates_marker(&merged, merged_mode)
}

#[cfg(test)]
fn rewrite_deb822(content: &str, target: &str) -> Result<(String, bool), String> {
    let testing_codename = active_testing_codename();
    rewrite_deb822_for_codename(content, target, testing_codename.as_deref())
}

fn rewrite_deb822_for_codename(
    content: &str,
    target: &str,
    testing_codename: Option<&str>,
) -> Result<(String, bool), String> {
    let mut changed = false;
    // The boolean records whether this stanza was positively classified as an
    // official, non-mixed source and rewritten in this transaction. Dedup only
    // those stanzas; third-party and manually disabled blocks remain untouched.
    let mut rewritten_blocks: Vec<(String, bool)> = Vec::new();
    for block in deb822_blocks(content) {
        if stanza_has_cdrom_uri(&block) {
            if stanza_uris(&block).len() > 1 {
                return Err("A Deb822 stanza combines a CD-ROM URI with other repositories. Split the stanza before switching; no files were changed.".into());
            }
            let (updated, was_changed) = disable_deb822_cdrom(&block);
            changed |= was_changed;
            rewritten_blocks.push((updated, false));
            continue;
        }
        let managed_security_disabled = block
            .lines()
            .any(|line| line.trim() == SECURITY_STANZA_MARKER);
        if (!stanza_enabled(&block) && !managed_security_disabled) || !stanza_is_official(&block) {
            rewritten_blocks.push((block, false));
            continue;
        }
        if stanza_has_mixed_uris(&block) {
            return Err("An active Deb822 stanza mixes official Debian and third-party URIs. Split it into separate stanzas before switching; no files were changed.".into());
        }
        let updated = replace_deb822_suites_for_codename(&block, target, testing_codename)?;
        changed |= updated != block;
        rewritten_blocks.push((updated, true));
    }

    // Different Testing suites can collapse to the same Sid suite. Consolidate
    // equivalent active official stanzas, but merge their comments and retain
    // reversible updates-pocket metadata so a later switch back restores the
    // original Testing suites rather than silently losing testing-updates.
    let mut unique_blocks: Vec<String> = Vec::new();
    let mut seen_identities: Vec<(String, usize)> = Vec::new();
    for (block, dedup_eligible) in rewritten_blocks {
        if dedup_eligible {
            let identity = deb822_dedup_identity(&block);
            if let Some(identity) = identity {
                if let Some((_, index)) = seen_identities.iter().find(|(seen, _)| seen == &identity)
                {
                    let index = *index;
                    unique_blocks[index] =
                        merge_deb822_duplicate_stanzas(&unique_blocks[index], &block);
                    // Removing an equivalent stanza always changes the file, even
                    // when the merged comments and markers are byte-for-byte equal.
                    changed = true;
                    continue;
                }
                seen_identities.push((identity, unique_blocks.len()));
            }
        }
        unique_blocks.push(block);
    }

    let mut output = String::new();
    for block in unique_blocks {
        output.push_str(&block);
    }
    Ok((output, changed))
}

#[cfg(test)]
fn rewrite_one_line_sources(content: &str, target: &str) -> Result<(String, bool), String> {
    let testing_codename = active_testing_codename();
    rewrite_one_line_sources_for_codename(content, target, testing_codename.as_deref())
}

fn rewrite_one_line_sources_for_codename(
    content: &str,
    target: &str,
    testing_codename: Option<&str>,
) -> Result<(String, bool), String> {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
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
        } else {
            original_line
        };

        // APT treats everything after '#' as a comment. Parse only the source
        // part, but retain the exact inline comment when rewriting the suite.
        let (source_text, comment_suffix) = if let Some(comment_pos) = line.find('#') {
            let before_comment = &line[..comment_pos];
            let trimmed_end = before_comment.trim_end();
            let spacing = &before_comment[trimmed_end.len()..];
            (
                trimmed_end.trim_start(),
                format!("{spacing}{}", &line[comment_pos..]),
            )
        } else {
            (line.trim(), String::new())
        };
        if source_text.is_empty() {
            out.push(line.to_string());
            continue;
        }
        let source_tokens: Vec<&str> = source_text.split_whitespace().collect();
        let is_source_line = matches!(
            source_tokens.first().copied(),
            Some("deb") | Some("deb-src")
        );
        let is_cdrom = is_source_line
            && source_tokens
                .iter()
                .skip(1)
                .any(|token| is_cdrom_uri(token));
        if is_cdrom {
            out.push(format!("{MARKER}{line}"));
            changed = true;
            continue;
        }

        let mut tokens: Vec<String> = source_tokens
            .iter()
            .map(|token| (*token).to_string())
            .collect();
        if !matches!(
            tokens.first().map(String::as_str),
            Some("deb") | Some("deb-src")
        ) {
            out.push(line.to_string());
            continue;
        }
        let Some(uri_pos) = tokens.iter().position(|token| is_official_uri(token, true)) else {
            out.push(line.to_string());
            continue;
        };
        let Some(suite_pos) = tokens.get(uri_pos + 1).map(|_| uri_pos + 1) else {
            return Err(
                "An official one-line Debian source has no suite field; no files were changed."
                    .into(),
            );
        };
        let suite = tokens[suite_pos].as_str();
        if !is_managed_suite_for_codename(suite, testing_codename) {
            return Err(format!("Official Debian source uses unsupported suite '{}'. Resolve it manually before switching; no files were changed.", suite));
        }
        let security = is_security_uri(&tokens[uri_pos]);
        if security && target == "sid" {
            out.push(format!("{SECURITY_LINE_MARKER}{line}"));
            changed = true;
            continue;
        }
        let mapped_suite = map_suite_for_target(suite, security, target);
        tokens[suite_pos] = mapped_suite;
        let updated = tokens.join(" ");
        let indent = &line[..line.len() - line.trim_start().len()];
        let updated_line = format!("{indent}{updated}{comment_suffix}");
        if updated_line != line || restored_security_line {
            changed = true;
        }
        out.push(updated_line);
    }
    let mut result = out.join(newline);
    if content.ends_with('\n') {
        result.push_str(newline);
    }
    Ok((result, changed))
}

fn file_has_active_archive_source(content: &str, is_sources: bool) -> bool {
    if is_sources {
        deb822_blocks(content).iter().any(|stanza| {
            stanza_enabled(stanza) && stanza_is_official(stanza) && !stanza_has_security_uri(stanza)
        })
    } else {
        content.lines().any(|line| {
            if line_official_suite(line).is_none() {
                return false;
            }
            let tokens: Vec<&str> = uncommented_apt_line(line).split_whitespace().collect();
            tokens
                .iter()
                .any(|token| is_official_uri(token, true) && !is_security_uri(token))
        })
    }
}

fn file_has_managed_official_source(content: &str, is_sources: bool) -> bool {
    if is_sources {
        deb822_blocks(content).iter().any(|stanza| {
            let managed_security_disabled = stanza
                .lines()
                .any(|line| line.trim() == SECURITY_STANZA_MARKER);
            (stanza_enabled(stanza) || managed_security_disabled) && stanza_is_official(stanza)
        })
    } else {
        content.lines().any(|line| {
            line_official_suite(line).is_some()
                || line.trim_start().starts_with(SECURITY_LINE_MARKER)
        })
    }
}

fn status() -> Result<&'static str, String> {
    if !is_debian()? {
        return Ok("not-debian");
    }
    let testing_codename = active_testing_codename();
    let mut testing = false;
    let mut sid = false;
    let mut unsupported = false;

    for path in apt_files()? {
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("Cannot read APT source {}: {error}", path.display()))?;
        match path.extension().and_then(|value| value.to_str()) {
            Some("sources") => {
                for stanza in deb822_blocks(&text) {
                    if !stanza_enabled(&stanza) || !stanza_is_official(&stanza) {
                        continue;
                    }
                    if stanza_has_mixed_uris(&stanza) {
                        unsupported = true;
                        continue;
                    }
                    if stanza_has_security_uri(&stanza) {
                        continue;
                    }
                    let suites = stanza_suites(&stanza);
                    if suites.is_empty() {
                        unsupported = true;
                    }
                    for suite in suites {
                        if suite == "sid" || suite == "unstable" {
                            sid = true;
                        } else if is_testing_suite_for_codename(&suite, testing_codename.as_deref())
                        {
                            testing = true;
                        } else {
                            unsupported = true;
                        }
                    }
                }
            }
            _ => {
                for line in text.lines() {
                    if let Some(suite) = line_official_suite(line) {
                        if line_is_security_source(line) {
                            continue;
                        }
                        if suite == "sid" || suite == "unstable" {
                            sid = true;
                        } else if is_testing_suite_for_codename(&suite, testing_codename.as_deref())
                        {
                            testing = true;
                        } else {
                            unsupported = true;
                        }
                    }
                }
            }
        }
    }

    if unsupported {
        return Ok("unsupported");
    }
    Ok(match (testing, sid) {
        (true, true) => "mixed",
        (true, false) => "testing",
        (false, true) => "sid",
        _ => "unknown",
    })
}

fn backup(path: &Path, stamp: &str) -> io::Result<()> {
    let rel = path.strip_prefix("/etc").unwrap_or(path);
    let dest = Path::new(BACKUP_ROOT).join(stamp).join(rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(path, dest)?;
    Ok(())
}

fn atomic_write(path: &Path, contents: &str) -> io::Result<()> {
    static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("dcs-tmp-{}-{sequence}", std::process::id()));
    let mut created_temp = false;
    let write_result = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        created_temp = true;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        if let Ok(metadata) = fs::metadata(path) {
            fs::set_permissions(&tmp, metadata.permissions())?;
        }
        fs::rename(&tmp, path)?;
        created_temp = false;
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
    if write_result.is_err() && created_temp {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

// Linux advisory lock: prevents two GUI/backend instances from rewriting APT
// sources at the same time. The kernel releases it automatically on exit.
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

struct SwitchLock {
    _file: fs::File,
}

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

fn commit_file_changes(
    changed_files: Vec<(PathBuf, Option<String>, String)>,
    summary: &str,
) -> Result<(), String> {
    if changed_files.is_empty() {
        return Err("No source-file changes were prepared.".into());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("System clock error while creating the backup ID: {error}"))?;
    let stamp = format!("{}-{}", now.as_secs(), now.subsec_nanos());

    for (path, original, _) in &changed_files {
        if original.is_some() {
            backup(path, &stamp)
                .map_err(|error| format!("Backup failed for {}: {error}", path.display()))?;
        }
    }

    let mut written: Vec<(PathBuf, Option<String>)> = Vec::new();
    for (path, original, new_content) in &changed_files {
        if let Err(error) = atomic_write(path, new_content) {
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
                return Err(format!(
                    "Could not update {}: {error}. All previously changed files were restored.",
                    path.display()
                ));
            }
            return Err(format!(
                "Could not update {}: {error}. IMPORTANT: rollback was incomplete for: {}. Restore the originals from {BACKUP_ROOT}/{stamp} before running apt update.",
                path.display(),
                rollback_errors.join("; ")
            ));
        }
        written.push((path.clone(), original.clone()));
    }

    println!("{summary} Backup: {BACKUP_ROOT}/{stamp}");
    Ok(())
}

#[cfg(test)]
fn parse_legacy_official_line(line: &str) -> Result<Option<String>, String> {
    let testing_codename = active_testing_codename();
    parse_legacy_official_line_for_codename(line, testing_codename.as_deref())
}

fn parse_legacy_official_line_for_codename(
    line: &str,
    testing_codename: Option<&str>,
) -> Result<Option<String>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(None);
    }
    // In one-line APT syntax, a hash starts an inline comment anywhere in
    // the line. Do not accidentally migrate comment words as Components.
    let source_line = uncommented_apt_line(trimmed);
    if source_line.is_empty() {
        return Ok(None);
    }
    let mut tokens: Vec<String> = source_line.split_whitespace().map(str::to_string).collect();
    if !matches!(
        tokens.first().map(String::as_str),
        Some("deb") | Some("deb-src")
    ) {
        return Ok(None);
    }
    let source_type = tokens.remove(0);
    let mut option_fields: Vec<(String, String)> = Vec::new();
    if tokens.first().is_some_and(|t| t.starts_with('[')) {
        let mut option = tokens.remove(0);
        while !option.ends_with(']') && !tokens.is_empty() {
            option.push(' ');
            option.push_str(&tokens.remove(0));
        }
        if !option.ends_with(']') {
            return Err(
                "Malformed options in a legacy Debian source; migration was cancelled.".into(),
            );
        }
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
                "include" => "Include",
                "exclude" => "Exclude",
                "pdiffs" => "PDiffs",
                "by-hash" => "By-Hash",
                "signed-by" => "Signed-By",
                "date-max-future" => "Date-Max-Future",
                "inrelease-path" => "InRelease-Path",
                "snapshot" => "Snapshot",
                "trusted" => "Trusted",
                "check-valid-until" => "Check-Valid-Until",
                "check-date" => "Check-Date",
                "valid-until-min" => "Valid-Until-Min",
                "valid-until-max" => "Valid-Until-Max",
                "allow-insecure" => "Allow-Insecure",
                "allow-weak" => "Allow-Weak",
                "allow-downgrade-to-insecure" => "Allow-Downgrade-To-Insecure",
                _ => return Err(format!("Legacy source option '{}' has no safe Deb822 mapping; migration was cancelled.", key)),
            };
            let normalized_value = if matches!(
                key.to_ascii_lowercase().as_str(),
                "arch"
                    | "arch+"
                    | "arch-"
                    | "lang"
                    | "target"
                    | "include"
                    | "exclude"
                    | "signed-by"
            ) {
                value.replace(',', " ")
            } else {
                value.to_string()
            };
            option_fields.push((field.to_string(), normalized_value));
        }
    }
    if tokens.len() < 2 {
        return Err("Malformed legacy Debian source: URI or suite is missing.".into());
    }
    let uri = tokens.remove(0);
    if !is_official_uri(&uri, true) {
        return Ok(None);
    }
    let old_suite = tokens.remove(0);
    if !is_managed_suite_for_codename(&old_suite, testing_codename) {
        return Err(format!("The legacy official Debian source uses unsupported suite '{}'; migration was cancelled to avoid silently changing its release track.", old_suite));
    }
    if tokens.is_empty() {
        return Err("The legacy official Debian source has no Components field; migration was cancelled to avoid creating an unusable Deb822 entry.".into());
    }
    let mut fields = vec![
        format!("Types: {source_type}"),
        format!("URIs: {uri}"),
        // Keep the original suite for identity matching. rewrite_deb822()
        // applies the requested target only after duplicate detection.
        format!("Suites: {old_suite}"),
    ];
    if !tokens.is_empty() {
        fields.push(format!("Components: {}", tokens.join(" ")));
    }
    for (key, value) in option_fields {
        fields.push(format!("{key}: {value}"));
    }
    Ok(Some(format!("{}\n\n", fields.join("\n"))))
}

fn deb822_source_identity_covers(existing: &str, generated: &str) -> bool {
    let tokens = |stanza: &str, field: &str| -> Vec<String> {
        deb822_field_values(stanza, field)
            .into_iter()
            .flat_map(|value| {
                value
                    .split_whitespace()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    let normalized_uris = |stanza: &str| -> Vec<String> {
        let mut values: Vec<String> = stanza_uris(stanza)
            .iter()
            .map(|uri| uri.trim_end_matches('/').to_string())
            .collect();
        values.sort();
        values.dedup();
        values
    };
    let same_values = |field: &str| {
        let mut left = tokens(existing, field);
        let mut right = tokens(generated, field);
        left.sort();
        right.sort();
        left == right
    };
    let required_options = [
        "Signed-By",
        "Architectures",
        "Architectures-Add",
        "Architectures-Remove",
        "Languages",
        "Languages-Add",
        "Languages-Remove",
        "Targets",
        "Include",
        "Exclude",
        "PDiffs",
        "By-Hash",
        "Trusted",
        "Check-Valid-Until",
        "Check-Date",
        "Date-Max-Future",
        "InRelease-Path",
        "Snapshot",
        "Valid-Until-Min",
        "Valid-Until-Max",
        "Allow-Insecure",
        "Allow-Weak",
        "Allow-Downgrade-To-Insecure",
    ];

    // A disabled source is not interchangeable with an active legacy entry,
    // unless DCS itself disabled it as a reversible Testing security source.
    let dcs_disabled_security = existing
        .lines()
        .any(|line| line.trim() == SECURITY_STANZA_MARKER);
    if !stanza_enabled(existing) && !dcs_disabled_security {
        return false;
    }

    let suites_match = same_values("Suites")
        || (dcs_disabled_security
            && stanza_has_security_uri(existing)
            && stanza_suites(existing).iter().all(|suite| suite == "sid")
            && stanza_suites(generated)
                .iter()
                .all(|suite| suite.ends_with("-security")));

    stanza_is_official(existing)
        && !stanza_has_mixed_uris(existing)
        && normalized_uris(existing) == normalized_uris(generated)
        && suites_match
        && tokens(generated, "Types")
            .iter()
            .all(|value| tokens(existing, "Types").contains(value))
        && tokens(generated, "Components")
            .iter()
            .all(|value| tokens(existing, "Components").contains(value))
        && required_options.iter().all(|field| same_values(field))
}

fn append_deb822_block(content: &mut String, block: &str) {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    if !content.is_empty() {
        let separator = format!("{newline}{newline}");
        if !content.ends_with(&separator) {
            if !content.ends_with(newline) {
                content.push_str(newline);
            }
            content.push_str(newline);
        }
    }
    let normalized_block = if newline == "\r\n" {
        block.replace("\n", "\r\n")
    } else {
        block.to_string()
    };
    content.push_str(&normalized_block);
}

#[cfg(test)]
fn migrate_managed_legacy_list(
    list_content: &str,
    existing_sources: Option<&str>,
    target: &str,
) -> Result<(String, String), String> {
    let testing_codename = active_testing_codename();
    migrate_managed_legacy_list_for_codename(
        list_content,
        existing_sources,
        target,
        testing_codename.as_deref(),
    )
}

fn migrate_managed_legacy_list_for_codename(
    list_content: &str,
    existing_sources: Option<&str>,
    target: &str,
    testing_codename: Option<&str>,
) -> Result<(String, String), String> {
    if !list_content.lines().any(|line| {
        line.trim() == "# Managed by Debian Channel Switcher. Manual edits may be overwritten."
    }) {
        return Err("The legacy .list file is not marked as managed by Debian Channel Switcher; migration was refused.".into());
    }
    let has_active_managed = list_content
        .lines()
        .any(|line| line_official_suite(line).is_some());
    if !has_active_managed {
        return Err("No active official source was found in the managed legacy .list file.".into());
    }

    let mut sources = existing_sources.unwrap_or("").to_string();
    let mut generated_blocks: Vec<String> = Vec::new();
    for line in list_content.lines() {
        let raw = line.trim_start();
        let candidate = if let Some(rest) = raw.strip_prefix(SECURITY_LINE_MARKER) {
            rest
        } else {
            raw
        };
        if let Some(stanza) = parse_legacy_official_line_for_codename(candidate, testing_codename)?
        {
            generated_blocks.push(stanza);
        }
    }
    if generated_blocks.is_empty() {
        return Err(
            "No migratable official Debian entries were found in the legacy .list file.".into(),
        );
    }

    // Keep existing Deb822 stanzas byte-for-byte. A disabled stanza may be
    // intentionally disabled by the administrator; identity matching below
    // will only reuse active sources or DCS-managed reversible security ones.
    let mut preserved_sources = String::new();
    for block in deb822_blocks(&sources) {
        preserved_sources.push_str(&block);
    }
    sources = preserved_sources;

    // Merge missing legacy entries rather than assuming that any existing
    // official stanza represents every entry in the old .list file.
    for generated in generated_blocks {
        let same_identity = deb822_blocks(&sources)
            .iter()
            .any(|existing| deb822_source_identity_covers(existing, &generated));
        if !same_identity {
            append_deb822_block(&mut sources, &generated);
        }
    }
    let (sources, _) = rewrite_deb822_for_codename(&sources, target, testing_codename)?;

    let newline = if list_content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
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
    if list_content.ends_with('\n') {
        migrated_list.push_str(newline);
    }
    Ok((migrated_list, sources))
}

fn switch(target: &str) -> Result<(), String> {
    if !is_debian()? {
        return Err("This application only supports Debian.".into());
    }
    if target != "testing" && target != "sid" {
        return Err("Unknown target channel.".into());
    }
    let _lock = SwitchLock::acquire()?;
    validate_official_source_signatures()?;
    // Capture Testing's codename once before rewriting any source file. Pure
    // rewrite helpers receive it explicitly so their behaviour is independent
    // of the host's live APT configuration (especially in regression tests).
    let testing_codename = active_testing_codename();

    let files = apt_files()?;
    let legacy_list_path = PathBuf::from("/etc/apt/sources.list.d").join(LEGACY_LIST_NAME);
    let canonical_sources_path =
        PathBuf::from("/etc/apt/sources.list.d").join(CANONICAL_SOURCES_NAME);
    let legacy_list = files.iter().find(|p| **p == legacy_list_path);
    let canonical_sources = files.iter().find(|p| **p == canonical_sources_path);
    let mut changed_files: Vec<(PathBuf, Option<String>, String)> = Vec::new();
    let mut has_active_official = false;
    let should_migrate = if let Some(path) = legacy_list {
        let metadata = fs::symlink_metadata(path)
            .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("{} is a symbolic link. Resolve it manually before migrating managed sources; no files were changed.", path.display()));
        }
        if let Ok(source_metadata) = fs::symlink_metadata(&canonical_sources_path) {
            if source_metadata.file_type().is_symlink() || !source_metadata.is_file() {
                return Err(format!("{} is not a regular file. Resolve it manually before migrating managed sources; no files were changed.", canonical_sources_path.display()));
            }
        }
        let content =
            fs::read_to_string(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        content
            .lines()
            .any(|line| line_official_suite(line).is_some())
            && content.lines().any(|line| {
                line.trim()
                    == "# Managed by Debian Channel Switcher. Manual edits may be overwritten."
            })
    } else {
        false
    };

    if should_migrate {
        let list_path = legacy_list.unwrap();
        let list_content = fs::read_to_string(list_path)
            .map_err(|e| format!("Cannot read {}: {e}", list_path.display()))?;
        let sources_content = if let Some(path) = canonical_sources {
            Some(
                fs::read_to_string(path)
                    .map_err(|e| format!("Cannot read {}: {e}", path.display()))?,
            )
        } else {
            None
        };
        let (new_list, new_sources) = migrate_managed_legacy_list_for_codename(
            &list_content,
            sources_content.as_deref(),
            target,
            testing_codename.as_deref(),
        )?;
        has_active_official = file_has_active_archive_source(&new_sources, true);
        // Activate/create the Deb822 source first; only then disable the old
        // .list entries. A crash between writes can at worst leave duplicate
        // equivalent entries, never leave the machine without its archive.
        if sources_content.as_deref() != Some(new_sources.as_str()) {
            changed_files.push((canonical_sources_path.clone(), sources_content, new_sources));
        }
        if new_list != list_content {
            changed_files.push((list_path.clone(), Some(list_content), new_list));
        }
    }

    for path in &files {
        if should_migrate && (path == &legacy_list_path || path == &canonical_sources_path) {
            continue;
        }
        let metadata = fs::symlink_metadata(path)
            .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
        let content =
            fs::read_to_string(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        let is_sources = path.extension().and_then(|s| s.to_str()) == Some("sources");
        let contains_managed_source = file_has_managed_official_source(&content, is_sources);
        if metadata.file_type().is_symlink() {
            if contains_managed_source {
                return Err(format!("{} is a symbolic link containing an official Debian source. Resolve it manually before switching; no files were changed.", path.display()));
            }
            continue;
        }
        let (new_content, changed) = if is_sources {
            rewrite_deb822_for_codename(&content, target, testing_codename.as_deref())
        } else {
            rewrite_one_line_sources_for_codename(&content, target, testing_codename.as_deref())
        }
        .map_err(|e| format!("Cannot safely process {}: {e}", path.display()))?;
        has_active_official |= file_has_active_archive_source(&new_content, is_sources);
        if changed {
            changed_files.push((path.clone(), Some(content), new_content));
        }
    }

    if !has_active_official {
        return Err("No active official Debian archive repository would remain after this change. No files were changed.".into());
    }
    if changed_files.is_empty() {
        println!("Official Debian repositories are already configured for {target}; no changes were needed.");
        return Ok(());
    }

    mirrors::validate_apt_configuration(&changed_files)?;
    commit_file_changes(
        changed_files,
        &format!(
            "Switched official Debian repositories to {target}. Legacy DCS .list entries were migrated to the canonical Deb822 .sources file where applicable. Third-party sources were preserved."
        ),
    )?;
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("status") => match status() {
            Ok(state) => println!("{state}"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        },
        Some("mirror-test") if args.len() == 1 => {
            let outcome = mirrors::current_archive_mirrors()
                .and_then(|current| mirrors::test_mirrors().map(|results| (current, results)));
            match outcome {
                Ok((current, results)) => {
                    let best = results.first().map(|result| result.url.as_str());
                    let already_best = best.is_some_and(|best| {
                        !current.is_empty()
                            && current
                                .iter()
                                .all(|configured| mirrors::same_mirror_identity(configured, best))
                    });
                    print!("CURRENT");
                    for mirror in &current {
                        print!("\t{mirror}");
                    }
                    println!();
                    println!("SAME\t{already_best}");
                    for result in results {
                        println!(
                            "{}\t{:.3}\t{:.1}\t{}",
                            result.url,
                            result.speed_mib_s,
                            result.latency_ms,
                            result.downloaded_bytes
                        );
                    }
                }
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
        }
        Some("set-mirror") if args.len() == 2 => {
            if !is_root() {
                eprintln!("Administrative privileges are required.");
                std::process::exit(1);
            }
            if let Err(error) = mirrors::set_mirror(&args[1]) {
                eprintln!("{error}");
                std::process::exit(1);
            }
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
            eprintln!("Usage: dcs-backend status | mirror-test | set-mirror <official-url> | switch <testing|sid>");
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
    fn one_line_sources_do_not_parse_or_modify_inline_comments() {
        let source = "  deb http://deb.debian.org/debian sid main   # note https://example.org/repo stable\n";
        let (updated, changed) = rewrite_one_line_sources(source, "testing").unwrap();
        assert!(changed);
        assert_eq!(updated, "  deb http://deb.debian.org/debian testing main   # note https://example.org/repo stable\n");
        assert_eq!(
            line_official_suite(
                "deb https://example.org/repo stable main # https://deb.debian.org/debian sid"
            ),
            None
        );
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
    fn one_line_sources_are_idempotent_when_updates_pocket_already_targets_testing() {
        let source = "deb http://deb.debian.org/debian testing-updates main\n";
        let (updated, changed) = rewrite_one_line_sources(source, "testing").unwrap();
        // The source already has the correct Testing updates suite. The
        // rewrite must preserve it and report no file change so the caller
        // can finish as a successful no-op without making a backup or write.
        assert!(!changed);
        assert_eq!(updated, source);
    }

    #[test]
    fn one_line_sources_map_updates_pocket_to_sid_without_sid_updates() {
        let source = "deb http://deb.debian.org/debian testing-updates main\n";
        let (updated, changed) = rewrite_one_line_sources(source, "sid").unwrap();
        assert!(changed);
        assert_eq!(updated, "deb http://deb.debian.org/debian sid main\n");
    }

    #[test]
    fn cdrom_sources_are_disabled_and_preserved_during_switch() {
        let source = "deb cdrom://[Debian GNU/Linux] forky main non-free-firmware\ndeb http://deb.debian.org/debian sid main\n";
        let (updated, changed) = rewrite_one_line_sources(source, "testing").unwrap();
        assert!(changed);
        assert!(updated
            .contains("# Disabled by Debian Channel Switcher (original preserved): deb cdrom://"));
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
        let source =
            "Types: deb\nURIs: cdrom://[Debian GNU/Linux]\nSuites: forky\nComponents: main\n\n";
        let (updated, changed) = rewrite_deb822(source, "sid").unwrap();
        assert!(changed);
        assert!(updated.contains("URIs: cdrom://[Debian GNU/Linux]"));
        assert!(updated.contains("Enabled: no"));
        assert!(updated.contains(CDROM_STANZA_MARKER));
    }

    #[test]
    fn deb822_disables_legacy_cdrom_scheme_without_double_slash() {
        let source =
            "Types: deb\nURIs: cdrom:[Debian GNU/Linux]\nSuites: sid\nComponents: main\n\n";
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
        assert!(updated.contains(
            "# Disabled by Debian Channel Switcher (original preserved): deb [arch=amd64] cdrom:"
        ));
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
    fn apt_list_prefix_matches_apt_uri_to_filename_rules() {
        assert_eq!(
            apt_list_prefix("http://deb.debian.org/debian/", true),
            Some("deb.debian.org_debian_dists_".to_string())
        );
        assert_eq!(
            apt_list_prefix("https://mirrors.ic.unicamp.br/debian/", true),
            Some("mirrors.ic.unicamp.br_debian_dists_".to_string())
        );
        // APT keeps the port separator; it does not replace ':' with '_'.
        assert_eq!(
            apt_list_prefix("http://mirror.example:8080/debian", true),
            Some("mirror.example:8080_debian_dists_".to_string())
        );
        // APT strips credentials, removes IPv6 brackets and percent-quotes
        // unsafe filename bytes (rather than prefixing them with backslashes).
        assert_eq!(
            apt_list_prefix("https://user:secret@mirror.example/repo_one/", true),
            Some("mirror.example_repo%5fone_dists_".to_string())
        );
        assert_eq!(
            apt_list_prefix("https://[2001:db8::1]:8443/debian/", true),
            Some("2001:db8::1:8443_debian_dists_".to_string())
        );
        assert_eq!(
            apt_list_prefix("https://mirror.example/repo%20one/", true),
            Some("mirror.example_repo%20one_dists_".to_string())
        );
        assert_eq!(
            apt_list_prefix("https://mirror.example/repo%2fone/", true),
            Some("mirror.example_repo_one_dists_".to_string())
        );
        // Deb822 does not use ParseQuoteWord: the literal '%' is quoted by
        // APT's URItoFileName(), unlike the legacy .list parser above.
        assert_eq!(
            apt_list_prefix("https://mirror.example/repo%2fone/", false),
            Some("mirror.example_repo%252fone_dists_".to_string())
        );
        assert_eq!(
            apt_list_prefix("https://mirror.example/caf%C3%A9/", true),
            Some("mirror.example_caf%c3%a9_dists_".to_string())
        );
        assert_eq!(
            apt_list_prefix("https://mirror.example/opaque%FF/", true),
            Some("mirror.example_opaque%ff_dists_".to_string())
        );
    }

    #[test]
    fn apt_list_prefix_refuses_unsupported_or_ambiguous_uri_schemes() {
        assert_eq!(apt_list_prefix("ftp://mirror.example/debian", true), None);
        assert_eq!(apt_list_prefix("file:///srv/debian", true), None);
        assert_eq!(
            apt_list_prefix("https://mirror.example/debian?token=x", true),
            None
        );
        assert_eq!(
            apt_list_prefix("https://mirror.example/debian#fragment", true),
            None
        );
        assert_eq!(
            apt_list_prefix("https://mirror.example/debian%3ftoken", true),
            None
        );
        assert_eq!(
            apt_list_prefix("https://mirror.example/debian%23fragment", true),
            None
        );
    }

    #[test]
    fn configured_source_parser_keeps_each_uri_and_suite_pair_together() {
        let legacy = "deb http://deb.debian.org/debian testing main\ndeb https://example.org/repo stable main # reference https://deb.debian.org/debian sid\n";
        assert_eq!(
            archive_source_pairs_from_content(legacy, false),
            vec![(
                "http://deb.debian.org/debian".to_string(),
                "testing".to_string(),
                true
            )]
        );

        let deb822 = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing forky\nComponents: main\n\n";
        assert_eq!(
            archive_source_pairs_from_content(deb822, true),
            vec![
                (
                    "http://deb.debian.org/debian".to_string(),
                    "forky".to_string(),
                    false
                ),
                (
                    "http://deb.debian.org/debian".to_string(),
                    "testing".to_string(),
                    false
                ),
            ]
        );
    }

    #[test]
    fn release_field_parses_debian_archive_identity() {
        let release = "Origin: Debian\nLabel: Debian\nSuite: testing\nCodename: forky\n";
        assert_eq!(release_field(release, "Origin"), Some("Debian"));
        assert_eq!(release_field(release, "Suite"), Some("testing"));
        assert_eq!(release_field(release, "Codename"), Some("forky"));
        assert!(release_has_debian_identity(
            release,
            "https://deb.debian.org/debian/"
        ));
        assert!(!release_has_debian_identity(
            release,
            "https://security.debian.org/debian-security/"
        ));
        assert!(!release_has_debian_identity(
            "Origin: Debian\nLabel: Example\n",
            "https://deb.debian.org/debian/"
        ));
    }

    #[test]
    fn debian_security_release_uses_security_specific_label() {
        // The live Debian forky-security InRelease declares Origin: Debian and
        // Label: Debian-Security; this is distinct from the primary archive.
        let release = "Origin: Debian\nLabel: Debian-Security\nSuite: testing-security\nCodename: forky-security\n";
        assert!(release_has_debian_identity(
            release,
            "https://security.debian.org/debian-security/"
        ));
        assert!(!release_has_debian_identity(
            release,
            "https://deb.debian.org/debian/"
        ));
        assert!(!release_has_debian_identity(
            "Origin: Example\nLabel: Debian-Security\n",
            "https://security.debian.org/debian-security/"
        ));
    }

    #[test]
    fn unsigned_release_metadata_is_not_accepted_as_a_debian_mirror() {
        let path = std::env::temp_dir().join(format!(
            "dcs-unsigned-inrelease-{}-{}.InRelease",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, "Origin: Debian\nLabel: Debian\nSuite: testing\n").unwrap();
        assert!(!verify_debian_inrelease(&path));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn only_known_debian_hosts_bypass_regional_mirror_signature_lookup() {
        assert!(is_known_debian_archive_uri(
            "https://deb.debian.org/debian/"
        ));
        assert!(is_known_debian_archive_uri(
            "https://security.debian.org/debian-security/"
        ));
        assert!(!is_known_debian_archive_uri(
            "https://mirror.example/debian/"
        ));
        assert!(!is_known_debian_archive_uri(
            "https://deb.debian.org/attacker/"
        ));
    }

    #[test]
    fn canonical_archive_classification_requires_http_or_https_and_plain_authority() {
        assert!(is_known_debian_archive_uri("https://deb.debian.org/debian"));
        assert!(is_known_debian_archive_uri("http://deb.debian.org/debian"));
        assert!(!is_known_debian_archive_uri("ftp://deb.debian.org/debian"));
        assert!(!is_known_debian_archive_uri("file://deb.debian.org/debian"));
        assert!(!is_official_uri("ftp://deb.debian.org/debian", true));
        assert!(!is_official_uri("file://deb.debian.org/debian", true));
        assert!(!is_known_debian_archive_uri(
            "https://deb.debian.org:8443/debian"
        ));
        assert!(!is_known_debian_archive_uri(
            "https://user@deb.debian.org/debian"
        ));
    }

    #[test]
    fn canonical_debian_endpoints_do_not_require_a_second_cached_signature_check() {
        for uri in [
            "http://deb.debian.org/debian/",
            "https://deb.debian.org/debian/",
            "http://security.debian.org/debian-security/",
            "https://security.debian.org/debian-security/",
            "https://ftp.debian.org/debian/",
        ] {
            assert!(
                !needs_cached_signature_verification(uri),
                "canonical Debian endpoint unexpectedly requires cached metadata: {uri}"
            );
        }
    }

    #[test]
    fn regional_mirrors_still_require_cached_signature_verification() {
        assert!(needs_cached_signature_verification(
            "https://mirrors.ic.unicamp.br/debian/"
        ));
        assert!(needs_cached_signature_verification(
            "https://mirror.example/debian-security/"
        ));
    }

    #[test]
    fn security_uri_detection_uses_path_not_a_fixed_hostname_list() {
        assert!(is_security_uri("https://mirror.example/debian-security/"));
        assert!(!is_security_uri("https://mirror.example/debian/"));
    }

    #[test]
    fn deb_debian_org_security_uri_is_official_and_classified_as_security() {
        for uri in [
            "http://deb.debian.org/debian-security",
            "https://deb.debian.org/debian-security/",
            "http://security.debian.org/debian-security",
            "https://security.debian.org/debian-security/",
        ] {
            assert!(
                is_official_uri(uri, true),
                "URI not recognized as official: {uri}"
            );
            assert!(
                is_security_uri(uri),
                "URI not recognized as security: {uri}"
            );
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
        assert!(
            testing.starts_with("deb https://deb.debian.org/debian-security testing-security main")
        );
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
        assert!(testing
            .starts_with("deb http://security.debian.org/debian-security testing-security main"));
    }

    #[test]
    fn deb822_security_source_can_be_restored_after_sid() {
        let s = "Types: deb\nURIs: http://security.debian.org/debian-security/\nSuites: testing-security\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n";
        let (sid, changed) = rewrite_deb822(s, "sid").unwrap();
        assert!(changed);
        assert!(sid.contains("Enabled: no"));
        assert!(sid.contains(SECURITY_STANZA_MARKER));
        let (testing, changed_back) =
            rewrite_deb822_for_codename(&sid, "testing", Some("forky")).unwrap();
        assert!(changed_back);
        assert!(testing.contains("Suites: testing-security"));
        assert!(testing.contains("Enabled: yes"));
        assert!(!testing.contains(SECURITY_STANZA_MARKER));
        assert!(testing.contains("Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg"));
    }

    #[test]
    fn stale_testing_metadata_does_not_classify_an_unconfigured_suite() {
        assert!(!release_identifies_active_testing(
            Some("testing"),
            Some("forky"),
            "sid",
            "forky"
        ));
    }

    #[test]
    fn testing_metadata_must_match_the_active_source_suite() {
        assert!(release_identifies_active_testing(
            Some("testing"),
            Some("forky"),
            "forky",
            "forky"
        ));
        assert!(release_identifies_active_testing(
            Some("testing"),
            Some("forky"),
            "testing",
            "forky"
        ));
        assert!(!release_identifies_active_testing(
            Some("unstable"),
            Some("forky"),
            "forky",
            "forky"
        ));
        assert!(!release_identifies_active_testing(
            Some("testing"),
            Some("duke"),
            "forky",
            "forky"
        ));
    }

    #[test]
    fn stable_codename_is_not_assumed_to_be_testing() {
        assert!(!is_testing_suite_for_codename("bookworm", None));
        assert!(!is_testing_suite_for_codename("bookworm-security", None));
    }

    #[test]
    fn rewrite_does_not_assume_an_unverified_testing_codename() {
        let source =
            "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: forky\nComponents: main\n\n";
        assert!(rewrite_deb822_for_codename(source, "sid", None).is_err());
        assert!(rewrite_deb822_for_codename(source, "sid", Some("forky")).is_ok());
    }

    #[test]
    fn one_line_rewrite_uses_explicit_verified_testing_codename() {
        let source = "deb https://deb.debian.org/debian forky-updates main\n";
        assert!(rewrite_one_line_sources_for_codename(source, "sid", None).is_err());
        let (sid, changed) =
            rewrite_one_line_sources_for_codename(source, "sid", Some("forky")).unwrap();
        assert!(changed);
        assert_eq!(sid, "deb https://deb.debian.org/debian sid main\n");
    }

    #[test]
    fn current_testing_codename_and_auxiliary_suites_are_recognized() {
        assert!(is_testing_suite_for_codename("forky", Some("forky")));
        assert!(is_testing_suite_for_codename(
            "forky-security",
            Some("forky")
        ));
        assert!(is_testing_suite_for_codename(
            "forky-updates",
            Some("forky")
        ));
        assert!(is_testing_suite_for_codename("testing-security", None));
        assert!(!is_testing_suite_for_codename("forky", Some("duke")));
    }

    #[test]
    fn shared_suite_mapper_preserves_updates_and_security_pockets() {
        assert_eq!(
            map_suite_for_target("testing-updates", false, "testing"),
            "testing-updates"
        );
        assert_eq!(map_suite_for_target("forky-updates", false, "sid"), "sid");
        assert_eq!(
            map_suite_for_target("testing-security", false, "testing"),
            "testing-security"
        );
        assert_eq!(
            map_suite_for_target("testing-security", false, "sid"),
            "sid"
        );
        assert_eq!(
            map_suite_for_target("sid", true, "testing"),
            "testing-security"
        );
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
    fn deb822_consolidates_separate_main_and_updates_stanzas_for_sid_and_restores_them() {
        let source = concat!(
            "# Modernized from /etc/apt/sources.list\n",
            "Types: deb deb-src\n",
            "URIs: http://deb.debian.org/debian/\n",
            "Suites: forky\n",
            "Components: main non-free-firmware\n",
            "Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n",
            "# Modernized from /etc/apt/sources.list\n",
            "Types: deb deb-src\n",
            "URIs: http://deb.debian.org/debian/\n",
            "Suites: forky-updates\n",
            "Components: main non-free-firmware\n",
            "Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n",
            "# Modernized from /etc/apt/sources.list\n",
            "Types: deb deb-src\n",
            "URIs: http://security.debian.org/debian-security/\n",
            "Suites: forky-security\n",
            "Components: main non-free-firmware\n",
            "Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n",
        );

        let (sid, changed) = rewrite_deb822_for_codename(source, "sid", Some("forky")).unwrap();
        assert!(changed);
        let sid_blocks = deb822_blocks(&sid);
        let active_archive_blocks: Vec<_> = sid_blocks
            .iter()
            .filter(|block| stanza_enabled(block) && stanza_has_archive_uri(block))
            .collect();
        let security_blocks: Vec<_> = sid_blocks
            .iter()
            .filter(|block| stanza_has_security_uri(block))
            .collect();

        assert_eq!(active_archive_blocks.len(), 1);
        assert_eq!(stanza_suites(active_archive_blocks[0]), vec!["sid"]);
        assert!(active_archive_blocks[0].contains(UPDATES_WITH_MAIN_MARKER));
        assert_eq!(security_blocks.len(), 1);
        assert!(!stanza_enabled(security_blocks[0]));
        assert!(security_blocks[0].contains(SECURITY_STANZA_MARKER));

        let (testing, changed_back) =
            rewrite_deb822_for_codename(&sid, "testing", Some("forky")).unwrap();
        assert!(changed_back);
        let testing_blocks = deb822_blocks(&testing);
        let active_testing_archive: Vec<_> = testing_blocks
            .iter()
            .filter(|block| stanza_enabled(block) && stanza_has_archive_uri(block))
            .collect();
        assert_eq!(active_testing_archive.len(), 1);
        assert_eq!(
            stanza_suites(active_testing_archive[0]),
            vec!["testing", "testing-updates"]
        );
        assert!(!testing.contains(UPDATES_WITH_MAIN_MARKER));
        assert!(!testing.contains(SECURITY_STANZA_MARKER));
        assert!(testing.contains("Enabled: yes"));

        let (again, changed_again) =
            rewrite_deb822_for_codename(&sid, "sid", Some("forky")).unwrap();
        assert!(!changed_again);
        assert_eq!(again, sid);
    }

    #[test]
    fn deb822_updates_only_stanza_is_restored_as_testing_updates() {
        let source = "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: forky-updates\nComponents: main\n\n";
        let (sid, changed) = rewrite_deb822_for_codename(source, "sid", Some("forky")).unwrap();
        assert!(changed);
        assert!(sid.contains(UPDATES_ONLY_MARKER));
        assert_eq!(stanza_suites(&sid), vec!["sid"]);

        let (testing, changed_back) =
            rewrite_deb822_for_codename(&sid, "testing", Some("forky")).unwrap();
        assert!(changed_back);
        assert_eq!(stanza_suites(&testing), vec!["testing-updates"]);
        assert!(!testing.contains(UPDATES_ONLY_MARKER));
    }

    #[test]
    fn deb822_deduplicates_duplicate_sid_stanzas_from_a_previous_switch() {
        let source = concat!(
            "# Modernized from /etc/apt/sources.list\n",
            "Types: deb deb-src\n",
            "URIs: http://deb.debian.org/debian/\n",
            "Suites: sid\n",
            "Components: main non-free-firmware\n",
            "Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n",
            "# Modernized from /etc/apt/sources.list\n",
            "Types: deb deb-src\n",
            "URIs: http://deb.debian.org/debian/\n",
            "Suites: sid\n",
            "Components: main non-free-firmware\n",
            "Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n",
            "Types: deb deb-src\n",
            "URIs: http://deb.debian.org/debian/\n",
            "Suites: sid\n",
            "Components: main non-free-firmware\n",
            "Enabled: no\n\n",
        );

        let (updated, changed) = rewrite_deb822_for_codename(&source, "sid", None).unwrap();
        assert!(changed);
        let blocks = deb822_blocks(&updated);
        let active: Vec<_> = blocks
            .iter()
            .filter(|block| stanza_enabled(block) && stanza_has_archive_uri(block))
            .collect();
        let disabled: Vec<_> = blocks
            .iter()
            .filter(|block| !stanza_enabled(block) && stanza_has_archive_uri(block))
            .collect();
        assert_eq!(active.len(), 1);
        assert_eq!(disabled.len(), 1);
        assert_eq!(stanza_suites(active[0]), vec!["sid"]);
        assert!(
            active[0]
                .matches("# Modernized from /etc/apt/sources.list")
                .count()
                == 1
        );

        let (again, changed_again) = rewrite_deb822_for_codename(&updated, "sid", None).unwrap();
        assert!(!changed_again);
        assert_eq!(again, updated);
    }

    #[test]
    fn deb822_deduplication_normalizes_order_of_set_valued_fields() {
        let source = concat!(
            "Types: deb deb-src\nURIs: http://deb.debian.org/debian\n",
            "Suites: sid\nComponents: main non-free-firmware\n\n",
            "Components: non-free-firmware main\nSuites: sid\n",
            "URIs: http://deb.debian.org/debian\nTypes: deb-src deb\n\n",
        );
        let (updated, changed) = rewrite_deb822_for_codename(&source, "sid", None).unwrap();
        assert!(changed);
        assert_eq!(deb822_blocks(&updated).len(), 1);
    }

    #[test]
    fn deb822_deduplication_merges_distinct_comments_and_preserves_user_disabled_stanzas() {
        let source = concat!(
            "# Primary mirror\n",
            "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: sid\nComponents: main\n\n",
            "# Keep this separate for a reason\n",
            "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: sid\nComponents: main\n\n",
            "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: sid\nComponents: main\nEnabled: no\n\n",
        );
        let (updated, changed) = rewrite_deb822(source, "sid").unwrap();
        assert!(changed);
        assert_eq!(deb822_blocks(&updated).len(), 2);
        assert!(updated.contains("# Primary mirror"));
        assert!(updated.contains("# Keep this separate for a reason"));
        assert!(updated.contains("Enabled: no"));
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
        let archive =
            "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: sid\nComponents: main\n\n";
        assert!(!file_has_active_archive_source(security, true));
        assert!(file_has_active_archive_source(archive, true));
    }

    #[test]
    fn legacy_migration_preserves_updates_pocket_when_target_is_testing() {
        let line = "deb http://deb.debian.org/debian testing-updates main";
        let generated = parse_legacy_official_line(line).unwrap().unwrap();
        assert!(generated.contains("Suites: testing-updates\n"));
    }

    #[test]
    fn legacy_migration_does_not_parse_inline_comments_as_components() {
        let line = "deb http://deb.debian.org/debian sid main contrib # Debian archive source";
        let generated = parse_legacy_official_line(line).unwrap().unwrap();
        assert!(generated.contains("Components: main contrib\n"));
        assert!(!generated.contains("Debian archive source"));
    }

    #[test]
    fn legacy_migration_accepts_only_the_verified_testing_codename() {
        let line = "deb https://deb.debian.org/debian forky-updates main";
        assert!(parse_legacy_official_line_for_codename(line, None).is_err());
        let generated = parse_legacy_official_line_for_codename(line, Some("forky"))
            .unwrap()
            .unwrap();
        assert!(generated.contains("Suites: forky-updates\n"));
    }

    #[test]
    fn legacy_migration_refuses_to_rewrite_stable_or_unknown_suites() {
        let line = "deb http://deb.debian.org/debian stable main";
        assert!(parse_legacy_official_line(line).is_err());
    }

    #[test]
    fn deb822_identity_does_not_ignore_existing_architecture_restrictions() {
        let existing = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\nArchitectures: amd64\n\n";
        let generated =
            "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\n\n";
        assert!(!deb822_source_identity_covers(existing, generated));
    }

    #[test]
    fn deb822_identity_requires_matching_security_options() {
        let existing = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n";
        let generated =
            "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\n\n";
        assert!(!deb822_source_identity_covers(existing, generated));
    }

    #[test]
    fn deb822_identity_requires_exact_uri_set() {
        let existing = "Types: deb\nURIs: http://deb.debian.org/debian https://example.org/repo\nSuites: testing\nComponents: main\n\n";
        let generated =
            "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\n\n";
        assert!(!deb822_source_identity_covers(existing, generated));
    }

    #[test]
    fn deb822_identity_does_not_reuse_user_disabled_sources() {
        let existing = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\nEnabled: no\n\n";
        let generated =
            "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\n\n";
        assert!(!deb822_source_identity_covers(existing, generated));
    }

    #[test]
    fn legacy_managed_list_migrates_to_existing_deb822_and_disables_list_entries() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\n# Debian Sid\ndeb http://deb.debian.org/debian sid main contrib non-free non-free-firmware\n";
        let sources = "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: sid\nComponents: main contrib non-free non-free-firmware\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\nEnabled: no\n";
        let (new_list, new_sources) =
            migrate_managed_legacy_list(list, Some(sources), "testing").unwrap();
        assert!(new_list.contains(MIGRATED_LINE_MARKER));
        assert!(!new_list
            .lines()
            .any(|line| line_official_suite(line).is_some()));
        assert!(new_sources.contains("Suites: testing"));
        assert!(new_sources.contains("Enabled: no"));
        assert!(new_sources.contains("Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg"));
        let blocks = deb822_blocks(&new_sources);
        assert_eq!(
            blocks
                .iter()
                .filter(|block| stanza_is_official(block))
                .count(),
            2
        );
        assert!(blocks
            .iter()
            .any(|block| stanza_is_official(block) && stanza_enabled(block)));
    }

    #[test]
    fn legacy_migration_separates_new_stanzas_from_existing_deb822_content() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\ndeb http://deb.debian.org/debian sid main\n";
        let existing =
            "Types: deb\nURIs: https://example.org/repo\nSuites: stable\nComponents: main";
        let (_, migrated) = migrate_managed_legacy_list(list, Some(existing), "testing").unwrap();
        let blocks = deb822_blocks(&migrated);
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].contains("https://example.org/repo"));
        assert!(blocks[1].contains("http://deb.debian.org/debian"));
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
    fn legacy_migration_preserves_multivalue_and_snapshot_options() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\ndeb [arch=amd64,arm64 lang=en,pt_BR include=main,contrib snapshot=20250101T000000Z check-date=no] http://deb.debian.org/debian sid main\n";
        let (new_list, new_sources) = migrate_managed_legacy_list(list, None, "testing").unwrap();
        assert!(new_list.contains(MIGRATED_LINE_MARKER));
        assert!(new_sources.contains("Architectures: amd64 arm64"));
        assert!(new_sources.contains("Languages: en pt_BR"));
        assert!(new_sources.contains("Include: main contrib"));
        assert!(new_sources.contains("Snapshot: 20250101T000000Z"));
        assert!(new_sources.contains("Check-Date: no"));
    }

    #[test]
    fn deb822_identity_does_not_ignore_archive_acquisition_options() {
        let existing = "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\nSnapshot: 20250101T000000Z\nInclude: main\n\n";
        let generated =
            "Types: deb\nURIs: http://deb.debian.org/debian\nSuites: testing\nComponents: main\n\n";
        assert!(!deb822_source_identity_covers(existing, generated));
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
        assert!(!new_list
            .lines()
            .any(|line| line_official_suite(line).is_some()));
        assert!(new_sources.contains("URIs: http://deb.debian.org/debian"));
    }

    #[test]
    fn migration_does_not_enable_unrelated_disabled_official_stanzas() {
        let list = "# Managed by Debian Channel Switcher. Manual edits may be overwritten.\ndeb http://deb.debian.org/debian sid main\n";
        let sources = "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: sid\nComponents: main\nEnabled: no\n\nTypes: deb\nURIs: http://ftp.debian.org/debian/\nSuites: sid\nComponents: main\nEnabled: no\n";
        let (_, migrated) = migrate_managed_legacy_list(list, Some(sources), "testing").unwrap();
        let blocks = deb822_blocks(&migrated);
        assert!(blocks[0].contains("Enabled: no"));
        assert!(blocks[1].contains("Enabled: no"));
        assert!(blocks[1].contains("ftp.debian.org"));
        assert!(blocks
            .iter()
            .any(|block| stanza_is_official(block) && stanza_enabled(block)));
    }
}
