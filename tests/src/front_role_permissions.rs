//! The front and tun roles' state-directory modes (issue #482).
//!
//! Ansible's `file` module enforces the declared mode on an existing
//! directory, so each role creates its state directories with `0750` only
//! when they are absent and guards each create with a `stat`. An existing
//! directory keeps its mode; ownership is still repaired on every run by the
//! unguarded `file` tasks that carry no `mode`. The front config keeps `0600`.

use serde_yaml::Value;

use crate::common::read_repo_file;

const FRONT_ROLE: &str = "deploy/playbooks/roles/front/tasks/main.yml";
const TUN_ROLE: &str = "deploy/playbooks/roles/tun/tasks/main.yml";

/// A role's task list, parsed from its YAML.
fn role_tasks(path: &str) -> Vec<Value> {
    let text = read_repo_file(path);
    serde_yaml::from_str(&text).unwrap_or_else(|e| panic!("{path} must be YAML: {e}"))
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
            panic!("the role has no task named `{name}` — it has: {names:?}")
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
fn declared_mode(module: &Value) -> String {
    match module.get("mode").expect("the task must declare a mode") {
        Value::String(s) => s.clone(),
        Value::Number(n) => format!("{:04o}", n.as_u64().expect("a non-negative mode")),
        other => panic!("the mode is not a scalar: {other:?}"),
    }
}

/// The task creating `name` at `path` is `0750` and guarded by a preceding
/// `stat` so an existing directory is never re-moded. Returns the task's
/// index in the list.
fn assert_guarded_directory(tasks: &[Value], name: &str, path: &str) -> usize {
    let create_index = tasks
        .iter()
        .position(|task| task.get("name").and_then(Value::as_str) == Some(name))
        .unwrap_or_else(|| panic!("the role has no task named `{name}`"));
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
    assert_eq!(
        declared_mode(file),
        "0750",
        "`{name}` must create {path} 0750"
    );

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
    create_index
}

/// Ownership is still enforced on every run by a `file` task with no `mode`,
/// which leaves an existing directory's mode alone. It must run after the
/// creation task at `create_index`.
fn assert_ownership_repair(tasks: &[Value], path: &str, create_index: usize) {
    let owner_index = tasks
        .iter()
        .position(|task| {
            file_module(task).is_some_and(|file| {
                file.get("path").and_then(Value::as_str) == Some(path)
                    && file.get("state").and_then(Value::as_str) == Some("directory")
                    && file.get("mode").is_none()
            })
        })
        .unwrap_or_else(|| panic!("the role must repair {path}'s ownership without a mode"));
    assert!(
        owner_index > create_index,
        "{path}'s ownership task must run after its creation task"
    );
    let file =
        file_module(&tasks[owner_index]).expect("the ownership task must use the file module");
    assert_eq!(
        file.get("owner").and_then(Value::as_str),
        Some("kynofront"),
        "{path}'s ownership task must set owner kynofront"
    );
    assert_eq!(
        file.get("group").and_then(Value::as_str),
        Some("kynofront"),
        "{path}'s ownership task must set group kynofront"
    );
    assert!(
        tasks[owner_index].get("when").is_none(),
        "{path}'s ownership repair must run on every deploy"
    );
}

/// Each of the front role's state directories is created `0750`, but only
/// when it is absent: a `stat` task feeds the `when` guard so an existing
/// directory is never re-moded (issue #482, R3/R6).
#[test]
fn front_role_creates_state_directories_0750_only_when_absent() {
    let tasks = role_tasks(FRONT_ROLE);

    for (name, path) in [
        ("Create workdir", "/usr/local/kynofront"),
        ("Create data directory", "/usr/local/kynofront/data"),
        ("Create certs directory", "/usr/local/kynofront/certs"),
    ] {
        let create_index = assert_guarded_directory(&tasks, name, path);
        assert_ownership_repair(&tasks, path, create_index);
    }
}

/// The tun role shares `/usr/local/kynofront` with the front role, so its
/// workdir creation follows the same creation-only rule; ownership is still
/// repaired without touching the mode (issue #482).
#[test]
fn tun_role_creates_the_shared_workdir_0750_only_when_absent() {
    let tasks = role_tasks(TUN_ROLE);
    let create_index = assert_guarded_directory(&tasks, "Create workdir", "/usr/local/kynofront");
    assert_ownership_repair(&tasks, "/usr/local/kynofront", create_index);
}

/// The front config task keeps its `0600` mode — it carries the admin
/// password (issue #482, R6).
#[test]
fn front_role_keeps_the_front_config_0600() {
    let tasks = role_tasks(FRONT_ROLE);
    let upload = task_named(&tasks, "Upload front config");
    let module = upload
        .get("template")
        .or_else(|| upload.get("ansible.builtin.template"))
        .expect("Upload front config must use the template module");
    assert_eq!(
        declared_mode(module),
        "0600",
        "the front config carries the admin password and stays 0600"
    );
}

/// The role uploads the host's own YAML from
/// `~/.config/kyno/deploy/front/<inventory_hostname>.yml` — no environment
/// bridge or role-template rendering in the deploy path.
#[test]
fn front_role_uploads_the_per_host_config_file() {
    let tasks = role_tasks(FRONT_ROLE);
    let upload = task_named(&tasks, "Upload front config");
    let module = upload
        .get("template")
        .or_else(|| upload.get("ansible.builtin.template"))
        .expect("Upload front config must use the template module");
    assert_eq!(
        module.get("src").and_then(Value::as_str),
        Some("{{ front_config_source }}"),
        "the upload source must be the per-host config variable"
    );

    let playbook = read_repo_file("deploy/playbooks/front.yml");
    let parsed: Value = serde_yaml::from_str(&playbook).expect("the front playbook must be YAML");
    let vars = parsed
        .get(0)
        .and_then(|play| play.get("vars"))
        .expect("the front playbook must carry a `vars:` block");
    let source = vars
        .get("front_config_source")
        .and_then(Value::as_str)
        .expect("the playbook must define `front_config_source`");
    assert!(
        source.contains("/.config/kyno/deploy/front/") && source.contains("inventory_hostname"),
        "the source must be the host's ~/.config/kyno/deploy/front/<host>.yml: {source}"
    );
    for key in [
        "front_addr_http",
        "front_admin_password",
        "front_log_level",
        "front_pid_file",
    ] {
        assert!(
            vars.get(key).is_none(),
            "the front playbook must not bridge `{key}` from the environment"
        );
    }
}
