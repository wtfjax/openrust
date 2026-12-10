use super::{Entry, SOURCE};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use url::Url;

const MAX_CATALOG: u64 = 8 * 1024 * 1024;
const MAX_PACKAGE: u64 = 512 * 1024 * 1024;
const MAX_EXPANDED: u64 = 1024 * 1024 * 1024;
const MAX_FILES: usize = 16_384;
const ARCHIVE: &str = "The ACP runtime archive is invalid.";
const NETWORK: &str = "The ACP registry download is unavailable.";
const CHECKSUM: &str = "The ACP runtime checksum could not be verified.";
const STORAGE: &str = "The local ACP runtime directory could not be accessed.";
pub(super) const CANCELLED: &str = "The ACP registry installation was canceled.";

pub(super) fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct LiveEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    description: String,
    website: Option<String>,
    license: Option<String>,
    distribution: Distributions,
}

#[derive(Deserialize)]
struct Distributions {
    #[serde(default)]
    binary: BTreeMap<String, Binary>,
    npx: Option<serde_json::Value>,
    uvx: Option<serde_json::Value>,
}

#[derive(Deserialize)]
pub(super) struct Binary {
    pub archive: String,
    pub cmd: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl LiveEntry {
    pub(super) fn bytes(bytes: &[u8]) -> Result<Vec<Self>, String> {
        let json: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| super::INVALID)?;
        let agents = json["agents"]
            .as_array()
            .filter(|rows| rows.len() <= 1000)
            .ok_or(super::INVALID)?;
        let mut ids = HashSet::new();
        Ok(agents
            .iter()
            .filter_map(|agent| {
                let row: Self = serde_json::from_value(agent.clone()).ok()?;
                (super::valid_entry(&row.summary()) && ids.insert(row.id.clone())).then_some(row)
            })
            .collect())
    }

    pub(super) fn summary(&self) -> Entry {
        Entry {
            id: self.id.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            description: self.description.clone(),
            website: self.website.clone(),
            license: self.license.clone(),
            binary_targets: self.distribution.binary.keys().cloned().collect(),
            npx: self.distribution.npx.is_some(),
            uvx: self.distribution.uvx.is_some(),
        }
    }

    pub(super) fn binary(&self, target: &str) -> Result<&Binary, String> {
        let binary = self
            .distribution
            .binary
            .get(target)
            .ok_or("The registry has no native binary for this platform.")?;
        binary.validate()?;
        Ok(binary)
    }
}

impl Binary {
    fn validate(&self) -> Result<(), String> {
        if !digest(&self.sha256) {
            return Err("This ACP binary does not have a published SHA-256 checksum.".into());
        }
        if release_url(&self.archive).is_none() {
            return Err("This ACP binary is not hosted on a supported release server.".into());
        }
        if !crate::paths::portable_relative(relative(&self.cmd.as_bytes())?)
            || !self.cmd.to_ascii_lowercase().ends_with(".exe")
            || self.args.len() > 32
            || self
                .args
                .iter()
                .any(|arg| crate::js::len(arg) > 1024 || arg.contains(['\0', '\r', '\n']))
            || self.env.len() > 16
        {
            return Err(ARCHIVE.into());
        }
        Ok(())
    }
}

pub(super) fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn release_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    let supported = url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none();
    (supported
        && match url.host_str()? {
            "github.com" => url.path_segments().is_some_and(|mut parts| {
                parts.nth(2) == Some("releases")
                    && parts.next() == Some("download")
                    && parts.next().is_some()
                    && parts.next().is_some()
            }),
            "cdn.agentclientprotocol.com" => true,
            _ => false,
        })
    .then_some(url)
}

fn asset(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
}

