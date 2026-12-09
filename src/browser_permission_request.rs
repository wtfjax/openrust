use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(super) const EXPIRED: &str = "This browser permission request is no longer active.";
pub(super) const TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub(crate) struct Answer {
    pub tab_id: String,
    pub request_id: String,
    pub allow: bool,
}

impl Answer {
    pub(crate) fn parse(value: &Value) -> Result<Self, String> {
        const INVALID: &str = "Invalid browser permission answer.";
        let fields = value.as_object().ok_or(INVALID)?;
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "tabId" | "requestId" | "allow" | "always" | "location"
            )
        }) {
            return Err(INVALID.into());
        }
        let id = |key: &str| {
            value[key]
                .as_str()
                .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 128)
                .map(str::to_owned)
                .ok_or(INVALID)
        };
        let allow = value["allow"].as_bool().ok_or(INVALID)?;
        let always = match value.get("always").map(Value::as_bool) {
            None | Some(Some(false)) => false,
            Some(Some(true)) if allow => true,
            _ => return Err(INVALID.into()),
        };
        if always || value.get("location").is_some() {
            return Err(
                "The local browser only accepts a decision for the current location request."
                    .into(),
            );
        }
        Ok(Self {
            tab_id: id("tabId")?,
            request_id: id("requestId")?,
            allow,
        })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Scope<S> {
    pub origin: String,
    pub document: u64,
    pub session: S,
    pub window: isize,
    pub view: usize,
}

type Complete = Box<dyn FnOnce(bool) -> Result<(), String>>;

pub(crate) struct Pending<S> {
    id: String,
    scope: Scope<S>,
    deadline: Instant,
    complete: Option<Complete>,
}

impl<S: Eq> Pending<S> {
    pub(super) fn new(
        id: String,
        scope: Scope<S>,
        deadline: Instant,
        complete: impl FnOnce(bool) -> Result<(), String> + 'static,
    ) -> Self {
        Self {
            id,
            scope,
            deadline,
            complete: Some(Box::new(complete)),
        }
    }

    pub(crate) fn public(&self) -> Value {
        json!({"id": self.id, "origin": self.scope.origin, "permission": "geolocation"})
    }

    pub(super) fn take_matching(slot: &mut Option<Self>, id: &str) -> Option<Self> {
        if slot.as_ref().is_some_and(|pending| pending.id == id) {
            slot.take()
        } else {
            None
        }
    }

    pub(super) fn answer(
        mut self,
        scope: Option<Scope<S>>,
        now: Instant,
        allow: bool,
    ) -> Result<(), String> {
        if now >= self.deadline || scope.as_ref() != Some(&self.scope) {
            return Err(EXPIRED.into());
        }
        self.complete.take().expect("pending permission callback")(allow)
    }
}

impl<S> Drop for Pending<S> {
    fn drop(&mut self) {
        if let Some(complete) = self.complete.take() {
            let _ = complete(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    fn scope(origin: &str, document: u64, session: &'static str) -> Scope<&'static str> {
        Scope {
            origin: origin.into(),
            document,
            session,
            window: 1,
            view: 2,
        }
    }

    fn fitting_scope() -> Scope<&'static str> {
        scope("https://example.test", 1, "profile-a")
    }

    fn request(
        id: &str,
        deadline: Instant,
        decisions: &Rc<RefCell<Vec<bool>>>,
    ) -> Pending<&'static str> {
        let decisions = decisions.clone();
        Pending::new(id.into(), fitting_scope(), deadline, move |decision| {
            decisions.borrow_mut().push(decision);
            Ok(())
        })
    }

    #[test]
    fn explicit_responses_settle_only_the_requested_tab_once() {
        let now = Instant::now();
        let decisions = Rc::new(RefCell::new(Vec::new()));
        let mut first = Some(request("first", now + TIMEOUT, &decisions));
        let mut second = Some(request("second", now + TIMEOUT, &decisions));
        assert!(Pending::take_matching(&mut first, "second").is_none());
        assert!(Pending::take_matching(&mut second, "first").is_none());
        assert!(decisions.borrow().is_empty());
        Pending::take_matching(&mut first, "first")
            .unwrap()
            .answer(Some(fitting_scope()), now, true)
            .unwrap();
        assert!(Pending::take_matching(&mut first, "first").is_none());
        Pending::take_matching(&mut second, "second")
            .unwrap()
            .answer(Some(fitting_scope()), now, false)
            .unwrap();
        assert_eq!(*decisions.borrow(), [true, false]);
    }

    #[test]
    fn revokes_expired_background_and_changed_contexts() {
        let now = Instant::now();
        let decisions = Rc::new(RefCell::new(Vec::new()));
        for observed in [
            None,
            Some(scope("https://changed.test", 1, "profile-a")),
            Some(scope("https://example.test", 2, "profile-a")),
            Some(scope("https://example.test", 1, "profile-b")),
            Some(Scope {
                window: 3,
                ..fitting_scope()
            }),
            Some(Scope {
                view: 4,
                ..fitting_scope()
            }),
        ] {
            assert_eq!(
                request("pending", now + TIMEOUT, &decisions).answer(observed, now, true),
                Err(EXPIRED.into())
            );
        }
        assert_eq!(
            request("pending", now, &decisions).answer(Some(fitting_scope()), now, true),
            Err(EXPIRED.into())
        );
        assert_eq!(*decisions.borrow(), [false; 7]);
    }

    #[test]
    fn closing_a_pending_request_denies_it_and_an_old_timeout_keeps_its_replacement() {
        let deadline = Instant::now() + TIMEOUT;
        let decisions = Rc::new(RefCell::new(Vec::new()));
        let mut closed = Some(request("old", deadline, &decisions));
        drop(closed.take());
        assert!(Pending::take_matching(&mut closed, "old").is_none());
        let mut reopened = Some(request("new", deadline, &decisions));
        assert!(Pending::take_matching(&mut reopened, "old").is_none());
        assert_eq!(
            reopened.as_ref().unwrap().public(),
            json!({"id": "new", "origin": "https://example.test", "permission": "geolocation"})
        );
        drop(reopened.take());
        assert_eq!(*decisions.borrow(), [false, false]);
    }

    #[test]
    fn parser_rejects_ambiguous_answers_and_unsupported_location_modes() {
        let answer =
            Answer::parse(&json!({"tabId": "t", "requestId": "r", "allow": true})).unwrap();
        assert_eq!(answer.tab_id, "t");
        assert_eq!(answer.request_id, "r");
        assert!(answer.allow);
        for invalid in [
            json!({"tabId": "t", "requestId": "r"}),
            json!({"tabId": "", "requestId": "r", "allow": false}),
            json!({"tabId": "t", "requestId": "a".repeat(129), "allow": false}),
            json!({"tabId": "t", "requestId": "r", "allow": "yes"}),
            json!({"tabId": "t", "requestId": "r", "allow": true, "always": true}),
            json!({"tabId": "t", "requestId": "r", "allow": true, "always": null}),
            json!({"tabId": "t", "requestId": "r", "allow": true,
                "location": {"latitude": 0, "longitude": 0, "accuracyMeters": null}}),
            json!({"tabId": "t", "requestId": "r", "allow": false, "origin": "https://example.test"}),
        ] {
            assert!(Answer::parse(&invalid).is_err());
        }
        assert!(
            !Answer::parse(
                &json!({"tabId": "t", "requestId": "r", "allow": false, "always": false})
            )
            .unwrap()
            .allow
        );
    }
}
