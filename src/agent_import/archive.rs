//! A bounded index and reader for agent export ZIP files.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use zip::{CompressionMethod, ZipArchive};

pub(super) const MAX_ARCHIVE_BYTES: u64 = 500 * 1024 * 1024;
const MAX_DIRECTORY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: u64 = 200_000;
const ZIP_INVALID: &str = "The agent export is not a valid ZIP.";
const ZIP_LIMIT: &str = "The compressed or expanded agent export exceeds 500 MiB.";
pub(super) const MANIFEST: &str = "openbot-import.json";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    AgentImport,
    InstanceTransfer,
}

impl Kind {
    pub(super) fn bytes(self) -> u64 {
        match self {
            Self::AgentImport => MAX_ARCHIVE_BYTES,
            Self::InstanceTransfer => crate::instance_transfer::ARCHIVE_BYTES,
        }
    }

    fn entries(self) -> u64 {
        match self {
            Self::AgentImport => MAX_ENTRIES,
            Self::InstanceTransfer => crate::instance_transfer::ARCHIVE_FILES as u64,
        }
    }

    fn manifest(self) -> &'static str {
        match self {
            Self::AgentImport => MANIFEST,
            Self::InstanceTransfer => crate::instance_transfer::MANIFEST,
        }
    }
}

pub(super) struct ExtractionBudget {
    entries: u64,
    bytes: u64,
}

impl Default for ExtractionBudget {
    fn default() -> Self {
        Self::for_kind(Kind::AgentImport)
    }
}

impl ExtractionBudget {
    pub(super) fn for_kind(kind: Kind) -> Self {
        Self {
            entries: kind.entries(),
            bytes: kind.bytes(),
        }
    }