fn receive(
    mut url: Url,
    allow_redirect: bool,
    output: &mut impl Write,
    max: u64,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(if allow_redirect { 120 } else { 10 });
    for hop in 0..=3 {
        check(cancel)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(NETWORK.into());
        }
        let client: ureq::Agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(remaining))
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_body(Some(Duration::from_secs(5)))
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::NativeTls)
                    .build(),
            )
            .proxy(None)
            .build()
            .into();
        let mut response = client
            .get(url.as_str())
            .header("Accept-Encoding", "identity")
            .call()
            .map_err(|_| NETWORK)?;
        if response.status().is_redirection() && allow_redirect && hop < 3 {
            url = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .and_then(|next| url.join(next).ok())
                .filter(|next| asset(next) || release_url(next.as_str()).is_some())
                .ok_or(NETWORK)?;
            continue;
        }
        if !response.status().is_success()
            || response
                .headers()
                .get_all("content-encoding")
                .iter()
                .any(|value| value != "identity")
            || response
                .body()
                .content_length()
                .is_some_and(|len| len > max)
        {
            return Err(NETWORK.into());
        }
        let mut response_reader = response.body_mut().as_reader();
        transfer(&mut response_reader, output, max, cancel)?;
        return Ok(());
    }
    Err(NETWORK.into())
}

pub(super) fn live(cancel: &AtomicBool) -> Result<Vec<LiveEntry>, String> {
    let mut bytes = Vec::new();
    receive(
        Url::parse(SOURCE).expect("embedded ACP catalog URL"),
        false,
        &mut bytes,
        MAX_CATALOG,
        cancel,
    )?;
    LiveEntry::bytes(&bytes)
}

pub(super) fn download(
    binary: &Binary,
    output: &mut File,
    cancel: &AtomicBool,
) -> Result<(), String> {
    receive(
        release_url(&binary.archive).ok_or(NETWORK)?,
        true,
        output,
        MAX_PACKAGE,
        cancel,
    )
}

fn transfer(
    mut from: impl Read,
    mut to: impl Write,
    max: u64,
    cancel: &AtomicBool,
) -> Result<(String, u64), String> {
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        check(cancel)?;
        let count = from.read(&mut buffer).map_err(|_| ARCHIVE)?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        if bytes > max {
            return Err(ARCHIVE.into());
        }
        hash.update(&buffer[..count]);
        to.write_all(&buffer[..count]).map_err(|_| STORAGE)?;
    }
    Ok((format!("{:x}", hash.finalize()), bytes))
}

fn relative(raw: &[u8]) -> Result<&str, String> {
    let name = std::str::from_utf8(raw).map_err(|_| ARCHIVE)?;
    let name = name.strip_prefix("./").unwrap_or(name);
    if !crate::paths::portable_relative(name) || name.split('/').count() > 32 {
        return Err(ARCHIVE.into());
    }
    Ok(name)
}

struct Extraction<'a> {
    root: &'a Path,
    cancel: &'a AtomicBool,
    seen: HashSet<String>,
    files: BTreeMap<String, String>,
    remaining: u64,
}

impl Extraction<'_> {
    fn entry(&mut self, raw: &[u8], dir: bool, size: u64, reader: impl Read) -> Result<(), String> {
        check(self.cancel)?;
        let raw = if dir {
            raw.strip_suffix(b"/").unwrap_or(raw)
        } else {
            raw
        };
        if dir && raw == b"." {
            return Ok(());
        }
        let name = relative(raw)?;
        if self.seen.len() >= MAX_FILES || !self.seen.insert(name.to_lowercase()) {
            return Err(ARCHIVE.into());
        }
        if dir {
            return if size == 0 {
                Ok(())
            } else {
                Err(ARCHIVE.into())
            };
        }
        self.remaining = self.remaining.checked_sub(size).ok_or(ARCHIVE)?;
        let target = self.root.join(name);
        fs::create_dir_all(target.parent().ok_or(ARCHIVE)?).map_err(|_| STORAGE)?;
        let mut output = File::create_new(target).map_err(|_| ARCHIVE)?;
        let (digest, written) = transfer(reader, &mut output, size, self.cancel)?;
        if written != size {
            return Err(ARCHIVE.into());
        }
        self.files.insert(name.into(), digest);
        Ok(())
    }
}

