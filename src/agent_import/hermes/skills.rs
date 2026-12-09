use super::reader::{self, Items};
use crate::agent_import::archive::ExtractionBudget;
use crate::js;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_SKILLS: usize = 200;
const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 10 * 1024 * 1024;
const MAX_ENTRIES: usize = 50_000;
const UNSAFE: &str = "unsafeFile";
const INVALID: &str = "invalidSkill";

#[derive(Default)]
pub(super) struct Inventory {
    pub(super) packages: Vec<Package>,
    skipped: Vec<(String, &'static str)>,
    bundled: usize,
}

impl Inventory {
    pub(super) fn append(&self, items: &mut Items) {
        let plain: Vec<_> = self
            .packages
            .iter()
            .filter(|package| !package.scripts)
            .collect();
        if !plain.is_empty() {
            items.add(
                "skills",
                "skills",
                "ready",
                plain.len(),
                plain.iter().map(|package| package.slug.as_str()),
                None,
            );
        }
        for package in self.packages.iter().filter(|package| package.scripts) {
            let slug = &package.slug;
            items.add(
                &format!("skill:{slug}"),
                "skill",
                "approve",
                1,
                [slug.as_str()],
                Some("scripts"),
            );
        }
        for (name, reason) in &self.skipped {
            items.add(
                &format!("skipped-skill:{name}"),
                "skill",
                "skipped",
                1,
                [name.as_str()],
                Some(reason),
            );
        }
        if self.bundled > 0 {
            items.add(
                "builtInSkills",
                "builtInSkills",
                "skipped",
                self.bundled,
                [],
                Some("builtIn"),
            );
        }
    }
}

pub(super) struct Package {
    pub(super) slug: String,
    pub(super) scripts: bool,
    directory: PathBuf,
    fingerprint: [u8; 32],
    markdown: [u8; 32],
}

struct Entry {
    path: String,
    bytes: u64,
    modified: Option<SystemTime>,
}

struct Tree {
    scripts: bool,
    files: Vec<Entry>,
}

impl Tree {
    fn fingerprint(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update([u8::from(self.scripts)]);
        for entry in &self.files {
            hash.update(entry.path.as_bytes());
            hash.update([0]);
            hash.update(entry.bytes.to_le_bytes());
            hash.update(format!("{:?}\0", entry.modified).as_bytes());
        }
        hash.finalize().into()
    }
}

impl Package {
    pub(super) fn copy(
        &self,
        source_root: &Path,
        target: &Path,
        budget: &mut ExtractionBudget,
    ) -> Result<(), String> {
        let changed = "A Hermes skill changed after preview. Preview the folder again.";
        crate::skills::check_package_paths(source_root, &self.directory)?;
        if fs::canonicalize(source_root).map_err(|err| err.to_string())? != source_root {
            return Err(changed.into());
        }
        let mut entries = MAX_ENTRIES;
        let tree = inspect_tree(&self.directory, &mut entries).map_err(|_| changed)?;
        if tree.fingerprint() != self.fingerprint || !self.same_markdown()? {
            return Err(changed.into());
        }
        let destination = target.join(&self.slug);
        for entry in tree.files {
            let path = self.directory.join(&entry.path);
            crate::skills::check_package_paths(source_root, &path)?;
            let file = reader::open_regular(&path)?.ok_or(changed)?;
            let metadata = file.metadata().map_err(|err| err.to_string())?;
            if metadata.len() != entry.bytes || metadata.modified().ok() != entry.modified {
                return Err(changed.into());
            }
            budget.charge(entry.bytes)?;
            let target = destination.join(&entry.path);
            let parent = target.parent().ok_or(changed)?;
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            let mut output = File::create_new(target).map_err(|err| err.to_string())?;
            let count = io::copy(&mut file.take(entry.bytes + 1), &mut output)
                .map_err(|err| err.to_string())?;
            if count != entry.bytes {
                return Err(changed.into());
            }
        }
        entries = MAX_ENTRIES;
        let latest = inspect_tree(&self.directory, &mut entries).map_err(|_| changed)?;
        if latest.fingerprint() != self.fingerprint || !self.same_markdown()? {
            return Err(changed.into());
        }
        Ok(())
    }

