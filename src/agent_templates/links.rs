//! Pending and live agent template links for the main renderer.

use std::sync::Mutex;
use url::Url;

pub(crate) const TAKE: &str = "agent-templates:take-pending-link";
// coverage-partial: agent-templates:open-link — entrega links recebidos pelo app; falta associação do protocolo no instalador.
pub(crate) const OPEN: &str = "agent-templates:open-link";

#[derive(Default)]
pub(crate) struct Links(Mutex<State>);

#[derive(Default)]
struct State {
    ready: bool,
    pending: Option<String>,
}

impl Links {
    pub(crate) fn receive<'a>(
        &self,
        urls: impl IntoIterator<Item = &'a str>,
        deliver: impl FnOnce(&str) -> bool,
    ) -> bool {
        let Some(id) = urls.into_iter().find_map(parse) else {
            return false;
        };
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.pending = if state.ready && deliver(&id) {
            None
        } else {
            Some(id)
        };
        true
    }

    pub(crate) fn take(&self) -> Option<String> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.ready = true;
        state.pending.take()
    }

    pub(crate) fn page_loading(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).ready = false;
    }
}

fn parse(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some_and(|query| !query.is_empty())
        || url.fragment().is_some_and(|fragment| !fragment.is_empty())
    {
        return None;
    }
    let id = match (url.scheme(), url.host_str()) {
        ("https", Some("openbot.run")) => url.path().strip_prefix("/agents/")?,
        ("openbot", Some("agents")) => url.path().strip_prefix('/')?,
        _ => return None,
    };
    super::valid_id(id).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "Abcdefghijklmnopq-1234";
    const SECOND: &str = "Abcdefghijklmnopq_2345";

    fn custom_url(id: &str) -> String {
        format!("openbot://agents/{id}")
    }

    #[test]
    fn accepts_only_the_template_link_origins_and_exact_identifier() {
        for url in [
            custom_url(FIRST),
            format!("https://openbot.run/agents/{FIRST}"),
            format!("https://openbot.run:443/agents/{FIRST}"),
        ] {
            assert_eq!(parse(&url).as_deref(), Some(FIRST));
        }
        for url in [
            format!("https://openbot.run.invalid/agents/{FIRST}"),
            format!("https://other@openbot.run/agents/{FIRST}"),
            format!("https://openbot.run:444/agents/{FIRST}"),
            format!("http://openbot.run/agents/{FIRST}"),
            format!("openbot://plugins/{FIRST}"),
            format!("openbot://agents/{FIRST}/more"),
            format!("openbot://agents/{FIRST}?origin=test"),
            format!("openbot://agents/{FIRST}#extra"),
            custom_url("short"),
        ] {
            assert_eq!(parse(&url), None, "{url}");
        }
    }

    #[test]
    fn startup_and_reload_use_a_single_pending_slot_after_delivery_failure() {
        let links = Links::default();
        let first = custom_url(FIRST);
        let second = custom_url(SECOND);
        assert!(links.receive(["--flag", &first], |_| panic!("renderer loading")));
        assert!(links.receive([second.as_str()], |_| panic!("renderer loading")));
        assert_eq!(links.take().as_deref(), Some(SECOND));
        assert_eq!(links.take(), None);

        assert!(links.receive([first.as_str()], |id| {
            assert_eq!(id, FIRST);
            true
        }));
        assert_eq!(links.take(), None);
        assert!(links.receive([second.as_str()], |_| false));
        assert_eq!(links.take().as_deref(), Some(SECOND));
        links.page_loading();
        assert!(links.receive([first.as_str()], |_| panic!("renderer reloading")));
        assert!(!links.receive(["openbot://unrelated"], |_| panic!("different link")));
        assert_eq!(links.take().as_deref(), Some(FIRST));
        assert_eq!(links.take(), None);
    }
}
