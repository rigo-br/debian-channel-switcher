//! Official Debian mirror discovery and safe mirror switching.
//!
//! Mirror candidates are drawn from Debian's public mirror network. A mirror is
//! ranked only after both Testing and Unstable InRelease files pass gpgv against
//! Debian's archive keyring. The benchmark itself is deliberately read-only.

use super::{
    apt_files, commit_file_changes, is_debian, is_official_uri, is_security_uri, release_field,
    release_has_debian_identity, stanza_enabled, stanza_has_archive_uri, stanza_has_mixed_uris,
    stanza_has_security_uri, stanza_is_official, validate_official_source_signatures,
    verify_debian_inrelease, SwitchLock,
};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MIRROR_CANDIDATES: &[&str] = &[
    // Global Debian CDN.
    "https://deb.debian.org/debian",
    "http://deb.debian.org/debian",
    // Brazil.
    "http://ftp.br.debian.org/debian",
    "http://mirror.blue3.com.br/debian",
    "http://debian.pop-sc.rnp.br/debian",
    "http://mirror.uepg.br/debian",
    "http://debian.c3sl.ufpr.br/debian",
    "http://mirror.ufscar.br/debian",
    "http://mirrors.ic.unicamp.br/debian",
    // Neighbouring countries and North America.
    "http://ftp.cl.debian.org/debian",
    "http://debian.unnoba.edu.ar/debian",
    "http://debian.repo.cure.edu.uy/debian",
    "http://ftp.us.debian.org/debian",
    "http://debian.osuosl.org/debian",
    "http://ftp.ca.debian.org/debian",
    // Europe.
    "http://ftp.pt.debian.org/debian",
    "http://ftp.es.debian.org/debian",
    "http://ftp.fr.debian.org/debian",
    "http://ftp.de.debian.org/debian",
    "http://ftp.uk.debian.org/debian",
    // Asia and Oceania.
    "http://ftp.jp.debian.org/debian",
    "http://ftp.au.debian.org/debian",
];

/// Return a stable server identity for comparison. HTTP and HTTPS URLs for
/// the same host and archive path identify the same mirror; trailing slashes
/// are also ignored so applying an already configured mirror is a no-op.
fn mirror_identity(uri: &str) -> Option<String> {
    let (authority, path) = super::uri_authority_and_path(uri)?;
    let path = if path.is_empty() { "/" } else { path };
    Some(format!("{}{}", authority.to_ascii_lowercase(), path))
}

pub(super) fn same_mirror_identity(left: &str, right: &str) -> bool {
    matches!(
        (mirror_identity(left), mirror_identity(right)),
        (Some(left), Some(right)) if left == right
    )
}

fn is_candidate_uri(uri: &str) -> bool {
    MIRROR_CANDIDATES
        .iter()
        .any(|candidate| same_mirror_identity(uri, candidate))
}

fn is_recognized_archive_uri(uri: &str, legacy_list: bool) -> bool {
    !is_security_uri(uri) && (is_candidate_uri(uri) || is_official_uri(uri, legacy_list))
}

fn collect_current_mirrors_from_content(content: &str, is_sources: bool) -> Vec<String> {
    let mut mirrors = BTreeMap::<String, String>::new();

    if is_sources {
        for stanza in super::deb822_blocks(content) {
            if !stanza_enabled(&stanza) {
                continue;
            }
            for uri in super::stanza_uris(&stanza) {
                if !is_recognized_archive_uri(&uri, false) {
                    continue;
                }
                if let Some(identity) = mirror_identity(&uri) {
                    mirrors.entry(identity).or_insert(uri);
                }
            }
        }
    } else {
        for line in content.lines() {
            let active = super::uncommented_apt_line(line);
            let tokens: Vec<&str> = active.split_whitespace().collect();
            if !matches!(tokens.first().copied(), Some("deb") | Some("deb-src")) {
                continue;
            }
            for token in tokens.iter().skip(1) {
                if !is_recognized_archive_uri(token, true) {
                    continue;
                }
                if let Some(identity) = mirror_identity(token) {
                    mirrors
                        .entry(identity)
                        .or_insert_with(|| (*token).to_string());
                }
            }
        }
    }

    mirrors.into_values().collect()
}

