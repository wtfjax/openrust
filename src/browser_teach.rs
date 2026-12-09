//! Records local manual interactions in an isolated WebView2 document. There is no replay path.

#[path = "browser_teach_steps.rs"]
mod steps;

use super::{Tab, after_callback, can_pick_elements, element_notes, emit, find};
use serde_json::{Value, json};
use std::{rc::Rc, time::Instant};
use steps::Lesson;
use url::Url;

const OBSERVER: &str = include_str!("../ui/browser-teach-observer.js");

#[derive(Default)]
pub(super) struct State {
    lesson: Option<Lesson>,
    observer: Option<Observer>,
}

struct Observer {
    name: String,
    document: u64,
    frame: Option<String>,
    context: Option<String>,
}

impl State {
    pub(super) fn active(&self) -> bool {
        self.lesson.is_some()
    }
}

pub(super) fn parse_stop(value: &Value) -> Result<(String, bool), String> {
    let tab = super::required(&value["tabId"], "tabId", 128)?;
    let save = value["save"]
        .as_bool()
        .ok_or("Invalid browser teach request.")?;
    Ok((tab.to_owned(), save))
}

pub(super) fn start(tab: &Rc<Tab>) -> Result<(), String> {
    if tab.agent.is_none() || !can_pick_elements(tab) {
        return Err(
            "Browser teaching requires the active browser panel and an agent-owned tab.".into(),
        );
    }
    if tab.teach.borrow().active() {
        return Ok(());
    }
    if !element_notes::context_available(tab) {
        return Err("The browser teach observer is unavailable.".into());
    }
    element_notes::stop(tab);
    invalidate(tab);
    tab.teach.borrow_mut().lesson = Some(Lesson::new(Instant::now()));
    document_loaded(tab);
    emit(&tab.ob);
    Ok(())
}

pub(super) fn finish(tab: &Rc<Tab>, save: bool) -> Value {
    let lesson = tab.teach.borrow_mut().lesson.take();
    let Some(lesson) = lesson else {
        return json!([]);
    };
    invalidate(tab);
    emit(&tab.ob);
    lesson.finish(save)
}

pub(super) fn discard(tab: &Rc<Tab>) {
    if tab.teach.borrow().active() {
        finish(tab, false);
    }
}

pub(super) fn invalidate(tab: &Rc<Tab>) {
    let observer = tab.teach.borrow_mut().observer.take();
    if let Some(context) = observer.and_then(|observer| observer.context) {
        stop_observer(tab, &context);
    }
}

fn stop_observer(tab: &Rc<Tab>, context: &str) {
    let _ = evaluate(
        tab,
        context,
        "globalThis.__openrustTeach?.stop()",
        false,
        |_, _| {},
    );
}

pub(super) fn document_loaded(tab: &Rc<Tab>) {
    if !tab.teach.borrow().active() || !can_pick_elements(tab) {
        return;
    }
    let quiet = {
        let page = tab.page.borrow();
        page.current.is_none() && page.loading.is_empty()
    };
    if !quiet {
        return;
    }
    let url = tab.url();
    if let Some(lesson) = &mut tab.teach.borrow_mut().lesson {
        lesson.page(&url, Instant::now());
    }
    if tab.teach.borrow().observer.is_some() {
        return;
    }
    let id = tab.id.clone();
    after_callback(&tab.app, move || {
        if let Ok(tab) = find(&id) {
            arm(&tab);
        }
    });
}

fn arm(tab: &Rc<Tab>) {
    if !can_pick_elements(tab) {
        return;
    }
    let document = {
        let page = tab.page.borrow();
        if page.current.is_some() || !page.loading.is_empty() {
            return;
        }
        page.generation
    };
    let name = format!("openrust-teach-{}", uuid::Uuid::new_v4());
    {
        let mut state = tab.teach.borrow_mut();
        if state.observer.is_some()
            || state
                .lesson
                .as_ref()
                .is_none_or(|lesson| lesson.remaining(Instant::now()).is_zero())
        {
            return;
        }
        state.observer = Some(Observer {
            name: name.clone(),
            document,
            frame: None,
            context: None,
        });
    }
    let request = name.clone();
    if element_notes::command(tab, "Runtime.enable", json!({}), move |tab, result| {
        if !current(&tab, &request) {
            return;
        }
        if result.is_err() || locate_frame(&tab, request.clone()).is_err() {
            clear_observer(&tab, &request);
        }
    })
    .is_err()
    {
        clear_observer(tab, &name);
    }
}

