//! The front role's directory modes (issue #482).
//!
//! Ansible's `file` module enforces the declared mode on an existing
//! directory, so the role creates its work, data and certs directories only
//! when they are absent and guards each `0750` task with a `stat`. An existing
//! directory keeps its mode. The front config keeps `0600`.

use serde_yaml::Value;

use crate::common::read_repo_file;

const FRONT_ROLE: &str = "deploy/playbooks/roles/front/tasks/main.yml";

/// The front role's task list, parsed from its YAML.
fn front_role_tasks() -> Vec<Value> {
    let text = read_repo_file(FRONT_ROLE);
    serde_yaml::from_str(&text).expect("the front role's task file must be YAML")
}

/// The task named `name`, or a panic naming the tasks that are there.
fn task_named<'a>(tasks: &'a [Value], name: &str) -> &'a Value {
    tasks
        .iter()
        .find(|task| task.get("name").and_then(Value::as_str) == Some(name))
        .unwrap_or_else(|| {
            let names: Vec<&str> = tasks
                .iter()
                .filter_map(|task| task.get("name").and_then(Value::as_str))
                .collect();
            panic!("the front role has no task named `{name}` — it has: {names:?}")
        })
}

/// The `file` module payload of a task, whichever spelling the role uses.
fn file_module(task: &Value) -> Option<&Value> {
    task.get("file")
        .or_else(|| task.get("ansible.builtin.file"))
}

/// The `stat` module payload of a task, whichever spelling the role uses.
fn stat_module(task: &Value) -> Option<&Value> {
    task.get("ansible.builtin.stat")
        .or_else(|| task.get("stat"))
}

/// The `mode` field of a module, as the four-digit octal string.
fn mode_of(module: &Value) -> String {
    match module.get("mode").expect("the task must declare a mode") {
        Value::String(s) => s.clone(),
        Value::Number(n) => format!("{:04o}", n.as_u64().expect("a non-negative mode")),
        other => panic!("the mode is not a scalar: {other:?}"),
    }
}

/// Each of the front role's state directories is created `0750`, but only
/// when it is absent: a `stat` task feeds the `when` guard so an existing
/// directory is never re-moded (issue #482, R3/R6).
#[test]
fn front_role_creates_state_directories_0750_only_when_absent() {
    let tasks = front_role_tasks();

    for (name, path) in [
        ("Create workdir", "/usr/local/kynofront"),
        ("Create data directory", "/usr/local/kynofront/data"),
        ("Create certs directory", "/usr/local/kynofront/certs"),
    ] {
        let create_index = tasks
            .iter()
            .position(|task| task.get("name").and_then(Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("the front role has no task named `{name}`"));
        let create = &tasks[create_index];

        let file = file_module(create)
            .unwrap_or_else(|| panic!("`{name}` must use the file module: {create:?}"));
        assert_eq!(
            file.get("path").and_then(Value::as_str),
            Some(path),
            "`{name}` must manage {path}"
        );
        assert_eq!(
            file.get("state").and_then(Value::as_str),
            Some("directory"),
            "`{name}` must create a directory"
        );
        assert_eq!(mode_of(file), "0750", "`{name}` must create {path} 0750");

        let when = create
            .get("when")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("`{name}` must carry a creation guard: {create:?}"));
        let register = when
            .strip_prefix("not ")
            .and_then(|rest| rest.strip_suffix(".stat.exists"))
            .unwrap_or_else(|| {
                panic!("`{name}` must be guarded by `not <stat>.stat.exists`: `{when}`")
            });

        let stat_index = tasks
            .iter()
            .position(|task| task.get("register").and_then(Value::as_str) == Some(register))
            .unwrap_or_else(|| {
                panic!("`{name}`'s guard `{register}` must be registered by a stat task")
            });
        assert!(
            stat_index < create_index,
            "`{name}`'s stat must run before the create: {when}"
        );
        let stat = stat_module(&tasks[stat_index])
            .unwrap_or_else(|| panic!("`{register}` must be a stat task: {:?}", tasks[stat_index]));
        assert_eq!(
            stat.get("path").and_then(Value::as_str),
            Some(path),
            "`{register}` must stat {path}"
        );
    }
}

/// The front config task keeps its `0600` mode — it carries the admin
/// password (issue #482, R6).
#[test]
fn front_role_keeps_the_front_config_0600() {
    let tasks = front_role_tasks();
    let upload = task_named(&tasks, "Upload front config");
    let module = upload
        .get("template")
        .or_else(|| upload.get("ansible.builtin.template"))
        .expect("Upload front config must use the template module");
    assert_eq!(
        mode_of(module),
        "0600",
        "the front config carries the admin password and stays 0600"
    );
}