/// Read all active official archive mirrors configured by APT. Security and
/// third-party repositories are excluded. Errors are propagated so the GUI
/// never offers to change mirrors when it could not inspect the current setup.
pub(super) fn current_archive_mirrors() -> Result<Vec<String>, String> {
    if !is_debian()? {
        return Err("Mirror discovery is supported only on Debian.".into());
    }

    let mut mirrors = BTreeMap::<String, String>::new();
    for path in apt_files()? {
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("Cannot read APT source {}: {error}", path.display()))?;
        let is_sources = path.extension().and_then(|value| value.to_str()) == Some("sources");
        for uri in collect_current_mirrors_from_content(&content, is_sources) {
            if let Some(identity) = mirror_identity(&uri) {
                mirrors.entry(identity).or_insert(uri);
            }
        }
    }
    Ok(mirrors.into_values().collect())
}

fn unverified_mirrors(current: &[String], is_verified: impl Fn(&str) -> bool) -> Vec<String> {
    current
        .iter()
        .filter(|uri| !is_verified(uri))
        .cloned()
        .collect()
}

const MIRROR_WORKERS: usize = 8;
const MIRROR_CONNECT_TIMEOUT_SECS: &str = "3";
const MIRROR_RELEASE_TIMEOUT_SECS: &str = "5";
const MIRROR_DOWNLOAD_TIMEOUT_SECS: &str = "5";
const MIRROR_SAMPLE_RANGE: &str = "0-1048575";
const MIN_SAMPLE_BYTES: u64 = 512 * 1024;
const MIRROR_TEST_FILE: &str = "ls-lR.gz";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub(super) struct MirrorResult {
    pub url: String,
    pub speed_mib_s: f64,
    pub latency_ms: f64,
    pub downloaded_bytes: u64,
}

struct TempDir(PathBuf);

impl TempDir {
    fn create() -> Result<Self, String> {
        for _ in 0..16 {
            let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| format!("System clock error: {error}"))?
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "dcs-mirror-{}-{nanos}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    use std::os::unix::fs::PermissionsExt;
                    let permissions = fs::Permissions::from_mode(0o700);
                    if let Err(error) = fs::set_permissions(&path, permissions) {
                        let _ = fs::remove_dir_all(&path);
                        return Err(format!("Cannot secure mirror-test directory: {error}"));
                    }
                    return Ok(Self(path));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!(
                        "Cannot create private mirror-test directory: {error}"
                    ))
                }
            }
        }
        Err("Could not allocate a unique mirror-test directory.".into())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn curl_available() -> Result<(), String> {
    let output = Command::new("curl")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("The curl utility is required to test Debian mirrors: {error}"))?;
    if output.success() {
        Ok(())
    } else {
        Err("The curl utility could not be started.".into())
    }
}

/// Download and authenticate both Debian suites managed by this application.
/// A candidate must be a usable archive mirror for Testing and Sid, not merely
/// a server that happens to publish the current stable suite.
fn verify_mirror(mirror: &str) -> Result<(), String> {
    let temp = TempDir::create()?;
    for suite in ["testing", "unstable"] {
        let inrelease = temp.path().join(format!("{suite}-InRelease"));
        let url = format!("{}/dists/{suite}/InRelease", mirror.trim_end_matches('/'));

        let status = Command::new("curl")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--connect-timeout",
                MIRROR_CONNECT_TIMEOUT_SECS,
                "--max-time",
                MIRROR_RELEASE_TIMEOUT_SECS,
                "--max-filesize",
                "8388608",
                "--max-redirs",
                "5",
                "--proto",
                "=http,https",
                "--proto-redir",
                "=http,https",
                "--output",
            ])
            .arg(&inrelease)
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| format!("Could not start curl: {error}"))?;

        if !status.success() {
            return Err(format!("The mirror did not provide {suite}/InRelease."));
        }
        if !verify_debian_inrelease(&inrelease) {
            return Err(format!(
                "The {suite}/InRelease signature is not valid with Debian's archive keyring."
            ));
        }
        let release = fs::read_to_string(&inrelease)
            .map_err(|error| format!("Cannot read downloaded {suite}/InRelease: {error}"))?;
        if release_field(&release, "Suite") != Some(suite) {
            return Err(format!(
                "The signed metadata at dists/{suite} identifies a different suite."
            ));
        }
        if !release_has_debian_identity(&release, mirror) {
            return Err(format!(
                "The signed {suite} metadata does not identify the Debian main archive."
            ));
        }
    }
    Ok(())
}

