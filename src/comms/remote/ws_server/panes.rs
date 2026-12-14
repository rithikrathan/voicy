use serde_json::Value;
use std::collections::HashMap;
use std::process::Command;

pub(crate) fn resolve_pane_names() -> HashMap<String, String> {
    let output = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}\t#{session_name}:#{window_index}.#{pane_index}\t#{pane_title}\t#{pane_current_command}",
        ])
        .output();

    let output = match output {
        Ok(o) if o.status.success() => o,
        _ => return HashMap::new(),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut names = HashMap::new();
    for line in stdout.lines() {
        let mut parts = line.split('\t');
        let pane_id = match parts.next().map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => id,
            None => continue,
        };
        let label = parts.next().unwrap_or("").trim();
        let title = parts.next().unwrap_or("").trim();
        let command = parts.next().unwrap_or("").trim();

        let name = if !title.is_empty() {
            title.to_string()
        } else if !command.is_empty() {
            format!("{} ({})", label, command)
        } else {
            label.to_string()
        };
        names.insert(pane_id.to_string(), name);
    }
    names
}

pub(super) fn pane_names_for_targets(
    resolved: &HashMap<String, String>,
    primary: &Option<String>,
    slots: &HashMap<u8, String>,
) -> HashMap<String, String> {
    let mut pane_names = HashMap::new();
    if let Some(id) = primary {
        if let Some(name) = resolved.get(id) {
            pane_names.insert(id.clone(), name.clone());
        }
    }
    for id in slots.values() {
        if let Some(name) = resolved.get(id) {
            pane_names.insert(id.clone(), name.clone());
        }
    }
    pane_names
}

pub(super) fn list_tmux_panes() -> String {
    let output = Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}\t#{session_name}:#{window_index}.#{pane_index}\t#{pane_current_command}\t#{?pane_active,1,0}\t#{pane_title}",
        ])
        .output();

    match output {
        Ok(o) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            let panes: Vec<Value> = stdout
                .lines()
                .filter_map(|line| {
                    let mut parts = line.split('\t');
                    let id = parts.next()?.trim();
                    if id.is_empty() {
                        return None;
                    }
                    let label = parts.next().unwrap_or("").trim();
                    let command = parts.next().unwrap_or("").trim();
                    let active = parts.next().unwrap_or("0").trim() == "1";
                    let title = parts.next().unwrap_or("").trim();
                    Some(serde_json::json!({
                        "id": id,
                        "label": label,
                        "command": command,
                        "active": active,
                        "title": title,
                    }))
                })
                .collect();
            Value::Array(panes).to_string()
        }
        _ => "[]".to_string(),
    }
}