fn locate_frame(tab: &Rc<Tab>, name: String) -> Result<(), String> {
    element_notes::command(tab, "Page.getFrameTree", json!({}), move |tab, result| {
        if !current(&tab, &name) {
            return;
        }
        let result = result.and_then(|value| {
            let frame = &value["frameTree"]["frame"];
            let frame_id = frame["id"]
                .as_str()
                .ok_or("Browser teach frame is unavailable.")?;
            let observed = frame["url"]
                .as_str()
                .and_then(|url| Url::parse(url).ok())
                .as_ref()
                .and_then(steps::path_key);
            if observed.is_none() || observed != steps::path_key(&tab.url()) {
                return Err("Browser teach page changed.".into());
            }
            if let Some(observer) = tab.teach.borrow_mut().observer.as_mut() {
                observer.frame = Some(frame_id.to_owned());
            }
            let request = name.clone();
            element_notes::command(
                &tab,
                "Page.createIsolatedWorld",
                json!({"frameId": frame_id, "worldName": name}),
                move |tab, result| {
                    if result.is_err() {
                        clear_observer(&tab, &request);
                    }
                },
            )
        });
        if result.is_err() {
            clear_observer(&tab, &name);
        }
    })
}

pub(super) fn context_created(tab: &Rc<Tab>, value: &Value) {
    let (Some(name), Some(frame), Some(context)) = (
        value["name"].as_str(),
        value["auxData"]["frameId"].as_str(),
        value["uniqueId"].as_str(),
    ) else {
        return;
    };
    if value["auxData"]["isDefault"] != false || !current(tab, name) {
        return;
    }
    {
        let mut state = tab.teach.borrow_mut();
        let Some(observer) = state.observer.as_mut() else {
            return;
        };
        if observer.frame.as_deref() != Some(frame) || observer.context.is_some() {
            return;
        }
        observer.context = Some(context.to_owned());
    }
    let id = tab.id.clone();
    let name = name.to_owned();
    let context = context.to_owned();
    after_callback(&tab.app, move || {
        if let Ok(tab) = find(&id)
            && current(&tab, &name)
        {
            install(&tab, name, context);
        }
    });
}

fn install(tab: &Rc<Tab>, name: String, context: String) {
    let milliseconds = tab
        .teach
        .borrow()
        .lesson
        .as_ref()
        .map(|lesson| lesson.remaining(Instant::now()).as_millis())
        .unwrap_or_default();
    if milliseconds == 0 {
        clear_observer(tab, &name);
        return;
    }
    let expression = format!("({OBSERVER})({milliseconds})");
    let request = name.clone();
    let world = context.clone();
    if evaluate(tab, &context, &expression, false, move |tab, result| {
        if !current(&tab, &request) {
            stop_observer(&tab, &world);
        } else if result.ok() == Some(Value::Bool(true)) {
            poll(&tab, request, world);
        } else {
            clear_observer(&tab, &request);
        }
    })
    .is_err()
    {
        clear_observer(tab, &name);
    }
}

fn poll(tab: &Rc<Tab>, name: String, context: String) {
    let request = name.clone();
    let world = context.clone();
    let result = evaluate(
        tab,
        &context,
        "globalThis.__openrustTeach?.next()",
        true,
        move |tab, result| {
            if !current(&tab, &request) {
                return;
            }
            if let Ok(event) = result
                && event.is_object()
            {
                let url = tab.url();
                let now = Instant::now();
                let done = if let Some(lesson) = &mut tab.teach.borrow_mut().lesson {
                    lesson.click(&url, &event, now);
                    lesson.remaining(now).is_zero()
                } else {
                    true
                };
                if done {
                    clear_observer(&tab, &request);
                } else {
                    poll(&tab, request, world);
                }
            } else {
                clear_observer(&tab, &request);
            }
        },
    );
    if result.is_err() {
        clear_observer(tab, &name);
    }
}

fn current(tab: &Tab, name: &str) -> bool {
    can_pick_elements(tab)
        && tab
            .teach
            .borrow()
            .observer
            .as_ref()
            .is_some_and(|observer| {
                observer.name == name && observer.document == tab.page.borrow().generation
            })
}

fn clear_observer(tab: &Rc<Tab>, name: &str) {
    let matches = tab
        .teach
        .borrow()
        .observer
        .as_ref()
        .is_some_and(|observer| observer.name == name);
    if matches {
        invalidate(tab);
    }
}

fn evaluate(
    tab: &Rc<Tab>,
    context: &str,
    expression: &str,
    await_promise: bool,
    complete: impl FnOnce(Rc<Tab>, Result<Value, String>) + Send + 'static,
) -> Result<(), String> {
    element_notes::command(
        tab,
        "Runtime.evaluate",
        json!({
            "uniqueContextId": context,
            "expression": expression,
            "awaitPromise": await_promise,
            "returnByValue": true,
        }),
        move |tab, result| {
            complete(
                tab,
                result.and_then(|result| {
                    if result.get("exceptionDetails").is_some() {
                        Err("Browser teach observer failed.".into())
                    } else {
                        Ok(result["result"]["value"].clone())
                    }
                }),
            );
        },
    )
}
