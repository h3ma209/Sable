use std::path::{Path, PathBuf};

use crate::cleanup::directory_size_with_options;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudFolder {
    pub label: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub exists: bool,
}

/// Local cloud folders only. No account login and no delete.
pub fn local_cloud_folders(home: &Path) -> Vec<CloudFolder> {
    local_cloud_folders_with_options(home, false)
}

pub fn local_cloud_folders_with_options(home: &Path, unlimited_resources: bool) -> Vec<CloudFolder> {
    let targets = [
        ("iCloud Drive", home.join("Library/Mobile Documents")),
        ("Cloud storage", home.join("Library/CloudStorage")),
    ];
    if unlimited_resources {
        let slots: Vec<std::sync::Mutex<Option<CloudFolder>>> =
            targets.iter().map(|_| std::sync::Mutex::new(None)).collect();
        std::thread::scope(|s| {
            for (i, (label, path)) in targets.iter().enumerate() {
                let slot = &slots[i];
                s.spawn(move || {
                    let exists = path.is_dir();
                    let bytes = if exists {
                        directory_size_with_options(path, true)
                    } else {
                        0
                    };
                    let mut guard = match slot.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    *guard = Some(CloudFolder {
                        label: label.to_string(),
                        path: path.clone(),
                        bytes,
                        exists,
                    });
                });
            }
        });
        return slots
            .into_iter()
            .filter_map(|m| m.into_inner().unwrap_or_else(|p| p.into_inner()))
            .collect();
    }
    targets
        .into_iter()
        .map(|(label, path)| {
            let exists = path.is_dir();
            let bytes = if exists {
                directory_size_with_options(&path, false)
            } else {
                0
            };
            CloudFolder {
                label: label.to_string(),
                path,
                bytes,
                exists,
            }
        })
        .collect()
}
