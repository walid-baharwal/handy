use serde::Serialize;
use std::fs;
use std::path::Path;
use std::time::Duration;

// Fixed profile artifacts only. The IPC directory can contain live credentials.
const PROFILE_FILES: &[&str] = &[
    "config.v1.json",
    "config.v1.json.bak",
    "config.v2.json",
    "config.v2.json.bak",
    "labs-v1.json",
    "operations.v1.json",
    "operations.v1.backup.json",
    "operations.v2.sqlite3",
    "operations.v2.sqlite3-journal",
    "operations.v2.sqlite3-wal",
    "operations.v2.sqlite3-shm",
    "resources.v1.json",
];

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageInventory {
    pub filesystem_scope: &'static str,
    pub available_bytes: Option<u64>,
    pub available_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_scope: Option<&'static str>,
    pub categories: Vec<StorageCategory>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageCategory {
    pub id: &'static str,
    pub bytes: Option<u64>,
    pub measurement: &'static str,
    pub retention: &'static str,
    pub reason: &'static str,
}

pub fn inventory(profile: &Path) -> StorageInventory {
    let available_bytes = fs2::available_space(profile).ok();
    let profile_bytes = profile_bytes(profile);
    let lab_bytes = lab_data_bytes(profile);
    StorageInventory {
        filesystem_scope: "handyProfile",
        available_bytes,
        available_reason: available_bytes.is_none().then_some("Profile filesystem space is unavailable."),
        engine_scope: None,
        categories: vec![
            StorageCategory {
                id: "profileData",
                bytes: profile_bytes,
                measurement: "logicalFileBytes",
                retention: "retain",
                reason: if profile_bytes.is_some() {
                    "Configuration, recovery files and durable receipts belong to this profile."
                } else {
                    "One or more profile artifacts could not be measured safely."
                },
            },
            StorageCategory {
                id: "logs",
                bytes: Some(0),
                measurement: "persistentFileBytes",
                retention: "retain",
                reason: "Handy keeps its runtime log buffer in memory.",
            },
            StorageCategory {
                id: "labData",
                bytes: lab_bytes,
                measurement: "logicalFileBytes",
                retention: "retain",
                reason: if lab_bytes.is_some() {
                    "Local lab files are preserved. Review supported inactive resources in Lab cleanup."
                } else {
                    "Local lab data could not be measured within the safe scan limits."
                },
            },
            unknown_engine_category(
                "images",
                "Image bytes and shared layers are engine-managed. Keep images that may be active, pinned or restorable.",
            ),
            unknown_engine_category(
                "volumes",
                "Volume ownership and size are unverified. Keep external, shared and durable data.",
            ),
            unknown_engine_category(
                "buildCache",
                "Build cache may overlap image layers. Cache size and active use are unverified.",
            ),
        ],
    }
}

impl StorageInventory {
    pub async fn inspect_engine(
        &mut self,
        engine: &crate::execution_bindings::docker_images::LocalDockerImages,
    ) {
        let output = engine
            .run_with_deadline(
                &["system", "df", "--format", "{{json .}}"],
                Duration::from_secs(3),
            )
            .await
            .ok();
        self.engine_scope = Some("approvedLocalDaemon");
        let sizes = output.as_deref().and_then(engine_sizes).unwrap_or_default();
        for category in &mut self.categories {
            let (index, reason) = match category.id {
                "images" => (0, "Daemon-wide image size can include shared layers. Keep images that may be active, pinned or restorable."),
                "volumes" => (1, "Daemon-wide volume size includes data outside Handy. Keep external, shared and durable data."),
                "buildCache" => (2, "Daemon-wide build cache can overlap image layers. Cache ownership and active use are unverified."),
                _ => continue,
            };
            category.bytes = sizes[index];
            if category.bytes.is_some() {
                category.measurement = "daemonReportedRoundedBytes";
                category.reason = reason;
            }
        }
    }
}

fn engine_sizes(output: &[u8]) -> Option<[Option<u64>; 3]> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct SizeRow {
        #[serde(rename = "Type")]
        kind: String,
        size: String,
    }

    if output.len() > 32 * 1024 {
        return None;
    }
    let mut seen = [false; 3];
    let mut sizes = [None; 3];
    for line in std::str::from_utf8(output).ok()?.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let row: SizeRow = serde_json::from_str(line).ok()?;
        let index = match row.kind.as_str() {
            "Images" => 0,
            "Local Volumes" => 1,
            "Build Cache" => 2,
            _ => continue,
        };
        sizes[index] = if seen[index] {
            None
        } else {
            reported_bytes(&row.size)
        };
        seen[index] = true;
    }
    Some(sizes)
}

fn reported_bytes(display: &str) -> Option<u64> {
    let value = display.trim();
    let unit_at = value.find(|character: char| !character.is_ascii_digit() && character != '.')?;
    let multiplier: u128 = match value[unit_at..].trim() {
        "B" => 1,
        "kB" | "KB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        "PB" => 1_000_000_000_000_000,
        "EB" => 1_000_000_000_000_000_000,
        _ => return None,
    };
    let (whole, fractional) = value[..unit_at]
        .split_once('.')
        .unwrap_or((&value[..unit_at], ""));
    let whole = whole.parse::<u128>().ok()?.checked_mul(multiplier)?;
    let fraction = if fractional.is_empty() {
        0
    } else {
        let denominator = 10u128.checked_pow(fractional.len().try_into().ok()?)?;
        fractional.parse::<u128>().ok()?.checked_mul(multiplier)? / denominator
    };
    whole.checked_add(fraction)?.try_into().ok()
}