    pub(super) fn charge(&mut self, size: u64) -> Result<(), String> {
        self.entries = self
            .entries
            .checked_sub(1)
            .ok_or("The selected files exceed the import file count limit.")?;
        self.bytes = self
            .bytes
            .checked_sub(size)
            .ok_or("The selected files exceed the import size limit.")?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Entry {
    index: usize,
    size: u64,
}

pub(super) struct Archive<R> {
    zip: ZipArchive<R>,
    entries: BTreeMap<String, Entry>,
    wrapper: String,
    pub(super) skipped: usize,
}

fn u16_le(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(data[at..at + 2].try_into().unwrap())
}

fn u32_le(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

fn u64_le(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

fn read_at(input: &mut (impl Read + Seek), offset: u64, data: &mut [u8]) -> Result<(), String> {
    input
        .seek(SeekFrom::Start(offset))
        .and_then(|_| input.read_exact(data))
        .map_err(|_| ZIP_INVALID.into())
}

/// Bound the central directory before allocating the ZIP index, including ZIP64.
fn directory(
    input: &mut (impl Read + Seek),
    size: u64,
    max_entries: u64,
) -> Result<(usize, u64), String> {
    let start = size.saturating_sub(22 + 0xffff + 20);
    let mut tail = vec![0; (size - start) as usize];
    read_at(input, start, &mut tail)?;
    let end = tail
        .windows(22)
        .enumerate()
        .rev()
        .find_map(|(i, end)| {
            (end.starts_with(b"PK\x05\x06") && i + 22 + usize::from(u16_le(end, 20)) == tail.len())
                .then_some(i)
        })
        .ok_or(ZIP_INVALID)?;
    let record = &tail[end..end + 22];
    if u16_le(record, 4) != 0 || u16_le(record, 6) != 0 || u16_le(record, 8) != u16_le(record, 10) {
        return Err(ZIP_INVALID.into());
    }
    let end_offset = start + end as u64;
    let locator = end
        .checked_sub(20)
        .map(|at| &tail[at..end])
        .filter(|value| value.starts_with(b"PK\x06\x07"));
    let (count, bytes, offset, boundary) = if let Some(locator) = locator {
        let record_offset = u64_le(locator, 8);
        let locator_offset = end_offset - 20;
        if u32_le(locator, 4) != 0
            || u32_le(locator, 16) != 1
            || record_offset
                .checked_add(56)
                .is_none_or(|end| end > locator_offset)
        {
            return Err(ZIP_INVALID.into());
        }
        let mut wide = [0; 56];
        read_at(input, record_offset, &mut wide)?;
        if !wide.starts_with(b"PK\x06\x06")
            || u64_le(&wide, 4) < 44
            || record_offset
                .checked_add(12)
                .and_then(|at| at.checked_add(u64_le(&wide, 4)))
                != Some(locator_offset)
            || u32_le(&wide, 16) != 0
            || u32_le(&wide, 20) != 0
            || u64_le(&wide, 24) != u64_le(&wide, 32)
        {
            return Err(ZIP_INVALID.into());
        }
        (
            u64_le(&wide, 32),
            u64_le(&wide, 40),
            u64_le(&wide, 48),
            record_offset,
        )
    } else {
        (
            u64::from(u16_le(record, 10)),
            u64::from(u32_le(record, 12)),
            u64::from(u32_le(record, 16)),
            end_offset,
        )
    };
    if count == 0
        || offset.checked_add(bytes).is_none_or(|end| end > boundary)
        || bytes < count.saturating_mul(46)
    {
        return Err(ZIP_INVALID.into());
    }
    if count > max_entries || bytes > MAX_DIRECTORY_BYTES {
        return Err("The agent export directory is too large.".into());
    }
    Ok((count as usize, offset))
}

fn ignored(path: &str) -> bool {
    path.split('/')
        .any(|part| part.eq_ignore_ascii_case(".git") || part.eq_ignore_ascii_case("node_modules"))
}

fn forbidden_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    name.starts_with(".env")
        || name
            .split_once("private")
            .is_some_and(|(_, rest)| rest.contains("key"))
        || [".zip", ".tar", ".tgz", ".gz", ".7z", ".rar"]
            .into_iter()
            .any(|extension| name.ends_with(extension))
}

impl<R: Read + Seek> Archive<R> {
    pub(super) fn new(input: R, size: u64) -> Result<Self, String> {
        Self::with_kind(input, size, Kind::AgentImport)
    }

    pub(super) fn with_kind(mut input: R, size: u64, kind: Kind) -> Result<Self, String> {
        let limit = match kind {
            Kind::AgentImport => ZIP_LIMIT,
            Kind::InstanceTransfer => {
                "The compressed or expanded transfer ZIP exceeds the archive size limit."
            }
        };
        if size > kind.bytes() {
            return Err(limit.into());
        }
        let (count, directory_start) = directory(&mut input, size, kind.entries())?;
        let mut zip = ZipArchive::new(input).map_err(|_| ZIP_INVALID)?;
        if zip.len() != count || zip.central_directory_start() != directory_start {
            return Err(ZIP_INVALID.into());
        }

        let mut entries = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut files = BTreeSet::new();
        let mut regions = Vec::with_capacity(count);
        let mut expanded = 0u64;
        let mut skipped = 0;
        for index in 0..count {
            let member = zip.by_index_raw(index).map_err(|_| ZIP_INVALID)?;
            let joined = member.name().replace('\\', "/");
            let name = joined.strip_suffix('/').unwrap_or(&joined);
            let folder = joined.ends_with('/');
            let file_kind = member.unix_mode().unwrap_or(0) & 0o170000;
            if !crate::paths::portable_relative(name)
                || !matches!(file_kind, 0 | 0o040000 | 0o100000)
                || (file_kind == 0o040000 && !folder)
                || !names.insert(name.to_lowercase())
            {
                return Err("The ZIP contains an unsafe, special or duplicate entry.".into());
            }
            if member.encrypted()
                || !matches!(
                    member.compression(),
                    CompressionMethod::Stored | CompressionMethod::Deflated
                )
            {
                return Err(
                    "The ZIP contains an encrypted entry or unsupported compression.".into(),
                );
            }
            expanded = expanded
                .checked_add(member.size())
                .filter(|total| *total <= kind.bytes())
                .ok_or(limit)?;
            let end = member
                .data_start()
                .checked_add(member.compressed_size())
                .filter(|end| *end <= directory_start)
                .ok_or(ZIP_INVALID)?;
            regions.push((member.header_start(), end));
            if folder {
                if member.size() != 0 {
                    return Err(ZIP_INVALID.into());
                }
                continue;
            }
            files.insert(name.to_lowercase());
            if ignored(name)
                || kind == Kind::InstanceTransfer && !crate::instance_transfer::transfer_path(name)
            {
                skipped += 1;
                continue;
            }
            if forbidden_file(name) {
                return Err(
                    "The ZIP contains a nested archive or an excluded sensitive filename.".into(),
                );
            }
            entries.insert(
                name.to_owned(),
                Entry {
                    index,
                    size: member.size(),
                },
            );
        }
        regions.sort_unstable();
        if regions.windows(2).any(|pair| pair[0].1 > pair[1].0)
            || names.iter().any(|name| {
                name.match_indices('/')
                    .any(|(at, _)| files.contains(&name[..at]))
            })
        {
            return Err(
                "The ZIP contains overlapping entries or a file used as a directory.".into(),
            );
        }

        let wrapper = if entries.contains_key(kind.manifest()) {
            String::new()
        } else if kind == Kind::InstanceTransfer {
            return Err("The ZIP is missing openbot-transfer.json.".into());
        } else {
            let prefix = entries
                .first_key_value()
                .and_then(|(name, _)| name.split_once('/').map(|(root, _)| format!("{root}/")))
                .filter(|prefix| entries.keys().all(|name| name.starts_with(prefix)))
                .ok_or("The ZIP is missing openbot-import.json.")?;
            if !entries.contains_key(&format!("{prefix}{MANIFEST}")) {
                return Err("The ZIP is missing openbot-import.json.".into());
            }
            prefix
        };
        Ok(Self {
            zip,
            entries,
            wrapper,
            skipped,
        })
    }

    pub(super) fn contains(&self, path: &str) -> bool {
        self.entries
            .contains_key(&format!("{}{path}", self.wrapper))
    }

    pub(super) fn files_below(&self, path: &str) -> (usize, u64) {
        self.files_below_filtered(path, |_| true)
    }

    pub(super) fn files_below_filtered(
        &self,
        path: &str,
        keep: impl Fn(&str) -> bool,
    ) -> (usize, u64) {
        let prefix = format!("{}{path}/", self.wrapper);
        self.entries
            .range(prefix.clone()..)
            .take_while(|(name, _)| name.starts_with(&prefix))
            .filter(|(name, _)| keep(&name[prefix.len()..]))
            .fold((0, 0), |(count, bytes), (_, entry)| {
                (count + 1, bytes + entry.size)
            })
    }

    pub(super) fn extract_tree(
        &mut self,
        path: &str,
        root: &std::path::Path,
        budget: &mut ExtractionBudget,
    ) -> Result<(), String> {
        self.extract_tree_filtered(path, root, budget, |_| true)
    }

    pub(super) fn extract_tree_filtered(
        &mut self,
        path: &str,
        root: &std::path::Path,
        budget: &mut ExtractionBudget,
        keep: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        let prefix = format!("{}{path}/", self.wrapper);
        for (name, entry) in self
            .entries
            .range(prefix.clone()..)
            .take_while(|(name, _)| name.starts_with(&prefix))
        {
            let relative = &name[prefix.len()..];
            if !keep(relative) {
                continue;
            }
            budget.charge(entry.size)?;
            let target = root.join(relative);
            let parent = target.parent().ok_or(ZIP_INVALID)?;
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            let mut output = std::fs::File::create_new(target).map_err(|err| err.to_string())?;
            let input = self.zip.by_index(entry.index).map_err(|_| ZIP_INVALID)?;
            let copied = std::io::copy(&mut input.take(entry.size + 1), &mut output)
                .map_err(|err| err.to_string())?;
            if copied != entry.size {
                return Err(ZIP_INVALID.into());
            }
        }
        Ok(())
    }

    pub(super) fn read(&mut self, path: &str, limit: u64) -> Result<Option<Vec<u8>>, String> {
        let Some(entry) = self.entries.get(&format!("{}{path}", self.wrapper)) else {
            return Ok(None);
        };
        if entry.size > limit {
            return Ok(None);
        }
        let member = self.zip.by_index(entry.index).map_err(|_| ZIP_INVALID)?;
        let mut bytes = Vec::new();
        member
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ZIP_INVALID)?;
        if bytes.len() as u64 != entry.size {
            return Err(ZIP_INVALID.into());
        }
        Ok(Some(bytes))
    }
}
