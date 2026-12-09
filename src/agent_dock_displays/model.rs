use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

const MAX_DISPLAYS: usize = 16;
const MAX_LABEL_UNITS: usize = 200;
const MAX_SAFE_ID: u64 = (1 << 53) - 1;

pub(super) struct Monitor {
    pub source: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Monitor {
    fn bounds(&self) -> (i32, i32, u32, u32) {
        (self.x, self.y, self.width, self.height)
    }

    fn matches(&self, other: &Self) -> bool {
        match (&self.source, &other.source) {
            (Some(name), Some(other_name)) => name == other_name,
            _ => self.bounds() == other.bounds(),
        }
    }

    fn fallback_identity(&self) -> String {
        match &self.source {
            Some(source) => format!("source:{source}"),
            None => format!(
                "desktop:{}/{}/{}/{}",
                self.x, self.y, self.width, self.height
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct Target {
    pub device_path: String,
    pub label: String,
    pub internal: bool,
}

pub(crate) fn is_main_document(url: &url::Url) -> bool {
    matches!(url.path(), "/" | "/index.html")
        && !url
            .query_pairs()
            .any(|(key, _)| key == "window" || key == "surface")
}

pub(super) struct Display {
    pub index: usize,
    pub id: u64,
    pub label: String,
    pub primary: bool,
    pub internal: bool,
}

impl Display {
    pub(super) fn info(&self) -> Value {
        json!({
            "id": self.id, "label": self.label, "primary": self.primary, "internal": self.internal,
        })
    }
}

pub(super) fn resolve_displays(
    monitors: Vec<Monitor>,
    primary: Option<Monitor>,
    targets: &HashMap<String, Target>,
) -> Vec<Display> {
    let mut monitors: Vec<_> = monitors
        .into_iter()
        .enumerate()
        .filter(|(_, monitor)| monitor.width > 0 && monitor.height > 0)
        .map(|(index, monitor)| {
            let primary = primary
                .as_ref()
                .is_some_and(|primary| monitor.matches(primary));
            (index, monitor, primary)
        })
        .collect();
    monitors.sort_by_key(|(_, monitor, primary)| (!primary, monitor.x, monitor.y));

    let mut sources = HashSet::new();
    let mut ids = HashSet::new();
    monitors
        .into_iter()
        .filter_map(|(index, monitor, primary)| {
            let fallback = monitor.fallback_identity();
            if !sources.insert(fallback.clone()) {
                return None;
            }
            let target = monitor
                .source
                .as_ref()
                .and_then(|source| targets.get(source));
            let device = target
                .filter(|target| !target.device_path.is_empty())
                .map(|target| format!("device:{}", target.device_path.to_ascii_uppercase()));
            let id = device
                .into_iter()
                .chain([fallback])
                .map(|identity| display_id(&identity))
                .find(|id| ids.insert(*id))?;
            let label = target
                .map(|target| target.label.trim())
                .filter(|label| !label.is_empty())
                .or(monitor.source.as_deref())
                .unwrap_or_default();
            Some(Display {
                index,
                id,
                label: truncate_label(label).into(),
                primary,
                internal: target.is_some_and(|target| target.internal),
            })
        })
        .take(MAX_DISPLAYS)
        .collect()
}

fn display_id(identity: &str) -> u64 {
    let digest = Sha256::digest(identity.as_bytes());
    u64::from_le_bytes(digest[..8].try_into().unwrap()) & MAX_SAFE_ID
}

fn truncate_label(label: &str) -> &str {
    let mut units = 0;
    for (position, character) in label.char_indices() {
        units += character.len_utf16();
        if units > MAX_LABEL_UNITS {
            return &label[..position];
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list_displays(
        monitors: Vec<Monitor>,
        primary: Option<Monitor>,
        targets: &HashMap<String, Target>,
    ) -> Value {
        Value::Array(
            resolve_displays(monitors, primary, targets)
                .iter()
                .map(Display::info)
                .collect(),
        )
    }

    fn monitor(source: Option<&str>, x: i32, y: i32, width: u32, height: u32) -> Monitor {
        Monitor {
            source: source.map(str::to_owned),
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn it_marks_the_primary_and_orders_the_rest_using_physical_desktop_coordinates() {
        // The far-left display runs at 200%, and the nearer one at 100%.
        // Scaling their absolute origins separately would reverse their order.
        let displays = list_displays(
            vec![
                monitor(Some("NEAR"), -1920, 0, 1920, 1080),
                monitor(Some("MAIN"), 0, 0, 1920, 1080),
                monitor(Some("FAR"), -3520, -100, 1600, 1200),
            ],
            Some(monitor(None, 0, 0, 1920, 1080)),
            &HashMap::from([(
                "MAIN".into(),
                Target {
                    device_path: "PANEL".into(),
                    label: "Built-in display".into(),
                    internal: true,
                },
            )]),
        );
        assert_eq!(
            displays[0],
            json!({
                "id": display_id("device:PANEL"),
                "label": "Built-in display",
                "primary": true,
                "internal": true,
            })
        );
        assert_eq!(displays[1]["label"], "FAR");
        assert_eq!(displays[2]["label"], "NEAR");
        assert_eq!(displays[1]["primary"], false);
        assert_eq!(displays[1]["internal"], false);
    }

    #[test]
    fn device_identity_survives_changed_source_names_resolution_and_position() {
        let display = |source: &str, path: &str, x, width| {
            list_displays(
                vec![monitor(Some(source), x, 0, width, 1080)],
                None,
                &HashMap::from([(
                    source.into(),
                    Target {
                        device_path: path.into(),
                        ..Target::default()
                    },
                )]),
            )
        };
        let before = display("DISPLAY1", "panel#A", -1920, 1920);
        let after = display("DISPLAY4", "PANEL#A", 0, 3840);
        let different = display("DISPLAY4", "PANEL#B", 0, 3840);
        assert_eq!(before[0]["id"], after[0]["id"]);
        assert_ne!(after[0]["id"], different[0]["id"]);
        assert!(after[0]["id"].as_u64().unwrap() <= MAX_SAFE_ID);
    }

    #[test]
    fn unavailable_metadata_still_produces_a_bounded_list_with_unique_ids() {
        let mut monitors: Vec<_> = (0..20)
            .map(|i| monitor(Some(&format!("DISPLAY{i}")), i * 1920, 0, 1920, 1080))
            .collect();
        monitors.push(monitor(Some("DISPLAY0"), 0, 0, 1920, 1080));
        monitors.push(monitor(None, -10, -10, 0, 0));
        let metadata = HashMap::from([(
            "DISPLAY19".into(),
            Target {
                label: format!("a{}😀", "😀".repeat(99)),
                ..Target::default()
            },
        )]);
        let displays = list_displays(
            monitors,
            Some(monitor(Some("DISPLAY19"), 0, 0, 1920, 1080)),
            &metadata,
        );
        let rows = displays.as_array().unwrap();
        assert_eq!(rows.len(), MAX_DISPLAYS);
        assert_eq!(rows[0]["primary"], true);
        assert_eq!(
            rows[0]["label"].as_str().unwrap().encode_utf16().count(),
            199
        );
        assert_eq!(rows[1]["label"], "DISPLAY0");
        assert_eq!(rows[2]["label"], "DISPLAY1");
        assert_eq!(
            rows.iter()
                .map(|row| row["id"].as_u64().unwrap())
                .collect::<HashSet<_>>()
                .len(),
            MAX_DISPLAYS
        );
    }

    #[test]
    fn only_the_main_document_path_is_eligible_after_checking_the_window_and_origin() {
        let allowed = |path| {
            let url = url::Url::parse(&format!("http://tauri.localhost{path}")).unwrap();
            is_main_document(&url)
        };
        assert!(allowed("/"));
        assert!(allowed("/index.html"));
        assert!(!allowed("/helper.html?surface=agent-dock"));
        assert!(!allowed("/index.html?window=chat"));
        assert!(!allowed("/?%73urface=agent-dock"));
    }
}
