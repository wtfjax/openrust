//! Delivery and click handling without platform APIs.

use std::sync::Arc;

const PREVIEW_LIMIT: usize = 200;

pub(crate) type Click = Box<dyn FnOnce() + Send>;
type Activation = Arc<dyn Fn(Target) + Send + Sync>;
type RedactPreview = Arc<dyn Fn(&str) -> String + Send + Sync>;

pub(crate) trait Transport: Send + Sync {
    fn available(&self) -> bool;
    fn show(&self, title: &str, body: &str, click: Option<Click>) -> Result<(), String>;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Conversation {
        agent_id: String,
        thread_id: Option<String>,
        channel_id: Option<String>,
    },
    Workflow {
        workflow_id: String,
    },
}

pub(crate) struct Notice<'a> {
    pub target: Target,
    pub title: &'a str,
    pub fallback: &'a str,
    pub preview: Option<&'a str>,
}

pub(crate) struct LocalNotifications {
    transport: Arc<dyn Transport>,
    activate: Activation,
    focused: Arc<dyn Fn() -> bool + Send + Sync>,
    redact_preview: Option<RedactPreview>,
}

impl LocalNotifications {
    pub fn new(
        transport: Arc<dyn Transport>,
        activate: Activation,
        focused: Arc<dyn Fn() -> bool + Send + Sync>,
        redact_preview: Option<RedactPreview>,
    ) -> Self {
        Self {
            transport,
            activate,
            focused,
            redact_preview,
        }
    }

    pub fn available(&self) -> bool {
        self.transport.available()
    }

    pub fn previews_available(&self) -> bool {
        self.redact_preview.is_some()
    }

    pub fn test(&self, title: &str, body: &str) -> Result<(), String> {
        self.transport.show(title, body, None)
    }

    pub fn present(
        &self,
        enabled: bool,
        preview_enabled: bool,
        notice: Notice<'_>,
    ) -> Result<bool, String> {
        if !enabled || matches!(&notice.target, Target::Conversation { .. }) && (self.focused)() {
            return Ok(false);
        }
        let preview = if preview_enabled {
            self.redact_preview
                .as_ref()
                .zip(notice.preview)
                .map(|(redact, text)| redact(text))
        } else {
            None
        };
        let body = preview_text(preview.as_deref(), notice.fallback);
        let activate = self.activate.clone();
        let target = notice.target;
        self.transport.show(
            notice.title,
            &body,
            Some(Box::new(move || activate(target))),
        )?;
        Ok(true)
    }
}

fn preview_text(preview: Option<&str>, fallback: &str) -> String {
    let Some(body) = preview.map(crate::js::trim).filter(|body| !body.is_empty()) else {
        return fallback.into();
    };
    if crate::js::len(body) <= PREVIEW_LIMIT {
        return body.into();
    }
    format!("{}…", crate::js::slice(body, PREVIEW_LIMIT - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Delivery {
        title: String,
        body: String,
        click: Option<Click>,
    }

    #[derive(Default)]
    struct Simulated {
        deliveries: Mutex<Vec<Delivery>>,
    }

    impl Simulated {
        fn take(&self) -> Vec<Delivery> {
            std::mem::take(&mut *self.deliveries.lock().unwrap())
        }
    }

    impl Transport for Simulated {
        fn available(&self) -> bool {
            true
        }

        fn show(&self, title: &str, body: &str, click: Option<Click>) -> Result<(), String> {
            self.deliveries.lock().unwrap().push(Delivery {
                title: title.into(),
                body: body.into(),
                click,
            });
            Ok(())
        }
    }

    type Routed = Arc<Mutex<Vec<Target>>>;

    fn fixture(
        focused: bool,
        redact: Option<RedactPreview>,
    ) -> (LocalNotifications, Arc<Simulated>, Routed) {
        let events: Routed = Arc::default();
        let observed = events.clone();
        let transport = Arc::new(Simulated::default());
        let service = LocalNotifications::new(
            transport.clone(),
            Arc::new(move |target| observed.lock().unwrap().push(target)),
            Arc::new(move || focused),
            redact,
        );
        (service, transport, events)
    }

    fn workflow(preview: Option<&str>) -> Notice<'_> {
        Notice {
            target: Target::Workflow {
                workflow_id: "test-workflow".into(),
            },
            title: "Fixture Workflow",
            fallback: "A workflow has a new result.",
            preview,
        }
    }

    fn conversation(channel_id: Option<&str>) -> Notice<'static> {
        Notice {
            target: Target::Conversation {
                agent_id: "fixture-agent".into(),
                thread_id: channel_id.is_none().then(|| "fixture-thread".into()),
                channel_id: channel_id.map(str::to_owned),
            },
            title: "Fixture Agent",
            fallback: "Finished working.",
            preview: Some("Fixture reply"),
        }
    }

    #[test]
    fn desktop_notification_test_has_no_navigation_action() {
        let (service, transport, events) = fixture(true, None);
        assert!(service.available());
        assert!(!service.previews_available());
        assert!(
            !service
                .present(false, true, workflow(Some("Ignored")))
                .unwrap()
        );
        service.test("OpenRust", "Fixture notification").unwrap();
        let delivery = transport.take().pop().unwrap();
        assert_eq!(delivery.title, "OpenRust");
        assert_eq!(delivery.body, "Fixture notification");
        assert!(delivery.click.is_none());
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn desktop_notification_click_routes_the_conversation_channel_or_workflow() {
        let never_redact: RedactPreview = Arc::new(|_| panic!("preview disabled"));
        let (service, transport, events) = fixture(false, Some(never_redact));
        assert!(service.present(true, false, conversation(None)).unwrap());
        assert!(
            service
                .present(true, false, conversation(Some("fixture-channel")))
                .unwrap()
        );
        assert!(
            service
                .present(true, false, workflow(Some("Hidden preview")))
                .unwrap()
        );
        assert!(events.lock().unwrap().is_empty());
        let deliveries = transport.take();
        assert_eq!(deliveries.len(), 3);
        assert_eq!(deliveries[0].body, "Finished working.");
        assert_eq!(deliveries[2].body, "A workflow has a new result.");
        for delivery in deliveries {
            delivery.click.unwrap()();
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                conversation(None).target,
                conversation(Some("fixture-channel")).target,
                workflow(None).target,
            ]
        );
    }

    #[test]
    fn desktop_notification_previews_are_filtered_and_chat_respects_focus() {
        let redact: RedactPreview = Arc::new(|text| text.replace("private fixture", "[redacted]"));
        let (service, transport, events) = fixture(true, Some(redact));
        assert!(service.previews_available());
        assert!(!service.present(true, true, conversation(None)).unwrap());
        let long_preview = format!("private fixture {}", "é".repeat(250));
        assert!(
            service
                .present(true, true, workflow(Some(&long_preview)))
                .unwrap()
        );
        let delivery = transport.take().pop().unwrap();
        assert_eq!(crate::js::len(&delivery.body), PREVIEW_LIMIT);
        assert!(delivery.body.starts_with("[redacted]"));
        assert!(delivery.body.ends_with('…'));
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn desktop_notification_without_a_redactor_uses_the_safe_fallback() {
        let (service, transport, _) = fixture(false, None);
        assert!(
            service
                .present(true, true, workflow(Some("Unfiltered fixture")))
                .unwrap()
        );
        let delivery = transport.take().pop().unwrap();
        assert_eq!(delivery.body, "A workflow has a new result.");
    }
}