fn benchmark_mirror(mirror: &str) -> Result<MirrorResult, String> {
    // The range request samples at most the first MiB. --max-filesize and a
    // required 206 response reject mirrors that ignore Range instead of scoring
    // a full archive download as a one-MiB sample.
    let url = format!("{}/{}", mirror.trim_end_matches('/'), MIRROR_TEST_FILE);
    let output = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--connect-timeout",
            MIRROR_CONNECT_TIMEOUT_SECS,
            "--max-time",
            MIRROR_DOWNLOAD_TIMEOUT_SECS,
            "--max-filesize",
            "1048576",
            "--max-redirs",
            "5",
            "--proto",
            "=http,https",
            "--proto-redir",
            "=http,https",
            "--range",
            MIRROR_SAMPLE_RANGE,
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}\t%{speed_download}\t%{time_connect}\t%{size_download}",
        ])
        .arg(&url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| format!("Could not start curl: {error}"))?;

    if !output.status.success() {
        return Err("The mirror download test failed or timed out.".into());
    }
    let measurements = String::from_utf8_lossy(&output.stdout);
    let mut fields = measurements.trim().split('\t');
    let http_status = fields
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "The mirror returned invalid HTTP measurements.".to_string())?;
    let bytes_per_second = fields
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| "The mirror did not provide a measurable download speed.".to_string())?;
    let connect_seconds = fields
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .ok_or_else(|| "The mirror did not provide a valid connection latency.".to_string())?;
    let downloaded_bytes = fields
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| value as u64)
        .ok_or_else(|| "The mirror did not report the downloaded byte count.".to_string())?;

    if http_status != 206 {
        return Err(format!(
            "The mirror did not honor the bounded range request (HTTP {http_status})."
        ));
    }
    if downloaded_bytes < MIN_SAMPLE_BYTES {
        return Err("The mirror response was too small to measure reliably.".into());
    }

    Ok(MirrorResult {
        url: mirror.to_string(),
        speed_mib_s: bytes_per_second / (1024.0 * 1024.0),
        latency_ms: connect_seconds * 1000.0,
        downloaded_bytes,
    })
}

fn test_one_mirror(mirror: &'static str) -> Option<MirrorResult> {
    verify_mirror(mirror).ok()?;
    benchmark_mirror(mirror).ok()
}

