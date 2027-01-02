//! `sinkd ls`, `sinkd add`, and `sinkd rm`.

use std::path::{Path, PathBuf};

use sinkd_core::{
    client_config_path, expand, load_client_draft, printable, save_client_draft, AnchorDraft,
};

use crate::hub::HubClient;

pub fn list_folders(config: Option<&Path>, state: &Path) -> Result<(), String> {
    let path = config_path(config);
    let draft = load_client_draft(&path)?;
    println!("this device");
    if draft.anchors.is_empty() {
        println!("  (none)");
    }
    for anchor in &draft.anchors {
        println!("  {}", printable(&anchor.path));
    }
    let conflicts = count_conflicts();
    if conflicts > 0 {
        println!("saved conflicts: {conflicts} in ~/sinkd/_conflicts_/");
    }
    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    match rt.block_on(hub_anchors(config, state)) {
        Ok(anchors) => {
            println!("hub");
            if anchors.is_empty() {
                println!("  (none)");
            }
            for anchor in anchors {
                println!("  {}", printable(&anchor.path));
            }
        }
        Err(error) => println!("hub: {}", printable(&error)),
    }
    Ok(())
}

pub fn add_folder(
    config: Option<&Path>,
    state: &Path,
    runtime: &Path,
    raw: &Path,
) -> Result<(), String> {
    let path = config_path(config);
    let typed = typed_path(raw);
    let mut draft = load_client_draft(&path)?;
    if draft
        .anchors
        .iter()
        .any(|anchor| same(&anchor.path, &typed))
    {
        return Err(format!("{typed} is already synced on this device"));
    }
    refuse_overlap(&draft.anchors, &typed)?;
    // The user is checked at pairing; this only asks whether the folder has a hub name.
    sinkd_core::anchor_key("user", &sinkd_core::clean_typed(&typed))?;
    let expanded = expand(&typed);
    std::fs::create_dir_all(&expanded).map_err(|e| format!("{}: {e}", expanded.display()))?;
    if expanded
        .read_dir()
        .is_ok_and(|mut dir| dir.next().is_some())
    {
        eprintln!(
            "{} already has files; sinkd will merge and save conflicts in ~/sinkd/_conflicts_/",
            printable(&typed)
        );
    }
    let ignore = if typed == "~/sinkd" {
        vec!["/_conflicts_/".into()]
    } else {
        Vec::new()
    };
    draft.anchors.push(AnchorDraft {
        path: typed.clone(),
        ignore,
    });
    save_client_draft(&path, &draft)?;
    let _ = state;
    reload_if_running(runtime);
    println!("syncing {}", printable(&typed));
    Ok(())
}

pub fn remove_folder(
    config: Option<&Path>,
    state: &Path,
    runtime: &Path,
    raw: &Path,
    hub: bool,
) -> Result<(), String> {
    let path = config_path(config);
    let typed = typed_path(raw);
    let mut draft = load_client_draft(&path)?;
    let before = draft.anchors.len();
    draft.anchors.retain(|anchor| !same(&anchor.path, &typed));
    if draft.anchors.len() == before {
        return Err(format!("{typed} is not synced on this device"));
    }
    save_client_draft(&path, &draft)?;
    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    rt.block_on(async {
        let client = HubClient::open(config, state, None).await?;
        let result = client.drop_anchor(typed.clone(), hub).await;
        let _ = client.close().await;
        result
    })?;
    reload_if_running(runtime);
    println!("stopped {}", printable(&typed));
    Ok(())
}

pub fn ensure_default_anchor(config: Option<&Path>) -> Result<(), String> {
    let path = config_path(config);
    if path.exists() {
        let text = sinkd_core::read_owned_to_string(&path).map_err(|e| e.to_string())?;
        if text.contains("anchors") {
            return Ok(());
        }
    }
    let mut draft = load_client_draft(&path)?;
    if !draft.anchors.is_empty() {
        return Ok(());
    }
    draft.anchors.push(AnchorDraft {
        path: "~/sinkd".into(),
        ignore: vec!["/_conflicts_/".into()],
    });
    save_client_draft(&path, &draft)
}

async fn hub_anchors(
    config: Option<&Path>,
    state: &Path,
) -> Result<Vec<sinkd_proto::AnchorInfo>, String> {
    let client = HubClient::open(config, state, None).await?;
    let anchors = client.anchors().await;
    let _ = client.close().await;
    anchors
}

fn config_path(config: Option<&Path>) -> PathBuf {
    config.map_or_else(client_config_path, PathBuf::from)
}

fn typed_path(raw: &Path) -> String {
    let text = raw.to_string_lossy();
    if text.starts_with("~/") || text == "~" || raw.is_absolute() {
        return text.into_owned();
    }
    std::env::current_dir().map_or_else(
        |_| text.into_owned(),
        |cwd| cwd.join(raw).to_string_lossy().into_owned(),
    )
}

fn same(left: &str, right: &str) -> bool {
    expand(left) == expand(right)
}

pub fn refuse_overlap(anchors: &[AnchorDraft], typed: &str) -> Result<(), String> {
    let want = expand(typed);
    for anchor in anchors {
        let have = expand(&anchor.path);
        if want.starts_with(&have) || have.starts_with(&want) {
            return Err(format!(
                "{typed} overlaps {}, which is already synced",
                anchor.path
            ));
        }
    }
    Ok(())
}

fn reload_if_running(runtime: &Path) {
    let _ = crate::reload_running(runtime);
}

fn count_conflicts() -> usize {
    let root = expand("~/sinkd/_conflicts_");
    let mut n = 0;
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                n += 1;
            }
        }
    }
    n
}
