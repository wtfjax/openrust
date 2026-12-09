//! Local preparation for the marketplace submission flow.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{library, local};
use crate::agent_duplicate::{AVATAR_BYTES, valid_image};

const DRAFT_LIFETIME: Duration = Duration::from_secs(30 * 60);
const MAX_DRAFTS: usize = 16;
const MAX_DRAFT_BYTES: usize = 32 * 1024 * 1024;
const EXPIRED: &str = "The selected skill package expired. Choose it again.";
const INVALID_ICON: &str = "Choose a valid PNG, JPEG, or WebP image up to 512 KB.";
const OFFLINE: &str = "The skill package is ready. Marketplace submission is unavailable.";

struct Draft {
    archive: Arc<[u8]>,
    created_at: Instant,
}

#[derive(Default)]
pub(crate) struct Drafts(Mutex<BTreeMap<String, Draft>>);

#[derive(Debug)]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "Awaiting the authenticated marketplace transport")
)]
struct PreparedSubmission<'a> {
    archive: Arc<[u8]>,
    bundle_name: String,
    category: &'a str,
    skill_id: Option<&'a str>,
    show_creator_avatar: Option<bool>,
    icon: Option<(&'a str, Vec<u8>)>,
}

impl Drafts {
    pub(super) fn choose(&self, pick: impl FnOnce() -> Option<PathBuf>) -> Result<Value, String> {
        let Some(path) = pick() else {
            return Ok(Value::Null);
        };
        let bytes = local::read_package(&path)?;
        let files = local::unpack(&bytes)?;
        let document = local::document(&files)?;
        let mut names: Vec<_> = files.keys().collect();
        names.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        let id = uuid::Uuid::new_v4().to_string();
        let preview = json!({
            "draftId": id,
            "name": document.name,
            "description": document.description,
            "slug": library::slugify(&document.name),
            "files": names,
            "size": bytes.len(),
        });

        let mut drafts = self.0.lock().map_err(|e| e.to_string())?;
        drafts.retain(|_, draft| draft.created_at.elapsed() <= DRAFT_LIFETIME);
        let retained_bytes: usize = drafts.values().map(|draft| draft.archive.len()).sum();
        if drafts.len() >= MAX_DRAFTS || retained_bytes + bytes.len() > MAX_DRAFT_BYTES {
            return Err(
                "Too many skill packages are staged. Try again after a draft expires.".into(),
            );
        }
        drafts.insert(
            id,
            Draft {
                archive: bytes.into(),
                created_at: Instant::now(),
            },
        );
        Ok(preview)
    }

    fn prepare<'a>(&self, payload: &'a Value) -> Result<PreparedSubmission<'a>, String> {
        let category = payload["category"]
            .as_str()
            .filter(|category| {
                matches!(
                    *category,
                    "productivity"
                        | "documents"
                        | "design"
                        | "research"
                        | "data-analytics"
                        | "automation"
                        | "coding"
                        | "other"
                )
            })
            .ok_or("Invalid skill submission.")?;
        let id = identifier(&payload["draftId"], "draftId")?;
        let show_creator_avatar = payload
            .get("showCreatorAvatar")
            .map(|value| {
                value
                    .as_bool()
                    .ok_or("showCreatorAvatar must be a boolean.")
            })
            .transpose()?;
        let icon = match payload.get("icon") {
            Some(Value::Null) => None,
            Some(value) => Some(parse_icon(value)?),
            None => return Err(INVALID_ICON.into()),
        };
        let skill_id = payload
            .get("skillId")
            .map(|value| identifier(value, "skillId"))
            .transpose()?;
        let archive = {
            let mut drafts = self.0.lock().map_err(|e| e.to_string())?;
            drafts.retain(|_, draft| draft.created_at.elapsed() <= DRAFT_LIFETIME);
            drafts.get(id).ok_or(EXPIRED)?.archive.clone()
        };

        let files = local::unpack(&archive)?;
        let document = local::document(&files)?;
        if files.keys().any(|path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            name.eq_ignore_ascii_case("id_rsa") || name.eq_ignore_ascii_case("id_ed25519")
        }) {
            return Err("The skill contains a forbidden file.".into());
        }
        let slug = library::catalog_slug(&document.name);
        if slug.is_empty() {
            return Err("The skill name cannot form a valid slug.".into());
        }
        Ok(PreparedSubmission {
            archive,
            bundle_name: format!("{slug}.zip"),
            category,
            skill_id,
            show_creator_avatar,
            icon,
        })
    }

    pub(super) fn submit(&self, payload: &Value) -> Result<Value, String> {
        let _prepared = self.prepare(payload)?;
        // Consume the draft only after an authenticated transport returns a submission.
        Err(OFFLINE.into())
    }
}