    fn same_markdown(&self) -> Result<bool, String> {
        let current = reader::bytes(&self.directory.join("SKILL.md"))?;
        Ok(current.is_some_and(|bytes| <[u8; 32]>::from(Sha256::digest(bytes)) == self.markdown))
    }
}

pub(super) fn read(folder: &Path) -> Result<Inventory, String> {
    let mut inventory = Inventory::default();
    if !reader::is_dir(folder)? {
        return Ok(inventory);
    }
    let manifest = reader::text(&folder.join(".bundled_manifest"))?.unwrap_or_default();
    let bundled: HashSet<_> = manifest
        .lines()
        .filter_map(|line| line.split(':').next())
        .map(js::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut entries = MAX_ENTRIES;
    let mut slugs = HashSet::new();
    for directory in folders(folder, &mut entries)? {
        let header = header(&directory.join("SKILL.md"))?;
        let label = header
            .as_ref()
            .map(|header| header.name.as_str())
            .or_else(|| directory.file_name().and_then(|name| name.to_str()))
            .unwrap_or("SKILL.md");
        if label == "openbot-export" {
            continue;
        }
        if bundled.contains(label) {
            inventory.bundled += 1;
            continue;
        }
        let tree = match inspect_tree(&directory, &mut entries) {
            Ok(tree) if header.as_ref().is_some_and(|entry| entry.valid) => tree,
            Err(reason) => {
                inventory.skipped.push((label.to_owned(), reason));
                continue;
            }
            Ok(_) => {
                inventory.skipped.push((label.to_owned(), INVALID));
                continue;
            }
        };
        let slug = crate::skills::library::slugify(label);
        if !crate::paths::portable_relative(&slug) {
            inventory.skipped.push((label.to_owned(), UNSAFE));
        } else if !slugs.insert(slug.clone()) {
            inventory.skipped.push((label.to_owned(), "duplicateSkill"));
        } else {
            inventory.packages.push(Package {
                slug,
                scripts: tree.scripts,
                fingerprint: tree.fingerprint(),
                directory,
                markdown: header.ok_or("Missing Hermes skill metadata.")?.digest,
            });
        }
    }
    Ok(inventory)
}

fn folders(folder: &Path, entries: &mut usize) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    for parent in reader::sorted_names(folder, entries)? {
        if found.len() == MAX_SKILLS {
            break;
        }
        let Some(name) = parent.to_str().filter(|name| !name.starts_with('.')) else {
            continue;
        };
        let directory = folder.join(name);
        if !reader::is_dir(&directory)? {
            continue;
        }
        if reader::metadata(&directory.join("SKILL.md"))?.is_some() {
            found.push(directory);
            continue;
        }
        for child in reader::sorted_names(&directory, entries)? {
            let Some(name) = child.to_str().filter(|name| !name.starts_with('.')) else {
                continue;
            };
            let path = directory.join(name);
            if reader::is_dir(&path)? && reader::metadata(&path.join("SKILL.md"))?.is_some() {
                found.push(path);
                if found.len() == MAX_SKILLS {
                    break;
                }
            }
        }
    }
    Ok(found)
}

struct Header {
    name: String,
    valid: bool,
    digest: [u8; 32],
}

fn header(path: &Path) -> Result<Option<Header>, String> {
    let Some(bytes) = reader::bytes(path)? else {
        return Ok(None);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(None);
    };
    let Ok((yaml, _)) = crate::skills::split_skill_markdown(text.trim_start_matches('\u{feff}'))
    else {
        return Ok(None);
    };
    let Ok(yaml) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(yaml) else {
        return Ok(None);
    };
    let Some(name) = yaml["name"]
        .as_str()
        .map(js::trim)
        .filter(|name| !name.is_empty())
    else {
        return Ok(None);
    };
    let desc = yaml["description"]
        .as_str()
        .map(js::trim)
        .unwrap_or_default();
    Ok(Some(Header {
        name: name.to_owned(),
        valid: js::len(name) <= 80 && !desc.is_empty() && js::len(desc) <= 1024,
        digest: Sha256::digest(bytes).into(),
    }))
}

// The preview examines names and file metadata. Only SKILL.md is opened for package metadata.
fn inspect_tree(root: &Path, entries: &mut usize) -> Result<Tree, &'static str> {
    let mut pending = vec![(root.to_path_buf(), String::new())];
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut total = 0;
    let mut scripts = false;
    while let Some((directory, prefix)) = pending.pop() {
        if !reader::is_dir(&directory).map_err(|_| INVALID)? {
            return Err(UNSAFE);
        }
        for entry in reader::sorted_names(&directory, entries).map_err(|_| INVALID)? {
            let name = entry.to_str().ok_or(UNSAFE)?;
            if matches!(name, ".git" | "node_modules" | ".DS_Store") {
                continue;
            }
            let path = directory.join(name);
            let relative = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            let meta = reader::metadata(&path)
                .map_err(|_| INVALID)?
                .ok_or(INVALID)?;
            if crate::skills::is_package_symlink(&meta)
                || !crate::skills::safe_package_path(&relative)
                || !seen.insert(relative.to_lowercase())
            {
                return Err(UNSAFE);
            }
            if meta.is_dir() {
                if !matches!(
                    name,
                    "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache"
                ) {
                    pending.push((path, relative));
                }
            } else if meta.is_file() {
                total = meta
                    .len()
                    .checked_add(total)
                    .filter(|total| *total <= MAX_BYTES)
                    .ok_or(INVALID)?;
                if files.len() == MAX_FILES {
                    return Err(INVALID);
                }
                scripts |= has_code(&relative);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    scripts |= meta.permissions().mode() & 0o111 != 0;
                }
                files.push(Entry {
                    path: relative,
                    bytes: meta.len(),
                    modified: meta.modified().ok(),
                });
            } else {
                return Err(UNSAFE);
            }
        }
    }
    Ok(Tree { scripts, files })
}

fn has_code(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.starts_with("scripts/")
        || path.starts_with("bin/")
        || path.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext,
                "sh" | "bash"
                    | "zsh"
                    | "fish"
                    | "py"
                    | "js"
                    | "mjs"
                    | "cjs"
                    | "ts"
                    | "rb"
                    | "pl"
                    | "php"
                    | "ps1"
                    | "bat"
                    | "cmd"
                    | "exe"
                    | "go"
                    | "rs"
                    | "lua"
                    | "jar"
            )
        })
}