fn compare_results(left: &MirrorResult, right: &MirrorResult) -> std::cmp::Ordering {
    right
        .speed_mib_s
        .partial_cmp(&left.speed_mib_s)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| {
            left.latency_ms
                .partial_cmp(&right.latency_ms)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

pub(super) fn test_mirrors() -> Result<Vec<MirrorResult>, String> {
    if !is_debian()? {
        return Err("Mirror discovery is supported only on Debian.".into());
    }
    if !Path::new(super::GPGV).is_file() || !Path::new(super::DEBIAN_ARCHIVE_KEYRING).is_file() {
        return Err("gpgv and debian-archive-keyring are required to authenticate mirrors.".into());
    }
    curl_available()?;

    let queue: Arc<Mutex<VecDeque<&'static str>>> =
        Arc::new(Mutex::new(MIRROR_CANDIDATES.iter().copied().collect()));
    let results: Arc<Mutex<Vec<MirrorResult>>> = Arc::new(Mutex::new(Vec::new()));

    std::thread::scope(|scope| {
        for _ in 0..MIRROR_WORKERS {
            let queue = Arc::clone(&queue);
            let results = Arc::clone(&results);
            scope.spawn(move || loop {
                let next = match queue.lock() {
                    Ok(mut pending) => pending.pop_front(),
                    Err(poisoned) => poisoned.into_inner().pop_front(),
                };
                let Some(mirror) = next else { break };
                if let Some(result) = test_one_mirror(mirror) {
                    match results.lock() {
                        Ok(mut collected) => collected.push(result),
                        Err(poisoned) => poisoned.into_inner().push(result),
                    }
                }
            });
        }
    });

    let mut collected = match Arc::try_unwrap(results) {
        Ok(mutex) => match mutex.into_inner() {
            Ok(results) => results,
            Err(poisoned) => poisoned.into_inner(),
        },
        Err(shared) => match shared.lock() {
            Ok(results) => results.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        },
    };
    collected.sort_by(compare_results);
    if collected.is_empty() {
        return Err(
            "No tested mirror passed Debian signature verification and the download test. Check your connection and try again."
                .into(),
        );
    }
    Ok(collected)
}

fn token_ranges(input: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = None;
    for (index, character) in input.char_indices() {
        if character.is_whitespace() {
            if let Some(begin) = start.take() {
                ranges.push((begin, index));
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        ranges.push((begin, input.len()));
    }
    ranges
}

fn replace_uri_tokens(input: &str, mirror: &str, legacy_list: bool) -> (String, bool) {
    let mut output = String::with_capacity(input.len() + mirror.len());
    let mut copied_until = 0;
    let mut changed = false;
    for (start, end) in token_ranges(input) {
        let token = &input[start..end];
        if is_official_uri(token, legacy_list) && !is_security_uri(token) && token != mirror {
            output.push_str(&input[copied_until..start]);
            output.push_str(mirror);
            copied_until = end;
            changed = true;
        }
    }
    if !changed {
        return (input.to_string(), false);
    }
    output.push_str(&input[copied_until..]);
    (output, true)
}

fn replace_legacy_line(line: &str, mirror: &str) -> Result<(String, bool), String> {
    let active_end = line.find('#').unwrap_or(line.len());
    let active = &line[..active_end];
    let ranges = token_ranges(active);
    if ranges.is_empty() {
        return Ok((line.to_string(), false));
    }

    let first = &active[ranges[0].0..ranges[0].1];
    if first != "deb" && first != "deb-src" {
        return Ok((line.to_string(), false));
    }

    let mut uri_index = 1usize;
    if let Some((start, end)) = ranges.get(uri_index).copied() {
        if active[start..end].starts_with('[') {
            let mut closed = false;
            while let Some((option_start, option_end)) = ranges.get(uri_index).copied() {
                closed = active[option_start..option_end].ends_with(']');
                uri_index += 1;
                if closed {
                    break;
                }
            }
            if !closed {
                return Err("Malformed options in an active legacy APT source.".into());
            }
        }
    }

    let Some((start, end)) = ranges.get(uri_index).copied() else {
        return Ok((line.to_string(), false));
    };
    let uri = &active[start..end];
    if !is_official_uri(uri, true) || is_security_uri(uri) || uri == mirror {
        return Ok((line.to_string(), false));
    }

    let mut output = String::with_capacity(line.len() + mirror.len());
    output.push_str(&line[..start]);
    output.push_str(mirror);
    output.push_str(&line[end..]);
    Ok((output, true))
}

fn replace_deb822_stanza(stanza: &str, mirror: &str) -> Result<(String, bool), String> {
    if !stanza_enabled(stanza) || !stanza_is_official(stanza) {
        return Ok((stanza.to_string(), false));
    }
    if stanza_has_mixed_uris(stanza) {
        return Err(
            "An active Deb822 stanza mixes Debian and third-party URIs. Split it before changing mirrors; no files were changed."
                .into(),
        );
    }
    if stanza_has_security_uri(stanza) && stanza_has_archive_uri(stanza) {
        return Err(
            "An active Deb822 stanza combines Debian archive and security URIs. Split it before changing mirrors; no files were changed."
                .into(),
        );
    }

    let mut output = String::with_capacity(stanza.len() + mirror.len());
    let mut in_uris = false;
    let mut changed = false;

    for line in stanza.split_inclusive('\n') {
        if line.trim_start().starts_with('#') {
            in_uris = false;
            output.push_str(line);
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if in_uris {
                let (rewritten, did_change) = replace_uri_tokens(line, mirror, false);
                output.push_str(&rewritten);
                changed |= did_change;
            } else {
                output.push_str(line);
            }
            continue;
        }
        if let Some((field, _value)) = line.split_once(':') {
            in_uris = field.trim().eq_ignore_ascii_case("URIs");
            if in_uris {
                let value_start = field.len() + 1;
                let (rewritten, did_change) =
                    replace_uri_tokens(&line[value_start..], mirror, false);
                output.push_str(&line[..value_start]);
                output.push_str(&rewritten);
                changed |= did_change;
            } else {
                output.push_str(line);
            }
        } else {
            in_uris = false;
            output.push_str(line);
        }
    }

    Ok((output, changed))
}

fn replace_mirrors_in_file(
    content: &str,
    is_sources: bool,
    mirror: &str,
) -> Result<(String, bool), String> {
    if is_sources {
        let mut output = String::with_capacity(content.len() + mirror.len());
        let mut changed = false;
        for stanza in super::deb822_blocks(content) {
            let (rewritten, did_change) = replace_deb822_stanza(&stanza, mirror)?;
            output.push_str(&rewritten);
            changed |= did_change;
        }
        Ok((output, changed))
    } else {
        let mut output = String::with_capacity(content.len() + mirror.len());
        let mut changed = false;
        for line in content.split_inclusive('\n') {
            let (rewritten, did_change) = replace_legacy_line(line, mirror)?;
            output.push_str(&rewritten);
            changed |= did_change;
        }
        Ok((output, changed))
    }
}

pub(super) fn validate_apt_configuration(
    changed_files: &[(PathBuf, Option<String>, String)],
) -> Result<(), String> {
    // Reconstruct the complete effective APT source set in a private temporary
    // tree. `apt-get indextargets` parses it without downloading package lists
    // or touching the host's /var/lib/apt/lists directory.
    let mut sources = BTreeMap::<PathBuf, String>::new();
    for path in apt_files()? {
        let content = fs::read_to_string(&path).map_err(|error| {
            format!("Cannot read {} for APT validation: {error}", path.display())
        })?;
        sources.insert(path, content);
    }
    for (path, _original, new_content) in changed_files {
        sources.insert(path.clone(), new_content.clone());
    }

    let temp = TempDir::create()?;
    let etc_dir = temp.path().join("etc");
    let source_parts = etc_dir.join("sources.list.d");
    let lists_dir = temp.path().join("lists");
    fs::create_dir_all(&source_parts)
        .map_err(|error| format!("Cannot prepare temporary APT source directory: {error}"))?;
    fs::create_dir_all(&lists_dir)
        .map_err(|error| format!("Cannot prepare temporary APT lists directory: {error}"))?;

    let main_list = PathBuf::from("/etc/apt/sources.list");
    let main_content = sources.remove(&main_list).unwrap_or_default();
    let main_list_path = etc_dir.join("sources.list");
    fs::write(&main_list_path, main_content)
        .map_err(|error| format!("Cannot write temporary sources.list: {error}"))?;

    for (original_path, content) in sources {
        let Some(file_name) = original_path.file_name() else {
            return Err(format!(
                "Invalid APT source path: {}",
                original_path.display()
            ));
        };
        let destination = source_parts.join(file_name);
        fs::write(&destination, content).map_err(|error| {
            format!(
                "Cannot stage {} for APT validation: {error}",
                original_path.display()
            )
        })?;
    }

    let output = Command::new("apt-get")
        .arg("-o")
        .arg(format!("Dir::Etc::sourcelist={}", main_list_path.display()))
        .arg("-o")
        .arg(format!("Dir::Etc::sourceparts={}", source_parts.display()))
        .arg("-o")
        .arg(format!("Dir::State::lists={}", lists_dir.display()))
        .arg("indextargets")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            format!("Could not run apt-get to validate the proposed sources: {error}")
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        let detail: String = detail.chars().take(1200).collect();
        return Err(format!(
            "APT rejected the proposed repository configuration; no files were changed. {detail}"
        ));
    }
    Ok(())
}

pub(super) fn set_mirror(mirror: &str) -> Result<(), String> {
    if !is_debian()? {
        return Err("This application only supports Debian.".into());
    }
    if !MIRROR_CANDIDATES.contains(&mirror) {
        return Err(
            "The selected mirror is not in the verified Debian mirror candidate list.".into(),
        );
    }

    let _lock = SwitchLock::acquire()?;
    // A regional mirror is only trusted once APT has cached its signed
    // InRelease. Without it the rewrite would silently skip that source.
    let unverified = unverified_mirrors(&current_archive_mirrors()?, |uri| {
        is_official_uri(uri, false) || is_official_uri(uri, true)
    });
    if !unverified.is_empty() {
        return Err(format!(
            "The configured mirror {} is not verified locally yet. Run 'sudo apt update' first, then try again; no files were changed.",
            unverified.join(", ")
        ));
    }
    validate_official_source_signatures()?;

    let current_mirrors = current_archive_mirrors()?;
    if !current_mirrors.is_empty()
        && current_mirrors
            .iter()
            .all(|current| same_mirror_identity(current, mirror))
    {
        println!("The selected Debian mirror is already configured; no files were changed.");
        return Ok(());
    }

    verify_mirror(mirror)?;

    let mut changed_files = Vec::new();
    let mut has_active_archive = false;
    for path in apt_files()? {
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("Cannot inspect {}: {error}", path.display()))?;
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
        let is_sources = path.extension().and_then(|value| value.to_str()) == Some("sources");
        has_active_archive |= super::file_has_active_archive_source(&content, is_sources);

        if metadata.file_type().is_symlink() {
            let has_managed_source = super::file_has_managed_official_source(&content, is_sources);
            if has_managed_source {
                return Err(format!(
                    "{} is a symbolic link containing a managed Debian source. Resolve it manually before changing mirrors; no files were changed.",
                    path.display()
                ));
            }
            continue;
        }
        if !metadata.is_file() {
            continue;
        }

        let (rewritten, changed) = replace_mirrors_in_file(&content, is_sources, mirror)
            .map_err(|error| format!("Cannot safely process {}: {error}", path.display()))?;
        if changed {
            changed_files.push((path.clone(), Some(content), rewritten));
        }
    }

    if changed_files.is_empty() {
        if has_active_archive {
            println!("The selected Debian mirror is already configured; no files were changed.");
            return Ok(());
        }
        return Err(
            "No active verifiable Debian archive URI was found. No files were changed.".into(),
        );
    }

    validate_apt_configuration(&changed_files)?;
    commit_file_changes(
        changed_files,
        &format!(
            "Applied verified Debian mirror {mirror}. Third-party and security sources were preserved."
        ),
    )?;
    println!(
        "Run 'sudo apt update' to refresh package indexes, then refresh the channel status in Debian Channel Switcher."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unverified_current_mirrors_are_reported() {
        let current = vec![
            "http://mirror.example/debian".to_string(),
            "https://deb.debian.org/debian".to_string(),
        ];
        let result = unverified_mirrors(&current, |uri| uri.contains("deb.debian.org"));
        assert_eq!(result, vec!["http://mirror.example/debian".to_string()]);
        assert!(unverified_mirrors(&current, |_| true).is_empty());
    }

    #[test]
    fn mirror_identity_ignores_scheme_and_trailing_slash() {
        assert!(same_mirror_identity(
            "http://deb.debian.org/debian/",
            "https://DEB.DEBIAN.ORG/debian"
        ));
        assert!(!same_mirror_identity(
            "https://deb.debian.org/debian",
            "https://deb.debian.org/debian-security"
        ));
    }

    #[test]
    fn current_mirror_scan_excludes_security_disabled_and_third_party_sources() {
        let input = "Types: deb\nURIs: https://deb.debian.org/debian\nSuites: testing\nComponents: main\n\nTypes: deb\nURIs: https://security.debian.org/debian-security\nSuites: testing-security\nComponents: main\n\nEnabled: no\nTypes: deb\nURIs: http://ftp.br.debian.org/debian\nSuites: testing\nComponents: main\n\nTypes: deb\nURIs: https://packages.example/repo\nSuites: stable\nComponents: main\n\n";
        let mirrors = collect_current_mirrors_from_content(input, true);
        assert_eq!(mirrors, vec!["https://deb.debian.org/debian".to_string()]);
    }

    #[test]
    fn current_mirror_scan_detects_candidate_with_trailing_slash_in_legacy_list() {
        let input = "deb [arch=amd64] http://ftp.br.debian.org/debian/ testing main # official\n";
        let mirrors = collect_current_mirrors_from_content(input, false);
        assert_eq!(
            mirrors,
            vec!["http://ftp.br.debian.org/debian/".to_string()]
        );
    }

    #[test]
    fn mirror_candidates_are_unique_and_have_archive_base_paths() {
        let mut sorted = MIRROR_CANDIDATES.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), MIRROR_CANDIDATES.len());
        assert!(MIRROR_CANDIDATES.iter().all(|url| url.ends_with("/debian")));
    }

    #[test]
    fn uri_rewrite_preserves_whitespace_and_security_uri() {
        let input = " https://deb.debian.org/debian   https://deb.debian.org/debian-security  ";
        let (rewritten, changed) =
            replace_uri_tokens(input, "https://mirror.example/debian", false);
        assert!(changed);
        assert_eq!(
            rewritten,
            " https://mirror.example/debian   https://deb.debian.org/debian-security  "
        );
    }

    #[test]
    fn legacy_rewrite_preserves_options_comments_and_newline() {
        let input = "deb [arch=amd64 signed-by=/usr/share/keyrings/debian.gpg] http://deb.debian.org/debian testing main # keep\n";
        let (rewritten, changed) =
            replace_legacy_line(input, "http://mirror.example/debian").unwrap();
        assert!(changed);
        assert_eq!(
            rewritten,
            "deb [arch=amd64 signed-by=/usr/share/keyrings/debian.gpg] http://mirror.example/debian testing main # keep\n"
        );
    }

    #[test]
    fn deb822_rewrite_preserves_fields_and_continuations() {
        let input = "Types: deb\nURIs: http://deb.debian.org/debian\n https://ftp.debian.org/debian\nSuites: testing\nComponents: main contrib\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n";
        let (rewritten, changed) =
            replace_deb822_stanza(input, "http://mirror.example/debian").unwrap();
        assert!(changed);
        assert!(rewritten.contains("URIs: http://mirror.example/debian\n"));
        assert!(rewritten.contains(" http://mirror.example/debian\n"));
        assert!(rewritten.contains("Suites: testing\nComponents: main contrib"));
    }

    #[test]
    fn deb822_security_only_stanza_is_preserved() {
        let input = "Types: deb\nURIs: https://security.debian.org/debian-security\nSuites: testing-security\nComponents: main\n\n";
        let (rewritten, changed) =
            replace_deb822_stanza(input, "http://mirror.example/debian").unwrap();
        assert!(!changed);
        assert_eq!(rewritten, input);
    }

    #[test]
    fn legacy_security_source_is_not_rewritten() {
        let input = "deb https://deb.debian.org/debian-security testing-security main # security\n";
        let (rewritten, changed) =
            replace_legacy_line(input, "http://mirror.example/debian").unwrap();
        assert!(!changed);
        assert_eq!(rewritten, input);
    }

    #[test]
    fn deb822_third_party_stanza_is_preserved() {
        let input =
            "Types: deb\nURIs: https://packages.example/repo\nSuites: stable\nComponents: main\n\n";
        let (rewritten, changed) =
            replace_deb822_stanza(input, "http://mirror.example/debian").unwrap();
        assert!(!changed);
        assert_eq!(rewritten, input);
    }

    #[test]
    fn deb822_mixed_third_party_stanza_is_rejected() {
        let input = "Types: deb\nURIs: http://deb.debian.org/debian https://packages.example/repo\nSuites: testing\nComponents: main\n\n";
        let result = replace_deb822_stanza(input, "http://mirror.example/debian");
        assert!(result.is_err());
    }
}