fn identifier<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    let id = value
        .as_str()
        .filter(|id| !crate::js::trim(id).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(id) > 128 {
        return Err(format!("{field} is too long."));
    }
    Ok(id)
}

fn parse_icon(value: &Value) -> Result<(&str, Vec<u8>), String> {
    let mime = value["mimeType"].as_str().ok_or(INVALID_ICON)?;
    if !value["bytes"]["__openrustBytes"]
        .as_str()
        .is_some_and(|data| data.len() <= AVATAR_BYTES.div_ceil(3) * 4)
    {
        return Err(INVALID_ICON.into());
    }
    let bytes = crate::js::bytes(&value["bytes"]).ok_or(INVALID_ICON)?;
    if !valid_image(mime, &bytes) {
        return Err(INVALID_ICON.into());
    }
    Ok((mime, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{Cursor, Write};
    use std::path::Path;
    use zip::{ZipWriter, write::SimpleFileOptions};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("openrust-submit-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const SKILL: &str =
        "---\nname: Example Notes\ndescription: Synthetic fixture\n---\nRecord an example.";

    fn archive_at(path: &Path, markup: &str, additional_file: &str) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in [("SKILL.md", markup), (additional_file, "Synthetic asset")] {
            zip.start_file(format!("package/{name}"), SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        let archive = zip.finish().unwrap().into_inner();
        fs::write(path, &archive).unwrap();
        archive
    }

    fn input(preview: Value) -> Value {
        json!({ "draftId": preview["draftId"], "category": "documents", "icon": null })
    }

    #[test]
    fn prepares_exact_selected_zip_as_a_revision_without_submitting_it() {
        let fixture = Fixture::new();
        let path = fixture.0.join("example.zip");
        let archive = archive_at(&path, SKILL, "asset.txt");
        let drafts = Drafts::default();
        let mut payload = input(drafts.choose(|| Some(path.clone())).unwrap());
        archive_at(
            &path,
            &SKILL.replace("Example Notes", "Changed Notes"),
            "changed.txt",
        );
        let changed = fs::read(&path).unwrap();
        payload["skillId"] = json!("existing-catalog-skill");
        payload["showCreatorAvatar"] = json!(false);
        payload["icon"] = json!({
            "mimeType": "image/png",
            "bytes": { "__openrustBytes": "iVBORw0KGgo=" },
        });

        let prepared = drafts.prepare(&payload).unwrap();
        assert_eq!(&*prepared.archive, archive);
        assert_eq!(prepared.bundle_name, "example-notes.zip");
        assert_eq!(prepared.category, "documents");
        assert_eq!(prepared.skill_id, Some("existing-catalog-skill"));
        assert_eq!(prepared.show_creator_avatar, Some(false));
        assert_eq!(
            prepared.icon.unwrap(),
            ("image/png", b"\x89PNG\r\n\x1a\n".to_vec())
        );
        assert_eq!(drafts.submit(&payload).unwrap_err(), OFFLINE);
        assert!(drafts.prepare(&payload).is_ok());
        assert_eq!(fs::read(path).unwrap(), changed);
    }

    #[test]
    fn snapshots_folder_packages_and_expires_drafts_without_leaking_between_backends() {
        let fixture = Fixture::new();
        let path = fixture.0.join("SKILL.md");
        fs::write(&path, SKILL).unwrap();
        let drafts = Drafts::default();
        assert_eq!(drafts.choose(|| None).unwrap(), Value::Null);
        let payload = input(drafts.choose(|| Some(fixture.0.clone())).unwrap());
        fs::write(path, "Changed synthetic fixture").unwrap();

        let prepared = drafts.prepare(&payload).unwrap();
        let files = local::unpack(&prepared.archive).unwrap();
        assert_eq!(files["SKILL.md"].bytes, SKILL.as_bytes());
        assert!(prepared.skill_id.is_none());
        assert!(prepared.show_creator_avatar.is_none());
        assert!(prepared.icon.is_none());
        assert_eq!(Drafts::default().prepare(&payload).unwrap_err(), EXPIRED);

        let id = payload["draftId"].as_str().unwrap();
        drafts.0.lock().unwrap().get_mut(id).unwrap().created_at =
            Instant::now() - DRAFT_LIFETIME - Duration::from_secs(1);
        assert_eq!(drafts.prepare(&payload).unwrap_err(), EXPIRED);
        assert!(drafts.0.lock().unwrap().is_empty());
    }

    #[test]
    fn validates_the_submission_payload_and_marketplace_package_rules() {
        let fixture = Fixture::new();
        let path = fixture.0.join("example.zip");
        archive_at(&path, SKILL, "asset.txt");
        let drafts = Drafts::default();
        let payload = input(drafts.choose(|| Some(path.clone())).unwrap());
        for (field, value, error) in [
            ("category", json!("unknown"), "Invalid skill submission."),
            ("draftId", json!(" "), "draftId is required."),
            (
                "showCreatorAvatar",
                json!(null),
                "showCreatorAvatar must be a boolean.",
            ),
            ("skillId", json!(null), "skillId is required."),
            ("skillId", json!("𐐷".repeat(65)), "skillId is too long."),
            (
                "icon",
                json!({ "mimeType": "image/jpeg", "bytes": { "__openrustBytes": "iVBORw0KGgo=" } }),
                INVALID_ICON,
            ),
        ] {
            let mut invalid = payload.clone();
            invalid[field] = value;
            assert_eq!(drafts.prepare(&invalid).unwrap_err(), error);
        }
        let mut missing_icon = payload.clone();
        missing_icon.as_object_mut().unwrap().remove("icon");
        assert_eq!(drafts.prepare(&missing_icon).unwrap_err(), INVALID_ICON);
        for category in [
            "productivity",
            "documents",
            "design",
            "research",
            "data-analytics",
            "automation",
            "coding",
            "other",
        ] {
            let mut valid = payload.clone();
            valid["category"] = json!(category);
            assert!(drafts.prepare(&valid).is_ok());
        }

        for (markup, asset, error) in [
            (
                SKILL.to_owned(),
                "references/ID_ED25519",
                "The skill contains a forbidden file.",
            ),
            (
                SKILL.replace("Example Notes", "例"),
                "asset.txt",
                "The skill name cannot form a valid slug.",
            ),
        ] {
            archive_at(&path, &markup, asset);
            let invalid = input(drafts.choose(|| Some(path.clone())).unwrap());
            assert_eq!(drafts.prepare(&invalid).unwrap_err(), error);
        }
    }

    #[test]
    fn limits_retained_drafts_without_evicting_an_active_selection() {
        let fixture = Fixture::new();
        let path = fixture.0.join("example.zip");
        archive_at(&path, SKILL, "asset.txt");
        let drafts = Drafts::default();
        let first = input(drafts.choose(|| Some(path.clone())).unwrap());
        for _ in 1..MAX_DRAFTS {
            drafts.choose(|| Some(path.clone())).unwrap();
        }
        assert!(drafts.choose(|| Some(path)).is_err());
        assert!(drafts.prepare(&first).is_ok());
    }
}
