//! Cloud files: the newest archived version of each workspace file that is stored on a provider,
//! shown as folders and files the way a cloud drive shows them.
//!
//! Listing reads the local index only. Downloading goes through the engine, which decrypts the
//! object, and the window writes the bytes out with [`mark_from_internet`] applied.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::Path;

use anyhow::Result;

use crate::model::{FileRecord, VersionRecord};
use crate::store::Store;

/// Largest object the cloud view downloads. The whole object is decrypted in memory.
pub const MAX_CLOUD_FETCH_BYTES: i64 = 512 * 1024 * 1024;

/// Extensions of programs and scripts. The window asks before it runs one of these.
const EXECUTABLE_EXTENSIONS: &[&str] = &[
    "exe", "msi", "msp", "bat", "cmd", "com", "scr", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta",
    "lnk", "cpl", "reg", "jar", "appx", "msix",
];

/// The zone of a file downloaded from the internet, as browsers and cloud drives write it.
const INTERNET_ZONE_TEXT: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// The newest archived version of one workspace file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudFile {
    pub relative_path: String,
    pub version_id: String,
    pub version_no: i64,
    pub content_hash: String,
    pub byte_size: i64,
    pub created_at: String,
}

/// One row of a cloud folder: a folder below it, or a file directly in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudEntry {
    Folder { name: String, path: String },
    File { name: String, file: CloudFile },
}

impl CloudEntry {
    pub fn name(&self) -> &str {
        match self {
            CloudEntry::Folder { name, .. } | CloudEntry::File { name, .. } => name,
        }
    }
}

/// Builds one cloud file per live workspace file that has a version archived on the provider.
/// `files` pairs each file with its versions, newest first. `archived` holds the content hashes
/// that have an archived copy on that provider. The result is sorted by path, without case.
pub fn build(files: &[(FileRecord, Vec<VersionRecord>)], archived: &HashSet<String>) -> Vec<CloudFile> {
    let mut out: Vec<CloudFile> = files
        .iter()
        .filter(|(file, _)| !file.deleted)
        .filter_map(|(file, versions)| {
            let version = versions.iter().find(|version| archived.contains(&version.content_hash))?;
            Some(CloudFile {
                relative_path: file.relative_path.replace('\\', "/"),
                version_id: version.id.clone(),
                version_no: version.number,
                content_hash: version.content_hash.clone(),
                byte_size: version.byte_size,
                created_at: version.created_at.clone(),
            })
        })
        .collect();
    out.sort_by_key(|file| file.relative_path.to_lowercase());
    out
}

/// Reads the index and returns the cloud files for `provider`.
pub async fn collect(store: &Store, provider: &str) -> Result<Vec<CloudFile>> {
    // One read for the whole index: a store call opens its own connection, so a call per file was slow
    // on large workspaces.
    let snapshot = store.cloud_snapshot(provider).await?;
    let mut by_file: HashMap<String, Vec<VersionRecord>> = HashMap::new();
    for version in snapshot.versions {
        by_file.entry(version.file_id.clone()).or_default().push(version);
    }
    let files: Vec<(FileRecord, Vec<VersionRecord>)> = snapshot
        .files
        .into_iter()
        .map(|file| {
            let versions = by_file.remove(&file.id).unwrap_or_default();
            (file, versions)
        })
        .collect();
    Ok(build(&files, &snapshot.archived))
}

/// The entries directly inside `dir`, a relative folder path such as `reports/2026` or `""` for the top.
/// Folders come first, then files, each sorted by name without case. Windows names ignore case, so a
/// folder is listed once, under the spelling seen first, whatever the case of the paths below it.
pub fn children(files: &[CloudFile], dir: &str) -> Vec<CloudEntry> {
    let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    let mut folders: BTreeMap<String, String> = BTreeMap::new();
    let mut entries = Vec::new();
    for file in files {
        let Some(rest) = strip_prefix_ignoring_case(&file.relative_path, &prefix) else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        match rest.split_once('/') {
            Some((folder, _)) => {
                folders.entry(folder.to_ascii_lowercase()).or_insert_with(|| folder.to_string());
            }
            None => entries.push(CloudEntry::File { name: rest.to_string(), file: file.clone() }),
        }
    }
    let mut out: Vec<CloudEntry> = folders
        .into_values()
        .map(|name| {
            let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
            CloudEntry::Folder { name, path }
        })
        .collect();
    entries.sort_by_key(|entry| entry.name().to_ascii_lowercase());
    out.extend(entries);
    out
}