fn unknown_engine_category(id: &'static str, reason: &'static str) -> StorageCategory {
    StorageCategory {
        id,
        bytes: None,
        measurement: "unavailable",
        retention: "retain",
        reason,
    }
}

fn profile_bytes(profile: &Path) -> Option<u64> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let mut seen = std::collections::BTreeSet::new();

    let mut bytes = 0u64;
    for name in PROFILE_FILES {
        match fs::symlink_metadata(profile.join(name)) {
            Ok(metadata) if metadata.is_file() => {
                #[cfg(unix)]
                if !seen.insert((metadata.dev(), metadata.ino())) {
                    continue;
                }
                bytes = bytes.checked_add(metadata.len())?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return None,
        }
    }
    Some(bytes)
}

#[cfg(not(target_os = "linux"))]
fn lab_data_bytes(profile: &Path) -> Option<u64> {
    match fs::symlink_metadata(profile.join("lab-data")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(0),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn lab_data_bytes(profile: &Path) -> Option<u64> {
    use std::collections::BTreeSet;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    const MAX_ENTRIES: usize = 512;
    const MAX_DEPTH: usize = 8;

    fn open_child(parent: &fs::File, name: &std::ffi::OsStr) -> io::Result<fs::File> {
        #[repr(C)]
        struct OpenHow {
            flags: u64,
            mode: u64,
            resolve: u64,
        }
        const NO_XDEV: u64 = 0x01;
        const NO_SYMLINKS: u64 = 0x04;
        const BENEATH: u64 = 0x08;
        let name = std::ffi::CString::new(name.as_bytes()).map_err(io::Error::other)?;
        let how = OpenHow {
            flags: (libc::O_PATH | libc::O_CLOEXEC) as u64,
            mode: 0,
            resolve: NO_XDEV | NO_SYMLINKS | BENEATH,
        };
        // Resolve one component relative to the open parent. The kernel rejects
        // links and mounts even when entries change during the scan.
        let descriptor = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                parent.as_raw_fd(),
                name.as_ptr(),
                &how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            )
        };
        if descriptor < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { fs::File::from_raw_fd(descriptor as i32) })
        }
    }

    fn scan(
        directory: &fs::File,
        depth: usize,
        remaining: &mut usize,
        seen: &mut BTreeSet<(u64, u64)>,
    ) -> Option<u64> {
        let mut bytes = 0u64;
        // This path refers to the open inode, even if its original name changes.
        for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd())).ok()? {
            *remaining = remaining.checked_sub(1)?;
            let child = open_child(directory, &entry.ok()?.file_name()).ok()?;
            let metadata = child.metadata().ok()?;
            let child_bytes = if metadata.is_dir() && depth < MAX_DEPTH {
                scan(&child, depth + 1, remaining, seen)?
            } else if metadata.is_file() {
                if seen.insert((metadata.dev(), metadata.ino())) {
                    metadata.len()
                } else {
                    0
                }
            } else {
                return None;
            };
            bytes = bytes.checked_add(child_bytes)?;
        }
        Some(bytes)
    }

    let profile = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(profile)
        .ok()?;
    let root = match open_child(&profile, std::ffi::OsStr::new("lab-data")) {
        Ok(root) if root.metadata().ok()?.is_dir() => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(0),
        _ => return None,
    };
    let mut remaining = MAX_ENTRIES;
    scan(&root, 0, &mut remaining, &mut BTreeSet::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_inventory_measures_allowlisted_files_without_touching_unrelated_data() {
        let profile = std::env::temp_dir().join(format!("handy-storage-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("config.v2.json"), b"{}").unwrap();
        let unrelated = profile.join("unrelated");
        fs::write(&unrelated, b"unrelated file").unwrap();

        let inventory = inventory(&profile);
        let category = |id| {
            inventory
                .categories
                .iter()
                .find(|item| item.id == id)
                .unwrap()
        };
        assert_eq!(category("profileData").bytes, Some(2));
        assert_eq!(category("logs").bytes, Some(0));
        assert_eq!(category("images").bytes, None);
        assert_eq!(category("volumes").retention, "retain");
        assert_eq!(fs::read(unrelated).unwrap(), b"unrelated file");
        fs::remove_dir_all(profile).unwrap();
    }

    #[test]
    fn docker_size_projection_omits_duplicate_unknown_and_non_storage_rows() {
        let rows = br#"{"Type":"Images","Size":"1.23GB"}
{"Type":"Containers","Size":"25MB"}
{"Type":"Local Volumes","Size":"N/A"}
{"Type":"Build Cache","Size":"0B"}
"#;
        assert_eq!(
            engine_sizes(rows),
            Some([Some(1_230_000_000), None, Some(0)])
        );
        let duplicates = br#"{"Type":"Images","Size":"3GB"}
{"Type":"Images","Size":"4GB"}
"#;
        assert_eq!(engine_sizes(duplicates), Some([None; 3]));
    }
}
