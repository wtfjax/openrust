use super::{Session, apply, reader};
use crate::store::Store;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

struct Fixture {
    store: Store,
    session: Session,
    source: PathBuf,
    data: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("hermes");
        let data = temp.path().join("openrust");
        fs::create_dir(&data).unwrap();
        let store = Store::open(&data.join("fixture.db")).unwrap();
        Self {
            store,
            session: Session::default(),
            source,
            data,
            _temp: temp,
        }
    }

    fn put(&self, path: &str, content: &str) {
        let path = self.source.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn context(&self) -> reader::Context {
        reader::Context {
            links: reader::stored_links(&self.store, &self.data.join(".openrust")).unwrap(),
            agent_names: self
                .store
                .agents()
                .into_iter()
                .map(|agent| (agent.id, agent.name))
                .collect(),
            timezone: "UTC".into(),
            ..Default::default()
        }
    }

    fn choose(&self) -> Value {
        let context = self.context();
        self.session
            .handle(
                "agent-import:choose-hermes",
                &Value::Null,
                || None,
                |_| Some(self.source.clone()),
                |root| reader::preview(root, &context),
                |_, _| panic!("The fixture picker attempted to apply an import"),
            )
            .unwrap()
            .unwrap()
    }

    fn request(&self, scope: &str, input: &Value) -> Result<Value, String> {
        self.session
            .handle(
                "agent-import:apply-hermes",
                &json!({ "serverId": scope, "payload": input }),
                || panic!("Apply used automatic discovery"),
                |_| panic!("Apply opened the picker"),
                |_| panic!("Apply replaced the staged preview"),
                |staged, input| {
                    let (receipt, _) = apply::run(&self.store, &self.data, staged, input)?;
                    let agents = receipt
                        .agents
                        .iter()
                        .map(|id| {
                            let stored = self.store.agent(id).unwrap();
                            json!({ "id": id, "name": stored.name })
                        })
                        .collect();
                    Ok(receipt.wire(agents))
                },
            )
            .unwrap()
    }

    fn defaults(&self) {
        self.put("SOUL.md", "A custom Hermes persona.");
        self.put(
            "memories/MEMORY.md",
            "Remember the fixture.\n§\nRemember the fixture.",
        );
        self.put("cron/jobs.json", &json!({"jobs": [
            {"name": "Review", "prompt": "Read the fixture.", "schedule": {"kind": "interval", "minutes": 60}},
            {"name": "Script", "script": "not-run.sh", "no_agent": true}
        ]}).to_string());
    }

    fn package(&self, path: &str, name: &str) {
        self.put(
            &format!("skills/{path}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: Fixture\n---\nExample skill."),
        );
    }
}

fn selected(token: &Value, items: &[&str]) -> Value {
    json!({ "token": token, "profiles": [{ "key": "default", "allow": items }] })
}

