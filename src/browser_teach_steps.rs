use serde_json::{Value, json};
use std::time::{Duration, Instant};
use url::Url;

const STEP_LIMIT: usize = 200;
const TEXT_LIMIT: usize = 120;
const LIFETIME: Duration = Duration::from_secs(600);

pub(super) struct Lesson {
    deadline: Instant,
    steps: Vec<Value>,
}

impl Lesson {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            deadline: now + LIFETIME,
            steps: Vec::new(),
        }
    }

    pub(super) fn remaining(&self, now: Instant) -> Duration {
        if self.steps.len() >= STEP_LIMIT {
            return Duration::ZERO;
        }
        self.deadline.saturating_duration_since(now)
    }

    pub(super) fn page(&mut self, url: &Url, now: Instant) {
        if let Some(step) = step(url, "page")
            && !self.remaining(now).is_zero()
            && self.steps.last() != Some(&step)
        {
            self.steps.push(step);
        }
    }

    pub(super) fn click(&mut self, url: &Url, event: &Value, now: Instant) {
        if self.remaining(now).is_zero() || path_key(url).as_deref() != event["path"].as_str() {
            return;
        }
        let Some(role @ ("button" | "link" | "tab")) = event["role"].as_str() else {
            return;
        };
        if let Some(mut step) = step(url, "click") {
            step["role"] = json!(role);
            self.steps.push(step);
        }
    }

    pub(super) fn finish(self, save: bool) -> Value {
        if save { json!(self.steps) } else { json!([]) }
    }
}

pub(super) fn path_key(url: &Url) -> Option<String> {
    matches!(url.scheme(), "http" | "https")
        .then(|| format!("{}{}", url.origin().ascii_serialization(), url.path()))
}

fn step(url: &Url, kind: &str) -> Option<Value> {
    path_key(url)?;
    let path = url
        .path()
        .split('/')
        .map(|segment| {
            let number = segment.bytes().any(|ch| ch.is_ascii_digit());
            let code = (8..).contains(&segment.len())
                && segment
                    .bytes()
                    .all(|ch| ch.is_ascii_hexdigit() || ch == b'-');
            let mixed = segment.len() >= 16
                && segment.bytes().any(|ch| ch.is_ascii_alphabetic())
                && !segment.contains(['-', '.']);
            if segment.len() >= 32 || (number && (code || mixed)) || segment.contains('%') {
                ":id"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    Some(json!({
        "kind": kind,
        "host": crate::js::slice(url.host_str()?, TEXT_LIMIT),
        "path": crate::js::slice(&path, TEXT_LIMIT),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lesson_records_only_sanitized_page_paths_and_structural_click_roles() {
        let now = Instant::now();
        let url =
            Url::parse("https://fixture.invalid/view/abc0123456789def?private=fixture#fragment")
                .unwrap();
        let mut lesson = Lesson::new(now);
        lesson.page(&url, now);
        lesson.page(&url, now);
        lesson.click(
            &url,
            &json!({"path": "https://other.invalid/view", "role": "link"}),
            now,
        );
        lesson.click(
            &url,
            &json!({"path": path_key(&url), "role": "textbox", "value": "fixture"}),
            now,
        );
        lesson.click(
            &url,
            &json!({"path": path_key(&url), "role": "link", "name": "fixture label"}),
            now,
        );
        assert_eq!(
            lesson.finish(true),
            json!([
                {"kind": "page", "host": "fixture.invalid", "path": "/view/:id"},
                {"kind": "click", "host": "fixture.invalid", "path": "/view/:id", "role": "link"},
            ])
        );
    }

    #[test]
    fn lesson_is_bounded_by_time_and_count_and_can_be_discarded() {
        let now = Instant::now();
        let url = Url::parse("https://fixture.invalid/start").unwrap();
        let mut lesson = Lesson::new(now);
        let click = json!({"path": path_key(&url), "role": "button"});
        lesson.click(&url, &click, now + LIFETIME);
        assert!(lesson.steps.is_empty());
        for _ in 0..=STEP_LIMIT {
            lesson.click(&url, &click, now);
        }
        assert_eq!(lesson.steps.len(), STEP_LIMIT);
        assert_eq!(lesson.finish(false), json!([]));
    }
}