pub(super) fn extract(
    binary: &Binary,
    mut archive: File,
    root: &Path,
    cancel: &AtomicBool,
) -> Result<(PathBuf, BTreeMap<String, String>), String> {
    archive.seek(SeekFrom::Start(0)).map_err(|_| STORAGE)?;
    let (digest, size) = transfer(&mut archive, io::sink(), MAX_PACKAGE, cancel)?;
    if !digest.eq_ignore_ascii_case(&binary.sha256) {
        return Err(CHECKSUM.into());
    }
    archive.seek(SeekFrom::Start(0)).map_err(|_| STORAGE)?;
    fs::create_dir(root).map_err(|_| STORAGE)?;
    let command = relative(binary.cmd.as_bytes())?;
    let mut state = Extraction {
        root,
        cancel,
        seen: HashSet::new(),
        files: BTreeMap::new(),
        remaining: MAX_EXPANDED,
    };
    let name = release_url(&binary.archive)
        .ok_or(NETWORK)?
        .path()
        .to_ascii_lowercase();
    if name.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(archive).map_err(|_| ARCHIVE)?;
        if zip.len() > MAX_FILES {
            return Err(ARCHIVE.into());
        }
        for index in 0..zip.len() {
            let member = zip.by_index(index).map_err(|_| ARCHIVE)?;
            let is_dir = member.is_dir();
            let mode = member.unix_mode().unwrap_or(0) & 0o170000;
            if !matches!(mode, 0 | 0o040000 | 0o100000)
                || mode == 0o040000 && !is_dir
                || mode == 0o100000 && is_dir
            {
                return Err(ARCHIVE.into());
            }
            state.entry(&member.name_raw().to_owned(), is_dir, member.size(), member)?;
        }
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        for member in tar.entries().map_err(|_| ARCHIVE)? {
            let member = member.map_err(|_| ARCHIVE)?;
            let kind = member.header().entry_type();
            if !kind.is_file() && !kind.is_dir() {
                return Err(ARCHIVE.into());
            }
            state.entry(
                &member.path_bytes().into_owned(),
                kind.is_dir(),
                member.size(),
                member,
            )?;
        }
    } else if name.ends_with(".exe") {
        state.entry(command.as_bytes(), false, size, archive)?;
    } else {
        return Err("This ACP native archive format is not supported.".into());
    }
    if !state.files.contains_key(command) {
        return Err(ARCHIVE.into());
    }
    let command = root.join(command);
    verify_executable(&command)?;
    Ok((command, state.files))
}

fn verify_executable(path: &Path) -> Result<(), String> {
    let mut file = File::open(path).map_err(|_| ARCHIVE)?;
    let mut header = [0; 64];
    file.read_exact(&mut header).map_err(|_| ARCHIVE)?;
    let offset = u64::from(u32::from_le_bytes(header[60..64].try_into().unwrap()));
    if &header[..2] != b"MZ" || !(64..=1024 * 1024).contains(&offset) {
        return Err(ARCHIVE.into());
    }
    let mut pe = [0; 6];
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(&mut pe))
        .map_err(|_| ARCHIVE)?;
    let machine = u16::from_le_bytes([pe[4], pe[5]]);
    let expected = if cfg!(target_arch = "aarch64") {
        0xaa64
    } else {
        0x8664
    };
    if &pe[..4] != b"PE\0\0" || machine != expected {
        return Err(ARCHIVE.into());
    }
    Ok(())
}

pub(super) fn verify_file(path: &Path, wanted: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|_| STORAGE)?;
    if !meta.is_file() || !crate::provider_runtimes::real_entry(&meta) {
        return Err(STORAGE.into());
    }
    let file = File::open(path).map_err(|_| STORAGE)?;
    let (actual, _) = transfer(file, io::sink(), MAX_EXPANDED, &AtomicBool::new(false))?;
    if !actual.eq_ignore_ascii_case(wanted) {
        return Err("The installed ACP runtime files have changed.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    #[test]
    fn streams_bounded_local_fixtures_and_refuses_an_unapproved_redirect() {
        for (response, cap, expected) in [
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
                3,
                Some(b"abc"),
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
                2,
                None,
            ),
            (
                "HTTP/1.1 302 Found\r\nLocation: /outside\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                10,
                None,
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url =
                Url::parse(&format!("http://{}/bundle", listener.local_addr().unwrap())).unwrap();
            let server = std::thread::spawn(move || {
                let (mut client, _) = listener.accept().unwrap();
                client
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                for line in BufReader::new(&client).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                client.write_all(response.as_bytes()).unwrap();
            });
            let mut output = Vec::new();
            let result = receive(url, true, &mut output, cap, &AtomicBool::new(false));
            server.join().unwrap();
            assert_eq!(
                result.ok().map(|()| output.as_slice()),
                expected.map(|bytes| bytes.as_slice())
            );
        }
    }
}
