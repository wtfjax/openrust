use super::reader::{self, Items};
use crate::js;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_SKILLS: usize = 200;
const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 10 * 1024 * 1024;
const MAX_ENTRIES: usize = 50_000;
const UNSAFE: &str = "unsafeFile";
const INVALID: &str = "invalidSkill";

#[derive(Default)]
pub(super) struct Inventory {
    plain: Vec<String>,
    scripts: Vec<String>,
    skipped: Vec<(String, &'static str)>,
    bundled: usize,
}

impl Inventory {
    pub(super) fn append(self, items: &mut Items) {
        if !self.plain.is_empty() {
            items.add(
                "skills",
                "skills",
                "ready",
                self.plain.len(),
                self.plain.iter().map(String::as_str),
                None,
            );
        }
        for slug in self.scripts {
            items.add(
                &format!("skill:{slug}"),
                "skill",
                "approve",
                1,
                [slug.as_str()],
                Some("scripts"),
            );
        }
        for (name, reason) in self.skipped {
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
            .map(|(name, _)| name.as_str())
            .or_else(|| directory.file_name().and_then(|name| name.to_str()))
            .unwrap_or("SKILL.md");
        if label == "openbot-export" {
            continue;
        }
        if bundled.contains(label) {
            inventory.bundled += 1;
            continue;
        }
        let scripts = match inspect_tree(&directory, &mut entries) {
            Ok(script) if header.as_ref().is_some_and(|(_, valid)| *valid) => script,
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
        if !slugs.insert(slug.clone()) {
            inventory.skipped.push((label.to_owned(), "duplicateSkill"));
        } else if scripts {
            inventory.scripts.push(slug);
        } else {
            inventory.plain.push(slug);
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

fn header(path: &Path) -> Result<Option<(String, bool)>, String> {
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
    Ok(Some((
        name.to_owned(),
        js::len(name) <= 80 && !desc.is_empty() && js::len(desc) <= 1024,
    )))
}

// The preview examines names and file metadata. Only SKILL.md is opened for package metadata.
fn inspect_tree(root: &Path, entries: &mut usize) -> Result<bool, &'static str> {
    let mut pending = vec![(root.to_path_buf(), String::new())];
    let mut seen = HashSet::new();
    let mut count = 0;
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
                count += 1;
                total = meta
                    .len()
                    .checked_add(total)
                    .filter(|total| *total <= MAX_BYTES)
                    .ok_or(INVALID)?;
                if count > MAX_FILES {
                    return Err(INVALID);
                }
                scripts |= has_code(&relative);
            } else {
                return Err(UNSAFE);
            }
        }
    }
    Ok(scripts)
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
