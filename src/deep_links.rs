//! Delivers desktop links to the main renderer after it subscribes.

use serde_json::{Value, json};
use std::sync::Mutex;
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Template,
    Marketplace,
}

impl Target {
    pub(crate) fn from_channel(channel: &str) -> Option<Self> {
        match channel {
            "agent-templates:take-pending-link" => Some(Self::Template),
            "marketplace:take-pending-listing" => Some(Self::Marketplace),
            _ => None,
        }
    }

    fn event_channel(self) -> &'static str {
        match self {
            // coverage-partial: agent-templates:open-link — entrega ao app por argumentos; falta associação do protocolo no instalador.
            Self::Template => "agent-templates:open-link",
            // coverage-partial: marketplace:open-listing — entrega ao app por argumentos; falta associação do protocolo no instalador.
            Self::Marketplace => "marketplace:open-listing",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ListingKind {
    Agent,
    Skill,
}

impl ListingKind {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Skill => "skill",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Link {
    destination: Destination,
    id: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Destination {
    Template,
    Listing(ListingKind),
}

impl Link {
    fn target(&self) -> Target {
        match self.destination {
            Destination::Template => Target::Template,
            Destination::Listing(_) => Target::Marketplace,
        }
    }

    fn payload(&self) -> Value {
        match &self.destination {
            Destination::Template => json!(self.id),
            Destination::Listing(kind) => json!({ "kind": kind.as_str(), "id": self.id }),
        }
    }

    pub(crate) fn event(&self) -> Value {
        json!({ "channel": self.target().event_channel(), "value": self.payload() })
    }
}

#[derive(Default)]
pub(crate) struct Links(Mutex<State>);

#[derive(Default)]
struct State {
    receiver_ready: bool,
    // The latest link replaces an older pending link, even if they have different targets.
    pending: Option<Link>,
}

impl Links {
    pub(crate) fn receive<'a>(
        &self,
        urls: impl IntoIterator<Item = &'a str>,
        deliver: impl FnOnce(&Link) -> bool,
    ) -> bool {
        let Some(link) = urls.into_iter().find_map(parse) else {
            return false;
        };
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.pending = if state.receiver_ready && deliver(&link) {
            None
        } else {
            Some(link)
        };
        true
    }

    pub(crate) fn take(&self, target: Target) -> Value {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.receiver_ready = true;
        state
            .pending
            .take_if(|link| link.target() == target)
            .map_or(Value::Null, |link| link.payload())
    }

    pub(crate) fn page_loading(&self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .receiver_ready = false;
    }
}

fn parse(value: &str) -> Option<Link> {
    let url = Url::parse(value).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some_and(|query| !query.is_empty())
        || url.fragment().is_some_and(|fragment| !fragment.is_empty())
    {
        return None;
    }
    match (url.scheme(), url.host_str()) {
        ("https", Some("openbot.run")) => {
            if let Some(id) = url.path().strip_prefix("/agents/") {
                template_link(id)
            } else {
                marketplace_link(url.path().strip_prefix("/marketplace/")?)
            }
        }
        ("openbot", Some("agents")) => template_link(url.path().strip_prefix('/')?),
        ("openbot", Some("marketplace")) => marketplace_link(url.path().strip_prefix('/')?),
        _ => None,
    }
}

fn template_link(id: &str) -> Option<Link> {
    crate::agent_templates::valid_id(id).then(|| Link {
        destination: Destination::Template,
        id: id.to_owned(),
    })
}

fn marketplace_link(path: &str) -> Option<Link> {
    let (category, id) = path.split_once('/')?;
    let (kind, maximum) = match category {
        "agents" => (ListingKind::Agent, 128),
        "skills" => (ListingKind::Skill, 64),
        _ => return None,
    };
    let is_id_char = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    let valid = id.len() <= maximum
        && id.as_bytes().first().copied().is_some_and(is_id_char)
        && id.bytes().all(|c| is_id_char(c) || c == b'-');
    valid.then(|| Link {
        destination: Destination::Listing(kind),
        id: id.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE_ID: &str = "Abcdefghijklmnopq-1234";
    const TEMPLATE: &str = "openbot://agents/Abcdefghijklmnopq-1234";
    const AGENT: &str = "openbot://marketplace/agents/example-agent";
    const SKILL: &str = "https://openbot.run/marketplace/skills/example-skill";

    #[test]
    fn builds_the_original_listing_and_template_payloads() {
        for (url, target, expected) in [
            (TEMPLATE, Target::Template, json!(TEMPLATE_ID)),
            (
                "https://openbot.run/agents/Abcdefghijklmnopq-1234",
                Target::Template,
                json!(TEMPLATE_ID),
            ),
            (
                AGENT,
                Target::Marketplace,
                json!({ "kind": "agent", "id": "example-agent" }),
            ),
            (
                "https://openbot.run:443/marketplace/agents/example-agent",
                Target::Marketplace,
                json!({ "kind": "agent", "id": "example-agent" }),
            ),
            (
                SKILL,
                Target::Marketplace,
                json!({ "kind": "skill", "id": "example-skill" }),
            ),
            (
                "openbot://marketplace/skills/example-skill",
                Target::Marketplace,
                json!({ "kind": "skill", "id": "example-skill" }),
            ),
        ] {
            let parsed = parse(url).unwrap();
            assert_eq!(parsed.target(), target, "{url}");
            assert_eq!(parsed.payload(), expected, "{url}");
        }
    }

    #[test]
    fn rejects_lookalikes_wrong_routes_and_unsafe_url_parts() {
        for url in [
            "https://other.invalid/marketplace/agents/example",
            "https://openbot.run.invalid/marketplace/skills/example",
            "https://other:secret@openbot.run/marketplace/agents/example",
            "https://openbot.run:444/marketplace/agents/example",
            "http://openbot.run/marketplace/skills/example",
            "http://127.0.0.1/marketplace/skills/example",
            "https://openbot.run/app?marketplaceAgent=example",
            "https://openbot.run/marketplace/plugins/example",
            "https://openbot.run/marketplace/skills/-example",
            "openbot://marketplace/agents/Example",
            "openbot://marketplace/skills/a_b",
            "openbot://marketplace/skills/a%2Fb",
            "openbot://marketplace/skills/example/",
            "openbot://marketplace/skills/example?version=one",
            "openbot://marketplace/skills/example#details",
            "openbot://marketplace:42/agents/example",
            "openbot://marketplace/agents/",
            "openbot://marketplace/agents",
            "openbot://agents/short",
            "openbot://agents/Abcdefghijklmnopq-1234/extra",
            "openbot://agents/Abcdefghijklmnopq-1234?preview=true",
            "openbot://plugins/example",
        ] {
            assert!(parse(url).is_none(), "{url}");
        }
        for (path, limit) in [("agents", 128), ("skills", 64)] {
            let link = |len| format!("openbot://marketplace/{path}/{}", "a".repeat(len));
            assert!(parse(&link(limit)).is_some());
            assert!(parse(&link(limit + 1)).is_none());
        }
    }

    #[test]
    fn cold_start_selects_the_first_valid_argument_and_only_matching_reads_drain_it() {
        assert_eq!(
            Target::from_channel("marketplace:take-pending-listing"),
            Some(Target::Marketplace)
        );
        assert_eq!(
            Target::from_channel("agent-templates:take-pending-link"),
            Some(Target::Template)
        );
        assert_eq!(Target::from_channel("marketplace:open-listing"), None);
        let links = Links::default();
        assert!(links.receive(
            ["openrust.exe", "--flag", "file.txt", SKILL, TEMPLATE],
            |_| { panic!("The renderer has not subscribed yet") }
        ));
        assert_eq!(links.take(Target::Template), Value::Null);
        assert_eq!(
            links.take(Target::Marketplace),
            json!({ "kind": "skill", "id": "example-skill" })
        );
        assert_eq!(links.take(Target::Marketplace), Value::Null);
    }

    #[test]
    fn second_launch_emits_once_and_reload_retains_the_latest_pending_link() {
        let links = Links::default();
        assert_eq!(links.take(Target::Template), Value::Null);
        assert!(links.receive([AGENT], |link| {
            assert_eq!(link.event(), json!({
                "channel": "marketplace:open-listing", "value": { "kind": "agent", "id": "example-agent" }
            }));
            true
        }));
        assert_eq!(links.take(Target::Marketplace), Value::Null);

        assert!(links.receive([TEMPLATE], |link| {
            assert_eq!(
                link.event(),
                json!({
                    "channel": "agent-templates:open-link", "value": TEMPLATE_ID
                })
            );
            false
        }));
        assert_eq!(links.take(Target::Marketplace), Value::Null);
        assert_eq!(links.take(Target::Template), TEMPLATE_ID);

        links.page_loading();
        assert!(links.receive([TEMPLATE], |_| panic!("The renderer is loading")));
        assert!(links.receive([AGENT], |_| panic!("The renderer is loading")));
        assert!(
            !links.receive(["invalid", "openbot://plugins/example"], |_| panic!(
                "Invalid link"
            ))
        );
        assert_eq!(links.take(Target::Template), Value::Null);
        assert_eq!(
            links.take(Target::Marketplace),
            json!({ "kind": "agent", "id": "example-agent" })
        );
    }
}
