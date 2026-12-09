use super::{
    CatalogEntry, TIMEOUT, metadata_if_exists, past_retention, real_entry, runtime_root,
    stable_version,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use url::Url;

pub(super) const NAME: &str = "codex-package-x86_64-pc-windows-msvc.tar.gz";
pub(super) const TARGET: &str = "win32-x64";
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REDIRECTS: usize = 3;

pub(super) fn pinned_url(entry: &CatalogEntry) -> Result<Url, String> {
    let invalid = "The pinned Codex archive is invalid.";
    let version = stable_version(&entry.version).map_err(|_| invalid)?;
    let expected =
        format!("https://github.com/openai/codex/releases/download/rust-v{version}/{NAME}");
    if !entry.valid() || entry.archive_digest.algorithm != "sha256" || entry.url != expected {
        return Err(invalid.into());
    }
    Url::parse(&entry.url).map_err(|_| invalid.into())
}

pub(super) fn github_asset(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("release-assets.githubusercontent.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

#[derive(Debug)]
pub(super) enum Failure {
    Cancelled,
    Failed(String),
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

pub(super) fn check_cancel(cancel: &AtomicBool) -> Result<(), Failure> {
    if cancel.load(Ordering::Acquire) {
        return Err(Failure::Cancelled);
    }
    Ok(())
}

pub(super) struct Removable {
    directory: PathBuf,
    file: File,
}

impl Removable {
    pub(super) fn inspect(
        data: &Path,
        entry: &CatalogEntry,
        now: SystemTime,
        for_removal: bool,
    ) -> Result<Option<Self>, String> {
        stable_version(&entry.version)?;
        let root = runtime_root(data, "codex", TARGET).map_err(removal_io)?;
        let Some(root) = root else { return Ok(None) };
        let directory = root.join(&entry.version);
        if !metadata_if_exists(&directory)
            .map_err(removal_io)?
            .is_some_and(|meta| meta.is_dir() && real_entry(&meta) && past_retention(&meta, now))
        {
            return Ok(None);
        }
        let path = directory.join(NAME);
        if !metadata_if_exists(&path)
            .map_err(removal_io)?
            .is_some_and(|meta| meta.is_file() && real_entry(&meta))
        {
            return Ok(None);
        }
        let mut file = match open_protected(&path, for_removal) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(removal_io(error)),
        };
        let meta = file.metadata().map_err(removal_io)?;
        if !meta.is_file()
            || !real_entry(&meta)
            || !past_retention(&meta, now)
            || meta.len() != entry.download_bytes
            || has_other_links(&file).map_err(removal_io)?
            || (cfg!(windows) && meta.permissions().readonly())
        {
            return Ok(None);
        }
        verify(
            &mut file,
            None,
            entry,
            &AtomicBool::new(false),
            |_| {},
            Instant::now() + TIMEOUT,
        )
        .map_err(|error| match error {
            Failure::Failed(message) => message,
            Failure::Cancelled => "The Codex archive inspection was cancelled.".into(),
        })?;
        // A sibling may have touched the version while the archive was being read.
        if !metadata_if_exists(&directory)
            .map_err(removal_io)?
            .is_some_and(|meta| meta.is_dir() && real_entry(&meta) && past_retention(&meta, now))
        {
            return Ok(None);
        }
        Ok(Some(Self { directory, file }))
    }

    pub(super) fn delete(self) -> Result<(), String> {
        unlink_protected(self.file, &self.directory.join(NAME)).map_err(removal_io)?;
        // Preserve anything else in the version directory.
        let _ = fs::remove_dir(&self.directory);
        Ok(())
    }
}

pub(super) fn open_protected(path: &Path, for_removal: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Foundation::GENERIC_READ;
        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        if for_removal {
            options.access_mode(GENERIC_READ | DELETE).share_mode(0);
        } else {
            options.share_mode(FILE_SHARE_READ);
        }
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(windows))]
    let _ = for_removal;
    options.open(path)
}

pub(super) fn unlink_protected(file: File, path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let _ = path;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
        };
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // Delete through the verified handle, which has denied writes and renames since open.
        let marked = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        };
        if marked == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    drop(file);
    #[cfg(not(windows))]
    fs::remove_file(path)?;
    Ok(())
}

