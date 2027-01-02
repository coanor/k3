//! Connect the native transfer queue to the desktop event loop.
use super::{
    AppData, CloudChoice, GuiSettings, K3Window, Overlay, ProjectSummary, RecordingState,
    publish_projects,
};
use k3_core::{FileProjectRepository, ProjectRepository};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{
    cell::OnceCell,
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

pub(super) fn after_scan(ui: &K3Window, last: Option<String>) {
    ui.invoke_cloud_command("scan".into(), SharedString::default());
    if !ui.get_cloud_open_after().is_empty() {
        let id = ui.get_cloud_open_after();
        ui.set_cloud_open_after(SharedString::default());
        ui.invoke_open_project(id);
    } else if let Some(id) = last {
        ui.invoke_open_project(id.into());
    }
}

fn rows(ui: &K3Window) -> Vec<Value> {
    serde_json::from_str(ui.get_cloud_rows_json().as_str()).unwrap_or_default()
}

pub(super) fn has_take(ui: &K3Window, id: Uuid, take: &str) -> bool {
    rows(ui).iter().any(|v| {
        v["id"] == id.to_string()
            && v["local_takes"]
                .as_array()
                .is_some_and(|a| a.iter().any(|t| t == take))
    })
}

pub(super) fn combined(
    ui: &K3Window,
    local: &[ProjectSummary],
) -> (Vec<ProjectSummary>, HashMap<Uuid, SharedString>) {
    let mut projects = local.to_vec();
    let mut states = HashMap::new();
    for row in rows(ui) {
        let Ok(id) = Uuid::parse_str(string(&row["id"])) else {
            continue;
        };
        if local.iter().any(|p| p.id == id) {
            let state = string(&row["state"]);
            states.insert(id, if state == "only" { "same" } else { state }.into());
        } else {
            states.insert(id, "only".into());
            projects.push(ProjectSummary {
                id,
                title: string(&row["title"]).into(),
                path: PathBuf::new(),
                source_available: false,
                created_at: None,
                last_recorded_at: None,
                document_revision: None,
            });
        }
    }
    if !states.is_empty() {
        projects.sort_by_cached_key(|p| p.title.to_lowercase());
    }
    (projects, states)
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn model<T: Clone + 'static>(values: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(values.collect::<Vec<_>>()))
}

fn choice(id: &str, label: &str, checked: bool) -> CloudChoice {
    CloudChoice {
        id: id.into(),
        label: label.into(),
        checked,
    }
}

fn show_options(ui: &K3Window, data: &Mutex<AppData>, op: &str, id: &str) {
    let Ok(state) = data.lock() else { return };
    let remote = rows(ui);
    let choices = match op {
        "batch-up" => state
            .projects
            .iter()
            .map(|p| choice(&p.id.to_string(), &p.title, true))
            .collect(),
        "batch-down" => remote
            .iter()
            .map(|p| choice(string(&p["id"]), string(&p["title"]), true))
            .collect(),
        "upload" => state
            .projects
            .iter()
            .find(|p| p.id.to_string() == id)
            .and_then(|p| FileProjectRepository.open(&p.path).ok())
            .map(|p| {
                p.takes()
                    .iter()
                    .map(|t| choice(t.id(), t.id(), false))
                    .collect()
            })
            .unwrap_or_default(),
        _ => remote
            .iter()
            .find(|r| r["id"] == id)
            .and_then(|r| r["takes"].as_array())
            .into_iter()
            .flatten()
            .map(|t| {
                let key = string(t);
                let mut fields = key.split(':').skip(1);
                let name = fields.next().unwrap_or_default();
                let hash = fields.next().and_then(|s| s.get(..8)).unwrap_or_default();
                choice(key, &format!("{name} · {hash}"), true)
            })
            .collect::<Vec<_>>(),
    };
    ui.set_cloud_choices(model(choices.into_iter()));
}

fn load_profile(ui: &K3Window, name: &str) {
    let Ok(profiles) = serde_json::from_str::<Value>(&ui.get_cloud_profiles_json()) else {
        return;
    };
    let Some(p) = profiles.get(name) else { return };
    ui.set_cloud_edit_id(string(&p["ref"]).into());
    ui.set_cloud_profile_error(SharedString::default());
    ui.set_cloud_name(string(&p["name"]).into());
    ui.set_cloud_provider(i32::from(p["provider"] == "oss"));
    ui.set_cloud_bucket(string(&p["bucket"]).into());
    ui.set_cloud_region(string(&p["region"]).into());
    ui.set_cloud_endpoint(string(&p["endpoint"]).into());
    ui.set_cloud_prefix(string(&p["prefix"]).into());
    ui.set_cloud_path(p["path_style"] == true);
    ui.set_cloud_readonly(p["readonly"] == true);
    ui.set_cloud_access(SharedString::default());
    ui.set_cloud_secret(SharedString::default());
}

fn profile(ui: &K3Window, op: &str) -> Value {
    // Keep masked input until the saved or activated profile is loaded, or the form closes.
    let cmd = json!({"op":op, "edit_id":ui.get_cloud_edit_id().as_str(),
        "keys":[ui.get_cloud_access().as_str(),ui.get_cloud_secret().as_str()],
        "remember":ui.get_cloud_remember(),"profile":{
        "name":ui.get_cloud_name().as_str(),"provider":if ui.get_cloud_provider()==0{"s3"}else{"oss"},
        "endpoint":ui.get_cloud_endpoint().as_str(),"bucket":ui.get_cloud_bucket().as_str(),
        "prefix":ui.get_cloud_prefix().as_str(),"region":ui.get_cloud_region().as_str(),
        "readonly":ui.get_cloud_readonly(),"path_style":ui.get_cloud_path()}});
    ui.set_cloud_session(false);
    ui.set_cloud_profile_error(SharedString::default());
    ui.set_cloud_status("pending".into());
    cmd
}

fn submit(ui: &K3Window, op: &str, id: &str) -> Value {
    let items = ui.get_cloud_choices();
    let selected: Vec<_> = items
        .iter()
        .filter(|v| v.checked)
        .map(|v| v.id.to_string())
        .collect();
    let page = ui.get_cloud_page();
    let mut cmd = json!({"ids":[id],"profile_id":ui.get_cloud_profile_id().as_str()});
    match op {
        "open" => {
            cmd["op"] = json!("download");
            cmd["open"] = json!(true);
        }
        "delete-project" | "delete-take" => {
            cmd["op"] = json!("delete");
            if op == "delete-take" {
                cmd["take"] = json!(ui.get_delete_take_name().as_str());
            }
        }
        _ => match page.as_str() {
            "batch-up" | "batch-down" => {
                cmd["ids"] = json!(selected);
                cmd["op"] = json!(if page == "batch-up" {
                    "upload"
                } else {
                    "download"
                });
            }
            "conflict" => {
                let choices: HashMap<_, _> = items
                    .iter()
                    .map(|v| (v.id.to_string(), if v.checked { "local" } else { "cloud" }))
                    .collect();
                cmd["op"] = json!("resolve");
                cmd["choices"] = json!(choices);
            }
            _ => {
                cmd["op"] = json!(page.as_str());
                cmd["selected"] = json!(selected);
            }
        },
    }
    cmd
}

fn scan(data: &Mutex<AppData>) -> Option<Value> {
    let data = data.lock().ok()?;
    let root = data.settings.projects_root.as_ref()?;
    let paths: HashMap<_, _> = data
        .projects
        .iter()
        .map(|p| (p.id.to_string(), &p.path))
        .collect();
    Some(json!({"op":"scan","root":root,"paths":paths}))
}

pub(super) fn install(ui: &K3Window, data: &Arc<Mutex<AppData>>) {
    let Ok(path) = GuiSettings::path() else {
        return;
    };
    let Some(dir) = path.parent().map(|p| p.join("cloud")) else {
        return;
    };
    let weak = ui.as_weak();
    let data = Arc::clone(data);
    let worker = OnceCell::new();
    ui.on_cloud_command(move |operation, argument| {
        let Some(ui) = weak.upgrade() else { return };
        let op = operation.as_str();
        let id = argument.as_str();
        let value = match op {
            "upload" | "download" | "batch-up" | "batch-down" => {
                return show_options(&ui, &data, op, id);
            }
            "all" | "clear" => {
                ui.set_cloud_choices(model(ui.get_cloud_choices().iter().map(|mut v| {
                    v.checked = op == "all";
                    v
                })));
                return;
            }
            "load" => return load_profile(&ui, id),
            "delete" | "queue" => return,
            "save" | "activate" => profile(&ui, op),
            "submit" | "open" | "delete-project" | "delete-take" => submit(&ui, op, id),
            "recording" => json!({"op":op,"busy":ui.get_recording_state()!=RecordingState::Idle}),
            "scan" => {
                if !dir.join("profiles.json").is_file() {
                    return;
                }
                let Some(v) = scan(&data) else { return };
                v
            }
            _ => json!({"op":op}),
        };
        let queue = worker.get_or_init(|| {
            let weak = weak.clone();
            let state = Arc::clone(&data);
            let queue = k3_cloud::start(dir.clone(), move |message| {
                let data = Arc::clone(&state);
                let _ = weak.upgrade_in_event_loop(move |ui| event(&ui, &data, &message));
            });
            if op != "scan"
                && let Some(scan) = scan(&data)
            {
                queue.send(scan);
            }
            queue
        });
        queue.send(value);
    });
}

fn profiles(ui: &K3Window, v: &Value) {
    let active = string(&v["active"]);
    let editing = v["selected"].as_str().unwrap_or(active);
    let Some(list) = v["profiles"].as_object() else {
        return;
    };
    let mut options = serde_json::Map::new();
    let mut current = String::new();
    for (id, p) in list {
        let name = format!(
            "{} · {} · {}",
            string(&p["name"]),
            string(&p["bucket"]),
            id.get(..6).unwrap_or_default()
        );
        if id == editing {
            current.clone_from(&name);
        }
        options.insert(name, p.clone());
    }
    let selected = options
        .keys()
        .position(|s| *s == current)
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(-1);
    ui.set_cloud_profiles(model(options.keys().map(|s| s.as_str().into())));
    ui.set_cloud_profile_index(selected);
    ui.set_cloud_profiles_json(Value::Object(options).to_string().into());
    ui.set_cloud_profile_id(active.into());
    ui.set_cloud_writable(!active.is_empty() && v["profiles"][active]["readonly"] == false);
    if !current.is_empty() {
        load_profile(ui, &current);
    }
    if active.is_empty() {
        ui.set_cloud_status(SharedString::default());
        ui.set_cloud_count(0);
    }
}

fn event(ui: &K3Window, data: &Mutex<AppData>, v: &Value) {
    match string(&v["event"]) {
        "profiles" => profiles(ui, v),
        "rows" => {
            ui.set_cloud_rows_json(v["rows"].to_string().into());
            ui.set_cloud_cached(v["cached"] == true);
            publish_projects(ui, data, ui.get_search_query().as_str());
        }
        "status" => {
            if let Some(detail) = v["detail"].as_str() {
                ui.set_cloud_profile_error(detail.into());
            }
            if v["code"] == "session" {
                ui.set_cloud_session(true);
            } else {
                ui.set_cloud_status(string(&v["code"]).into());
            }
        }
        "progress" => {
            let total = v["total"].as_u64().unwrap_or_default();
            let done = v["done"].as_u64().unwrap_or_default();
            let speed = v["speed"].as_u64().unwrap_or_default();
            ui.set_cloud_progress(
                format!(
                    "{}%  ·  {} KiB/s  ·  {} KiB",
                    done.saturating_mul(100) / total.max(1),
                    speed / 1024,
                    total.saturating_sub(done) / 1024
                )
                .into(),
            );
        }
        "queue" => {
            let Some(tasks) = v["tasks"].as_array() else {
                return;
            };
            ui.set_cloud_count(i32::try_from(tasks.len()).unwrap_or(i32::MAX));
            ui.set_cloud_paused(v["paused"] == true);
            ui.set_cloud_failed(v["failed"] == true);
            let titles = combined(
                ui,
                &data.lock().map(|s| s.projects.clone()).unwrap_or_default(),
            )
            .0;
            let lines = tasks
                .iter()
                .take(6)
                .map(|task| {
                    let id = string(&task["id"]);
                    let label = titles
                        .iter()
                        .find(|p| p.id.to_string() == id)
                        .map_or(id, |p| p.title.as_str());
                    let arrow = match string(&task["op"]) {
                        "upload" => "↑",
                        "download" => "↓",
                        _ => "×",
                    };
                    format!("{arrow}  {label}")
                })
                .collect::<Vec<_>>()
                .join("\n");
            ui.set_cloud_task(lines.into());
            if tasks.is_empty() {
                ui.set_cloud_progress(SharedString::default());
            }
        }
        "conflict" => {
            let Some(fields) = v["fields"].as_array() else {
                return;
            };
            ui.set_cloud_choices(model(
                fields.iter().map(|v| choice(string(v), string(v), true)),
            ));
            ui.set_cloud_page("conflict".into());
            ui.set_overlay(Overlay::Cloud);
        }
        "downloaded" => {
            if v["open"] == true || string(&v["id"]) == ui.get_current_project_id().as_str() {
                ui.set_cloud_open_after(string(&v["id"]).into());
            }
            ui.invoke_refresh_library();
        }
        _ => {}
    }
}