#[test]
fn hermes_apply_persists_read_only_snapshots_and_replays_after_reopening() {
    let fixture = Fixture::new();
    fixture.defaults();
    let persona = "Long persona. ".repeat(220);
    fixture.put("SOUL.md", persona.trim_end());
    fixture.put(".env", "EXAMPLE_KEY=fixture-secret");
    fixture.put("state.db", "fixture-history");
    fixture.put(
        "config.yaml",
        "mcp_servers:\n  sample: {command: never-run}\n",
    );
    fixture.package("notes", "notes");
    fixture.package("scripted", "scripted");
    fixture.put("skills/scripted/scripts/fixture.sh", "fixture-script");
    let preview = fixture.choose();
    let input = selected(&preview["token"], &["skill:scripted", "mcp:sample"]);
    assert!(fixture.request("remote", &input).is_err());
    let result = fixture.request("local", &input).unwrap();
    let reversed = selected(&preview["token"], &["mcp:sample", "skill:scripted"]);
    assert_eq!(result, fixture.request("local", &reversed).unwrap());
    assert!(
        fixture
            .request("local", &selected(&preview["token"], &[]))
            .is_err()
    );
    let id = result["agents"][0]["id"].as_str().unwrap();
    let agent = fixture.store.agent(id).unwrap();
    let workspace = Path::new(&agent.workspace);
    assert!(agent.instructions.ends_with("imported/hermes/SOUL.md."));
    assert_eq!(
        fs::read_to_string(workspace.join("imported/hermes/SOUL.md")).unwrap(),
        persona.trim_end()
    );
    assert!(
        workspace
            .join("imported/hermes/skills/notes/SKILL.md")
            .is_file()
    );
    assert!(
        workspace
            .join("imported/hermes/skills/scripted/scripts/fixture.sh")
            .is_file()
    );
    assert!(!workspace.join(".agents").exists());
    assert!(!workspace.join("imported/hermes/.env").exists());
    assert!(!workspace.join("imported/hermes/state.db").exists());
    assert!(fixture.store.setting("mcp-servers").is_none());
    let routines = crate::routines::list(&fixture.store, id);
    assert_eq!(routines.len(), 1);
    assert!(!routines[0].active);
    assert!(routines[0].check_script.is_none());
    assert_eq!(
        crate::memories::list(&fixture.store.db(), id)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(fixture.choose()["profiles"][0]["agent"]["id"], id);

    let reopened = Store::open(&fixture.data.join("fixture.db")).unwrap();
    let (receipt, fresh) = apply::run(
        &reopened,
        &fixture.data,
        None,
        &apply::Input::parse(&input).unwrap(),
    )
    .unwrap();
    assert_eq!(receipt.agents, vec![id]);
    assert!(!fresh);
    assert_eq!(reopened.agents().len(), 1);
}

#[test]
fn hermes_apply_rolls_back_folders_and_linked_writes_after_receipt_failure() {
    let fixture = Fixture::new();
    fixture.defaults();
    fixture.put("profiles/linked/SOUL.md", "Update the linked persona.");
    fixture.put(
        "profiles/linked/memories/MEMORY.md",
        "Keep the linked fixture.",
    );
    let workspace = fixture.data.join("Agents").join("existing");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("untouched.txt"), "original workspace").unwrap();
    fixture
        .store
        .insert_agent(&crate::store::Agent {
            id: "linked-agent".into(),
            name: "Existing".into(),
            instructions: "Previous persona".into(),
            provider: "claude".into(),
            workspace: workspace.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .unwrap();
    let start = fixture.choose();
    let created = fixture
        .request(
            "local",
            &json!({
                "token": start["token"], "profiles": [{ "key": "linked", "allow": [] }]
            }),
        )
        .unwrap();
    let linked = created["agents"][0]["id"].as_str().unwrap();
    let linked_workspace = PathBuf::from(fixture.store.agent(linked).unwrap().workspace);
    fs::write(linked_workspace.join("keep.txt"), "linked workspace data").unwrap();
    fixture.put("profiles/linked/SOUL.md", "The new linked persona.");
    fixture.put(
        "profiles/linked/memories/MEMORY.md",
        "Second linked memory.",
    );
    let preview = fixture.choose();
    let input = json!({
        "token": preview["token"], "profiles": [
            { "key": "default", "allow": [] }, { "key": "linked", "allow": [] }
        ]
    });
    fixture
        .store
        .db()
        .execute_batch(
            "CREATE TRIGGER fail_hermes_receipt BEFORE UPDATE OF receipt ON agent_imports
         BEGIN SELECT RAISE(ABORT, 'fixture receipt failure'); END;",
        )
        .unwrap();
    assert!(
        fixture
            .request("local", &input)
            .unwrap_err()
            .contains("fixture receipt failure")
    );
    assert_eq!(fixture.store.agents().len(), 2);
    assert_eq!(
        fixture.store.agent(linked).unwrap().instructions,
        "Update the linked persona."
    );
    assert_eq!(
        crate::memories::list(&fixture.store.db(), linked)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        fs::read_dir(fixture.data.join("Agents")).unwrap().count(),
        2
    );
    assert_eq!(
        fs::read_to_string(workspace.join("untouched.txt")).unwrap(),
        "original workspace"
    );
    assert_eq!(
        fixture.store.agent("linked-agent").unwrap().instructions,
        "Previous persona"
    );
    fixture
        .store
        .db()
        .execute_batch("DROP TRIGGER fail_hermes_receipt;")
        .unwrap();
    let result = fixture.request("local", &input).unwrap();
    assert_eq!(result, fixture.request("local", &input).unwrap());
    assert_eq!(fixture.store.agents().len(), 3);
    assert_eq!(
        fixture.store.agent(linked).unwrap().instructions,
        "The new linked persona."
    );
    assert_eq!(
        crate::memories::list(&fixture.store.db(), linked)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        fs::read_to_string(linked_workspace.join("keep.txt")).unwrap(),
        "linked workspace data"
    );
}

#[test]
fn hermes_apply_rejects_changed_skill_and_respects_the_new_approval_boundary() {
    let fixture = Fixture::new();
    fixture.defaults();
    fixture.package("notes", "notes");
    let preview = fixture.choose();
    let input = selected(&preview["token"], &[]);
    for invalid in [
        json!({ "token": preview["token"], "profiles": [{ "key": "../default", "allow": [] }] }),
        selected(&preview["token"], &["skill:notes", "skill:notes"]),
        json!({ "token": preview["token"], "profiles": [{ "key": "missing", "allow": [] }] }),
    ] {
        assert!(fixture.request("local", &invalid).is_err());
    }
    fixture.put("skills/notes/scripts/injected.sh", "fixture replacement");
    assert!(
        fixture
            .request("local", &input)
            .unwrap_err()
            .contains("changed after preview")
    );
    assert!(fixture.store.agents().is_empty());
    assert_eq!(
        fs::read_dir(fixture.data.join("Agents")).unwrap().count(),
        0
    );
    let newer = fixture.choose();
    assert!(fixture.request("local", &input).is_err());
    let result = fixture
        .request("local", &selected(&newer["token"], &[]))
        .unwrap();
    let id = result["agents"][0]["id"].as_str().unwrap();
    let agent = fixture.store.agent(id).unwrap();
    assert!(
        !Path::new(&agent.workspace)
            .join("imported/hermes/skills")
            .exists()
    );
}