pub(super) fn has_other_links(file: &File) -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // The open file owns this handle and info is writable for the call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.nNumberOfLinks != 1)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink() != 1)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = file;
        Ok(true)
    }
}

fn removal_io(error: std::io::Error) -> String {
    format!("Could not access the cached Codex archive for removal: {error}")
}

fn io_failure(error: std::io::Error) -> Failure {
    Failure::Failed(format!("Could not store the Codex archive: {error}"))
}

pub(super) fn directory(path: &Path) -> std::io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || !real_entry(&meta) {
        return Err(std::io::Error::other(
            "runtime path is not a local directory",
        ));
    }
    Ok(())
}

pub(super) fn open_verified_cache(
    data: &Path,
    entry: &CatalogEntry,
    cancel: &AtomicBool,
) -> Result<File, Failure> {
    check_cancel(cancel)?;
    stable_version(&entry.version).map_err(|error| Failure::Failed(error.into()))?;
    let version = runtime_root(data, "codex", TARGET)
        .map_err(io_failure)?
        .ok_or_else(|| Failure::Failed("The verified Codex archive is missing.".into()))?
        .join(&entry.version);
    let meta = fs::symlink_metadata(&version).map_err(io_failure)?;
    if !meta.is_dir() || !real_entry(&meta) {
        return Err(Failure::Failed(
            "The Codex archive version is not a local directory.".into(),
        ));
    }
    let mut file = verify_cached_file(&version.join(NAME), entry, cancel, |_| {})?;
    file.rewind().map_err(io_failure)?;
    Ok(file)
}