/// `text` without `prefix` when `text` starts with `prefix`, ignoring ASCII case.
fn strip_prefix_ignoring_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// The folder above `dir`, or `""` for the top.
pub fn parent_dir(dir: &str) -> String {
    dir.rsplit_once('/').map(|(parent, _)| parent.to_string()).unwrap_or_default()
}

/// Whether the file name is a program or script, judged by its extension alone.
pub fn is_executable(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .is_some_and(|ext| EXECUTABLE_EXTENSIONS.contains(&ext.as_str()))
}

/// Marks a file as downloaded from the internet, as browsers do. Windows then asks before a
/// program runs and SmartScreen checks it. The mark is the alternate stream `Zone.Identifier`.
pub fn mark_from_internet(path: &Path) -> io::Result<()> {
    if !cfg!(windows) {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "marking files needs Windows"));
    }
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    std::fs::write(stream, INTERNET_ZONE_TEXT)
}

/// Whether the file carries the internet zone mark written by [`mark_from_internet`].
pub fn is_marked_from_internet(path: &Path) -> bool {
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    std::fs::read_to_string(stream).is_ok_and(|text| text.contains("ZoneId=3"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, deleted: bool) -> FileRecord {
        FileRecord {
            id: format!("file-{path}"),
            relative_path: path.to_string(),
            current_hash: "current".into(),
            version_no: 3,
            sensitive: false,
            deleted,
        }
    }

    fn version(id: &str, number: i64, hash: &str) -> VersionRecord {
        VersionRecord {
            id: id.to_string(),
            file_id: String::new(),
            number,
            content_hash: hash.to_string(),
            byte_size: 10 * number,
            sensitive: false,
            changed_sections: Vec::new(),
            actor: "test".into(),
            reason: String::new(),
            created_at: format!("2026-12-2{number}T00:00:00Z"),
        }
    }

    fn cloud(path: &str) -> CloudFile {
        CloudFile {
            relative_path: path.to_string(),
            version_id: format!("v-{path}"),
            version_no: 1,
            content_hash: format!("h-{path}"),
            byte_size: 1,
            created_at: String::new(),
        }
    }

    #[test]
    fn build_picks_the_newest_archived_version_and_skips_deleted_files() {
        let archived: HashSet<String> = ["old", "new"].iter().map(|s| s.to_string()).collect();
        let files = vec![
            (file("docs/a.txt", false), vec![version("v3", 3, "unarchived"), version("v2", 2, "new"), version("v1", 1, "old")]),
            (file("docs/b.txt", false), vec![version("v1", 1, "unarchived")]),
            (file("gone.txt", true), vec![version("g1", 1, "new")]),
        ];
        let out = build(&files, &archived);
        assert_eq!(out.len(), 1, "b.txt has no archived version and gone.txt is deleted");
        assert_eq!(out[0].relative_path, "docs/a.txt");
        assert_eq!(out[0].version_id, "v2", "the newest version that is archived is listed");
        assert_eq!(out[0].version_no, 2);
    }

    #[test]
    fn children_lists_folders_first_then_files_at_one_level() {
        let files = vec![
            cloud("readme.md"),
            cloud("Tools/run.exe"),
            cloud("tools/sub/deep.txt"),
            cloud("Docs/a.txt"),
            cloud("apps/z.exe"),
        ];
        let top = children(&files, "");
        let names: Vec<&str> = top.iter().map(CloudEntry::name).collect();
        assert_eq!(names, vec!["apps", "Docs", "Tools", "readme.md"], "folders first, sorted without case");
        match &top[2] {
            CloudEntry::Folder { path, .. } => assert_eq!(path, "Tools"),
            other => panic!("expected a folder, got {other:?}"),
        }

        // Inside Tools: the folder "sub" from tools/sub/deep.txt and the file run.exe, matched without case.
        let inside = children(&files, "Tools");
        let inside_names: Vec<&str> = inside.iter().map(CloudEntry::name).collect();
        assert_eq!(inside_names, vec!["sub", "run.exe"], "folders first; the case variant is the same folder");
        assert!(matches!(&inside[0], CloudEntry::Folder { path, .. } if path == "Tools/sub"));

        let lower = children(&files, "tools");
        let lower_names: Vec<&str> = lower.iter().map(CloudEntry::name).collect();
        assert_eq!(lower_names, inside_names, "a folder name matches whatever its case");
        assert!(children(&files, "missing").is_empty());
    }

    #[test]
    fn parent_dir_climbs_one_level() {
        assert_eq!(parent_dir("a/b/c"), "a/b");
        assert_eq!(parent_dir("a"), "");
        assert_eq!(parent_dir(""), "");
    }

    #[test]
    fn executable_check_uses_the_extension_without_case() {
        assert!(is_executable("setup.EXE"));
        assert!(is_executable("tools/run.ps1"));
        assert!(is_executable("shortcut.lnk"));
        assert!(!is_executable("report.docx"));
        assert!(!is_executable("exe"), "a name without an extension is not a program");
        assert!(!is_executable("archive.exe.txt"));
    }

    #[cfg(windows)]
    #[test]
    fn downloaded_file_carries_the_internet_zone_mark() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download.exe");
        std::fs::write(&path, b"MZ test bytes").unwrap();
        assert!(!is_marked_from_internet(&path));
        mark_from_internet(&path).unwrap();
        assert!(is_marked_from_internet(&path));
        assert_eq!(std::fs::read(&path).unwrap(), b"MZ test bytes", "the mark does not change the file bytes");
    }

    /// Times the listing on a large index. Run with `cargo test --lib timing_cloud_listing -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "timing only"]
    async fn timing_cloud_listing_on_a_large_index() {
        use crate::model::StorageObject;
        use turso::params;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("meta.turso"));
        store.init().await.unwrap();
        let conn = store.connect().await.unwrap();
        const FILES: usize = 2000;
        for i in 0..FILES {
            let file_id = format!("file-{i}");
            let path = format!("dir{}/file{i}.txt", i % 50);
            let current = format!("hash-{i}-2");
            conn.execute(
                "INSERT INTO resources(id,relative_path,current_hash,version_no,sensitive,deleted,updated_at) VALUES(?1,?2,?3,2,0,0,?4)",
                params![file_id.as_str(), path.as_str(), current.as_str(), "2026-12-27T00:00:00Z"],
            )
            .await
            .unwrap();
            for number in 1..=2i64 {
                let version_id = format!("v-{i}-{number}");
                let hash = format!("hash-{i}-{number}");
                conn.execute(
                    "INSERT INTO versions(id,file_id,number,content_hash,byte_size,sensitive,changed_sections_json,actor,reason,created_at) VALUES(?1,?2,?3,?4,10,0,'[]','test','',?5)",
                    params![version_id.as_str(), file_id.as_str(), number, hash.as_str(), "2026-12-27T00:00:00Z"],
                )
                .await
                .unwrap();
            }
            if i % 2 == 0 {
                store
                    .archive_record(&StorageObject {
                        content_hash: format!("hash-{i}-1"),
                        provider: "google_drive".into(),
                        provider_locator: format!("loc-{i}"),
                        encrypted: true,
                        verified_at: "2026-12-27T00:00:00Z".into(),
                    })
                    .await
                    .unwrap();
            }
        }
        let started = std::time::Instant::now();
        let files = collect(&store, "google_drive").await.unwrap();
        println!("cloud listing of {FILES} files: {} listed in {:?}", files.len(), started.elapsed());
        assert_eq!(files.len(), FILES / 2, "every even file has an archived first version");
    }
}