fn verify_cached_file(
    path: &Path,
    entry: &CatalogEntry,
    cancel: &AtomicBool,
    progress: impl FnMut(u64),
) -> Result<File, Failure> {
    check_cancel(cancel)?;
    let meta = fs::symlink_metadata(path).map_err(io_failure)?;
    if !meta.is_file() || !real_entry(&meta) {
        return Err(Failure::Failed(
            "The cached Codex archive is not a regular file.".into(),
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options.open(path).map_err(io_failure)?;
    let meta = file.metadata().map_err(io_failure)?;
    if !meta.is_file() || !real_entry(&meta) || meta.len() != entry.download_bytes {
        return Err(Failure::Failed(
            "The cached Codex archive does not match the pinned file.".into(),
        ));
    }
    verify(
        &mut file,
        None,
        entry,
        cancel,
        progress,
        Instant::now() + TIMEOUT,
    )?;
    Ok(file)
}

pub(super) enum VerifiedArchive {
    Cached,
    Staged {
        temp: tempfile::TempDir,
        destination: ArchiveDestination,
    },
}

pub(super) enum ArchiveDestination {
    NewVersion(PathBuf),
    ExistingVersion(PathBuf),
}

impl VerifiedArchive {
    pub(super) fn commit(self, cancel: &AtomicBool) -> Result<(), Failure> {
        if let Err(error) = check_cancel(cancel) {
            self.discard()?;
            return Err(error);
        }
        if let Self::Staged { temp, destination } = self {
            let promoted = match destination {
                ArchiveDestination::NewVersion(path) => {
                    publish_new(temp.path(), &path).map(|()| true)
                }
                ArchiveDestination::ExistingVersion(version) => {
                    publish_into_version(&temp.path().join(NAME), &version).map(|()| false)
                }
            };
            if matches!(promoted, Ok(true)) {
                let _ = temp.keep();
            } else {
                temp.close().map_err(io_failure)?;
            }
            promoted.map_err(io_failure)?;
        }
        Ok(())
    }

    pub(super) fn discard(self) -> Result<(), Failure> {
        if let Self::Staged { temp, .. } = self {
            temp.close().map_err(io_failure)?;
        }
        Ok(())
    }
}

fn publish_into_version(staged_file: &Path, version: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(version)?;
    if !meta.is_dir() || !real_entry(&meta) {
        return Err(std::io::Error::other(
            "The Codex cache version is not a local directory.",
        ));
    }
    publish_new(staged_file, &version.join(NAME))
}

#[cfg(windows)]
pub(super) fn publish_new(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let source = source.canonicalize()?;
    let other = || std::io::Error::other("The Codex destination has no filename or parent.");
    let destination = destination
        .parent()
        .ok_or_else(other)?
        .canonicalize()?
        .join(destination.file_name().ok_or_else(other)?);
    let source: Vec<u16> = source.as_os_str().encode_wide().chain([0]).collect();
    let destination: Vec<u16> = destination.as_os_str().encode_wide().chain([0]).collect();
    // Both paths are NUL-terminated. No replace or cross-volume copy flags are set.
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn publish_new(source: &Path, destination: &Path) -> std::io::Result<()> {
    // Codex archive and installation support is limited to Windows. Let other platforms run fixtures.
    if source.is_file() {
        return fs::hard_link(source, destination);
    }
    if metadata_if_exists(destination)?.is_some() {
        return Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            "The destination exists.",
        ));
    }
    fs::rename(source, destination)
}

pub(super) struct Request {
    pub(super) entry: CatalogEntry,
    pub(super) url: Url,
    pub(super) allow_redirect: fn(&Url) -> bool,
    pub(super) timeouts: (Duration, Duration),
}

impl Request {
    pub(super) fn pinned(entry: &CatalogEntry) -> Result<Self, String> {
        Ok(Self {
            entry: entry.clone(),
            url: pinned_url(entry)?,
            allow_redirect: github_asset,
            timeouts: (TRANSFER_TIMEOUT, READ_TIMEOUT),
        })
    }

    pub(super) fn receive(
        self,
        data: &Path,
        cancel: &AtomicBool,
        progress: impl FnMut(u64),
    ) -> Result<VerifiedArchive, Failure> {
        check_cancel(cancel)?;
        stable_version(&self.entry.version).map_err(|error| Failure::Failed(error.into()))?;
        let meta = fs::symlink_metadata(data).map_err(io_failure)?;
        if !meta.is_dir() || !real_entry(&meta) {
            return Err(Failure::Failed(
                "OpenRust data path is not a local directory.".into(),
            ));
        }
        let mut root = data.to_path_buf();
        for segment in [".openrust", "provider-runtimes", "codex", TARGET] {
            check_cancel(cancel)?;
            root.push(segment);
            directory(&root).map_err(io_failure)?;
        }
        let version = root.join(&self.entry.version);
        let destination = if let Some(meta) = metadata_if_exists(&version).map_err(io_failure)? {
            if !meta.is_dir() || !real_entry(&meta) {
                return Err(Failure::Failed(
                    "The Codex archive destination is not a local directory.".into(),
                ));
            }
            let path = version.join(NAME);
            if metadata_if_exists(&path).map_err(io_failure)?.is_some() {
                verify_cached_file(&path, &self.entry, cancel, progress)?;
                return Ok(VerifiedArchive::Cached);
            }
            ArchiveDestination::ExistingVersion(version)
        } else {
            ArchiveDestination::NewVersion(version)
        };

        let deadline = Instant::now() + self.timeouts.0;
        let mut response = self.open(cancel, deadline)?;
        if response
            .headers()
            .get_all("content-encoding")
            .iter()
            .any(|value| value != "identity")
        {
            return Err(Failure::Failed(
                "The Codex archive response used an unexpected content encoding.".into(),
            ));
        }
        if response
            .body()
            .content_length()
            .is_some_and(|length| length != self.entry.download_bytes)
        {
            return Err(size_error());
        }
        check_cancel(cancel)?;
        let temp = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&root)
            .map_err(io_failure)?;
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(temp.path().join(NAME))
                .map_err(io_failure)?;
            verify(
                &mut response.body_mut().as_reader(),
                Some(&mut file),
                &self.entry,
                cancel,
                progress,
                deadline,
            )?;
            file.sync_all().map_err(io_failure)?;
            Ok(())
        })();
        if let Err(error) = result {
            temp.close().map_err(io_failure)?;
            return Err(error);
        }
        Ok(VerifiedArchive::Staged { temp, destination })
    }

    fn open(
        &self,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<ureq::http::Response<ureq::Body>, Failure> {
        let mut url = self.url.clone();
        for hop in 0..=MAX_REDIRECTS {
            check_cancel(cancel)?;
            let timeout = deadline.saturating_duration_since(Instant::now());
            if timeout.is_zero() {
                return Err(timed_out());
            }
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(timeout))
                .timeout_resolve(Some(self.timeouts.1))
                .timeout_connect(Some(self.timeouts.1))
                .timeout_recv_response(Some(self.timeouts.1))
                .timeout_per_read(Some(self.timeouts.1))
                .timeout_per_write(Some(self.timeouts.1))
                .max_redirects(0)
                .http_status_as_error(false)
                .tls_config(
                    ureq::tls::TlsConfig::builder()
                        .provider(ureq::tls::TlsProvider::NativeTls)
                        .build(),
                )
                .build()
                .into();
            let response = agent
                .get(url.as_str())
                .header(
                    "User-Agent",
                    concat!("OpenRust/", env!("CARGO_PKG_VERSION")),
                )
                .header("Accept-Encoding", "identity")
                .call();
            check_cancel(cancel)?;
            let response = response.map_err(|error| match error {
                ureq::Error::Timeout(_) => timed_out(),
                _ => Failure::Failed("Could not reach the Codex archive server.".into()),
            })?;
            let status = response.status().as_u16();
            match status {
                200 => return Ok(response),
                301 | 302 | 303 | 307 | 308 if hop < MAX_REDIRECTS => {
                    url = response
                        .headers()
                        .get("location")
                        .and_then(|location| location.to_str().ok())
                        .and_then(|location| url.join(location).ok())
                        .filter(self.allow_redirect)
                        .ok_or_else(|| {
                            Failure::Failed("The Codex archive redirect was not trusted.".into())
                        })?;
                }
                _ => {
                    return Err(Failure::Failed(format!(
                        "The Codex archive server returned HTTP {status}."
                    )));
                }
            }
        }
        unreachable!("the last HTTP response cannot redirect")
    }
}

fn size_error() -> Failure {
    Failure::Failed("The Codex archive did not match the pinned download size.".into())
}

fn timed_out() -> Failure {
    Failure::Failed("The Codex archive download timed out.".into())
}

fn verify(
    input: &mut impl Read,
    mut output: Option<&mut File>,
    entry: &CatalogEntry,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
    deadline: Instant,
) -> Result<(), Failure> {
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        check_cancel(cancel)?;
        if Instant::now() >= deadline {
            return Err(timed_out());
        }
        let read = input.read(&mut buffer);
        check_cancel(cancel)?;
        let count = read.map_err(|error| match ureq::Error::from(error) {
            ureq::Error::Timeout(_) => timed_out(),
            ureq::Error::Io(error)
                if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
            {
                timed_out()
            }
            _ => Failure::Failed("Could not read the complete Codex archive.".into()),
        })?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        if bytes > entry.download_bytes {
            return Err(size_error());
        }
        if let Some(file) = &mut output {
            file.write_all(&buffer[..count]).map_err(io_failure)?;
        }
        hash.update(&buffer[..count]);
        progress(bytes);
    }
    if bytes != entry.download_bytes {
        return Err(size_error());
    }
    if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(&entry.archive_digest.hex) {
        return Err(Failure::Failed(
            "The Codex archive did not match the pinned SHA-256 digest.".into(),
        ));
    }
    Ok(())
}
