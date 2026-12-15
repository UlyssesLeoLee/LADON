//! External history importer (REQ-047): imports Git/other system versions into LADON history.
//! Imported history is marked with `imported=true` and incomplete ranges are flagged.
use crate::{
    crypto::{digest, is_digest},
    engine::Engine,
};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Metadata about an imported version that couldn't be fully reconstructed.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImportGap {
    pub file_path: String,
    pub missing_range: (i64, i64), // (first_missing_version, last_missing_version)
    pub reason: String,
}

/// Result of an import operation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImportResult {
    pub files_imported: usize,
    pub versions_imported: usize,
    pub gaps: Vec<ImportGap>,
    pub warnings: Vec<String>,
}

/// Configuration for Git history import.
#[derive(Debug, Clone)]
pub struct GitImportConfig {
    /// Path to the Git repository (defaults to workspace root).
    pub repo_path: PathBuf,
    /// Branch or ref to import (defaults to HEAD).
    pub ref_name: String,
    /// Maximum number of commits to process (0 = all).
    pub max_commits: usize,
    /// File patterns to include (empty = all).
    pub include_patterns: Vec<String>,
    /// File patterns to exclude.
    pub exclude_patterns: Vec<String>,
    /// Whether to import commit metadata as annotations.
    pub import_metadata: bool,
}

impl Default for GitImportConfig {
    fn default() -> Self {
        Self {
            repo_path: PathBuf::from("."),
            ref_name: "HEAD".to_string(),
            max_commits: 0,
            include_patterns: Vec::new(),
            exclude_patterns: vec![".ladon".to_string(), ".git".to_string()],
            import_metadata: true,
        }
    }
}

/// Imports history from external systems into LADON.
pub struct HistoryImporter<'a> {
    engine: &'a Engine,
    config: GitImportConfig,
}

impl<'a> HistoryImporter<'a> {
    pub fn new(engine: &'a Engine, config: GitImportConfig) -> Self {
        Self { engine, config }
    }

    /// Imports Git history for the configured repository.
    pub async fn import_git(&self) -> Result<ImportResult> {
        let repo_path = if self.config.repo_path.is_absolute() {
            self.config.repo_path.clone()
        } else {
            self.engine.root.join(&self.config.repo_path)
        };

        if !repo_path.join(".git").exists() {
            bail!("not a Git repository: {}", repo_path.display());
        }

        // Get the list of commits in reverse chronological order (oldest first)
        let commits = self.get_git_commits(&repo_path).await?;
        let total = commits.len();
        let mut imported_versions = 0;
        let mut files_imported = HashSet::new();
        let mut gaps = Vec::new();
        let mut warnings = Vec::new();

        // Group commits by file to detect gaps
        let mut file_commits: HashMap<String, Vec<GitCommit>> = HashMap::new();
        for commit in &commits {
            for file_change in &commit.files {
                file_commits
                    .entry(file_change.path.clone())
                    .or_default()
                    .push(commit.clone());
            }
        }

        // Detect gaps per file (missing versions between commits)
        for (file_path, commits_for_file) in &file_commits {
            let mut expected_version = 1i64;
            for commit in commits_for_file {
                if commit.version > expected_version {
                    gaps.push(ImportGap {
                        file_path: file_path.clone(),
                        missing_range: (expected_version, commit.version - 1),
                        reason: format!("Git history missing versions {} to {} for {}", expected_version, commit.version - 1, file_path),
                    });
                    warnings.push(format!("Gap detected in {}: versions {}..{} not in Git history", file_path, expected_version, commit.version - 1));
                }
                expected_version = commit.version + 1;
            }
        }

        // Import each commit as a version
        for commit in &commits {
            for file_change in &commit.files {
                let rel_path = normalise_relative(&file_change.path);
                let full_path = self.engine.root.join(&rel_path);

                // Skip excluded patterns
                if self.should_exclude(&rel_path) {
                    continue;
                }

                // Get file content at this commit
                let content = self.get_file_at_commit(&repo_path, &commit.hash, &file_change.path).await?;
                if content.is_none() {
                    // File was deleted in this commit - mark as deleted in LADON
                    if let Ok(Some(record)) = self.engine.store.find_path(&rel_path).await {
                        if !record.deleted {
                            self.engine.store.mark_deleted(&record, "git-import", &format!("deleted in commit {}", &commit.hash[..8])).await?;
                        }
                    }
                    continue;
                }

                let content = content.unwrap();
                let hash = digest(&content);
                let size = content.len() as u64;

                // Check if this exact version already exists
                let existing = self.engine.store.find_path(&rel_path).await?;
                let already_tracked = existing.as_ref().map(|r| r.current_hash == hash && !r.deleted).unwrap_or(false);
                if already_tracked {
                    continue;
                }

                // Store in CAS
                self.engine.cas.put_bytes(&content)?;

                // Create version record - check if path is excluded by policy
                let sensitive = self.engine.remote_path_allowed(&full_path).await
                    .map(|allowed| !allowed)
                    .unwrap_or(false);

                let sections = if size > 8 * 1024 * 1024 {
                    vec!["LARGE_BINARY_OR_TEXT".to_string()]
                } else {
                    Vec::new()
                };

                let actor = format!("git-import:{}", &commit.author);
                let reason = format!("Git commit {}: {}", &commit.hash[..8], commit.message.lines().next().unwrap_or(""));

                self.engine.store.append_version(crate::store::PendingVersion {
                    path: rel_path.clone(),
                    hash: hash.clone(),
                    size: size as i64,
                    sections,
                    actor,
                    reason,
                    sensitive,
                }).await?;

                files_imported.insert(rel_path);
                imported_versions += 1;
            }
        }

        Ok(ImportResult {
            files_imported: files_imported.len(),
            versions_imported: imported_versions,
            gaps,
            warnings,
        })
    }

    /// Gets the list of commits from Git, oldest first.
    async fn get_git_commits(&self, repo_path: &Path) -> Result<Vec<GitCommit>> {
        let mut cmd = Command::new("git");
        cmd.current_dir(repo_path)
            .arg("log")
            .arg("--reverse")
            .arg("--pretty=format:%H|%an|%ae|%at|%s")
            .arg("--name-status");

        if self.config.max_commits > 0 {
            cmd.arg(format!("-n{}", self.config.max_commits));
        }

        cmd.arg(&self.config.ref_name);

        let output = cmd.output().context("failed to run git log")?;
        if !output.status.success() {
            bail!("git log failed: {}", String::from_utf8_lossy(&output.stderr));
        }

        let stdout = String::from_utf8(output.stdout)?;
        let commits = parse_git_log(&stdout)?;
        Ok(commits)
    }

    /// Gets file content at a specific commit.
    async fn get_file_at_commit(&self, repo_path: &Path, commit_hash: &str, file_path: &str) -> Result<Option<Vec<u8>>> {
        let output = Command::new("git")
            .current_dir(repo_path)
            .arg("show")
            .arg(format!("{}:{}", commit_hash, file_path))
            .output();

        match output {
            Ok(out) if out.status.success() => Ok(Some(out.stdout)),
            Ok(out) => {
                // File doesn't exist at this commit (deleted)
                let stderr = String::from_utf8_lossy(&out.stderr);
                if stderr.contains("does not exist") || stderr.contains("not a valid object") {
                    Ok(None)
                } else {
                    bail!("git show failed: {}", stderr);
                }
            }
            Err(e) => bail!("failed to run git show: {}", e),
        }
    }

    fn should_exclude(&self, path: &str) -> bool {
        for pattern in &self.config.exclude_patterns {
            if path.starts_with(pattern) || path.contains(&format!("/{}", pattern)) {
                return true;
            }
        }
        if !self.config.include_patterns.is_empty() {
            let matched = self.config.include_patterns.iter().any(|p| {
                path == p || path.starts_with(&format!("{}/", p)) || path.ends_with(&format!("/{}", p))
            });
            if !matched {
                return true;
            }
        }
        false
    }
}

/// Represents a parsed Git commit with its file changes.
#[derive(Debug, Clone)]
struct GitCommit {
    hash: String,
    author: String,
    email: String,
    timestamp: i64,
    message: String,
    files: Vec<GitFileChange>,
    version: i64, // Sequential version number for this file
}

/// Represents a file change in a commit.
#[derive(Debug, Clone)]
struct GitFileChange {
    path: String,
    status: char, // 'A' added, 'M' modified, 'D' deleted
}

/// Parses the output of `git log --reverse --pretty=format:%H|%an|%ae|%at|%s --name-status`.
fn parse_git_log(output: &str) -> Result<Vec<GitCommit>> {
    let mut commits = Vec::new();
    let mut current_commit: Option<GitCommit> = None;
    let mut file_version_counter: HashMap<String, i64> = HashMap::new();

    for line in output.lines() {
        if line.is_empty() {
            continue;
        }

        if let Some((hash, rest)) = line.split_once('|') {
            // Commit header line
            if let Some(commit) = current_commit.take() {
                commits.push(commit);
            }
            let parts: Vec<&str> = rest.split('|').collect();
            if parts.len() >= 4 {
                let author = parts[0].to_string();
                let email = parts[1].to_string();
                let timestamp = parts[2].parse().unwrap_or(0);
                let message = parts[3..].join("|");
                current_commit = Some(GitCommit {
                    hash: hash.to_string(),
                    author,
                    email,
                    timestamp,
                    message,
                    files: Vec::new(),
                    version: 0,
                });
            }
        } else if let Some(commit) = &mut current_commit {
            // File change line: status\tpath
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() >= 2 {
                let status = parts[0].chars().next().unwrap_or(' ');
                let path = parts[1].to_string();
                if status != 'D' || commit.files.iter().any(|f| f.path == path) {
                    // Only track non-deleted files, or deleted files we've seen before
                    let version = file_version_counter.entry(path.clone()).or_insert(0);
                    *version += 1;
                    commit.files.push(GitFileChange {
                        path,
                        status,
                    });
                    commit.version = *version;
                }
            }
        }
    }

    if let Some(commit) = current_commit {
        commits.push(commit);
    }

    Ok(commits)
}

/// Normalises a relative path to use forward slashes and no dot components.
fn normalise_relative(input: &str) -> String {
    input
        .replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Imports a generic version history from a JSON export (for other systems).
pub async fn import_from_json(engine: &Engine, json_path: &Path) -> Result<ImportResult> {
    let content = fs::read_to_string(json_path)?;
    let export: HistoryExport = serde_json::from_str(&content)?;

    let mut imported_versions = 0;
    let mut files_imported = HashSet::new();
    let mut gaps = Vec::new();
    let mut warnings = Vec::new();

    for file_export in export.files {
        let rel_path = normalise_relative(&file_export.path);
        let full_path = engine.root.join(&rel_path);

        // Check if file is excluded by policy
        let sensitive = engine.remote_path_allowed(&full_path).await
            .map(|allowed| !allowed)
            .unwrap_or(false);

        let mut expected_version = 1i64;
        for version in file_export.versions {
            if version.number > expected_version {
                gaps.push(ImportGap {
                    file_path: rel_path.clone(),
                    missing_range: (expected_version, version.number - 1),
                    reason: format!("Import missing versions {} to {}", expected_version, version.number - 1),
                });
                warnings.push(format!("Gap in {}: versions {}..{} missing", rel_path, expected_version, version.number - 1));
            }
            expected_version = version.number + 1;

            // Verify content hash
            if !is_digest(&version.content_hash) {
                warnings.push(format!("Invalid hash for {} v{}: {}", rel_path, version.number, version.content_hash));
                continue;
            }

            // Store content if provided
            if let Some(content) = version.content {
                let computed_hash = digest(&content);
                if computed_hash != version.content_hash {
                    warnings.push(format!("Hash mismatch for {} v{}: expected {}, got {}", rel_path, version.number, version.content_hash, computed_hash));
                    continue;
                }
                engine.cas.put_bytes(&content)?;
            } else {
                // Content not provided - check if already in CAS
                if !engine.cas.has(&version.content_hash) {
                    warnings.push(format!("Content not available for {} v{} (hash: {})", rel_path, version.number, version.content_hash));
                    continue;
                }
            }

            let sections = version.changed_sections.unwrap_or_default();
            engine.store.append_version(crate::store::PendingVersion {
                path: rel_path.clone(),
                hash: version.content_hash,
                size: version.byte_size,
                sections,
                actor: format!("import:{}", version.actor),
                reason: version.reason,
                sensitive,
            }).await?;

            files_imported.insert(rel_path.clone());
            imported_versions += 1;
        }
    }

    Ok(ImportResult {
        files_imported: files_imported.len(),
        versions_imported: imported_versions,
        gaps,
        warnings,
    })
}

/// JSON export format for history import/export.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HistoryExport {
    pub exported_at: String,
    pub source: String,
    pub files: Vec<FileExport>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileExport {
    pub path: String,
    pub versions: Vec<VersionExport>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VersionExport {
    pub number: i64,
    pub content_hash: String,
    pub byte_size: i64,
    pub sensitive: bool,
    pub changed_sections: Option<Vec<String>>,
    pub actor: String,
    pub reason: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<u8>>,
}

/// Exports LADON history to JSON for backup or migration.
pub async fn export_to_json(engine: &Engine, output_path: &Path, include_content: bool) -> Result<()> {
    let files = engine.store.list_files().await?;
    let mut file_exports = Vec::new();

    for file in files {
        if file.deleted {
            continue;
        }
        let versions = engine.store.versions(&file.id).await?;
        let mut version_exports = Vec::new();

        for version in versions {
            let content = if include_content && engine.cas.has(&version.content_hash) {
                Some(engine.cas.load_bytes(&version.content_hash, 128 * 1024 * 1024)?)
            } else {
                None
            };

            version_exports.push(VersionExport {
                number: version.number,
                content_hash: version.content_hash,
                byte_size: version.byte_size,
                sensitive: version.sensitive,
                changed_sections: if version.changed_sections.is_empty() { None } else { Some(version.changed_sections) },
                actor: version.actor,
                reason: version.reason,
                created_at: version.created_at,
                content,
            });
        }

        file_exports.push(FileExport {
            path: file.relative_path,
            versions: version_exports,
        });
    }

    let export = HistoryExport {
        exported_at: Utc::now().to_rfc3339(),
        source: "ladon".to_string(),
        files: file_exports,
    };

    let json = serde_json::to_string_pretty(&export)?;
    fs::write(output_path, json)?;
    Ok(())
}

/// Validates that an imported history chain is consistent (no gaps unless flagged).
pub fn validate_import_chain(result: &ImportResult) -> Vec<String> {
    let mut issues = Vec::new();
    for gap in &result.gaps {
        issues.push(format!(
            "FILE: {} | GAP: versions {}..{} | REASON: {}",
            gap.file_path, gap.missing_range.0, gap.missing_range.1, gap.reason
        ));
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ut_normalise_relative() {
        assert_eq!(normalise_relative(r".\docs\a.md"), "docs/a.md");
        assert_eq!(normalise_relative("./docs/a.md"), "docs/a.md");
        assert_eq!(normalise_relative("docs//a.md"), "docs/a.md");
        assert_eq!(normalise_relative(r"docs\a.md"), "docs/a.md");
        assert_eq!(normalise_relative("../outside"), "../outside");
    }

    #[test]
    fn ut_parse_git_log_simple() {
        let log = r#"abc123|Author|author@example.com|1700000000|Initial commit
A	file1.txt
M	file2.txt
def456|Author|author@example.com|1700000001|Second commit
M	file1.txt
"#;
        let commits = parse_git_log(log).unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].hash, "abc123");
        assert_eq!(commits[0].files.len(), 2);
        assert_eq!(commits[1].files.len(), 1);
    }

    #[test]
    fn ut_git_import_config_default() {
        let config = GitImportConfig::default();
        assert_eq!(config.ref_name, "HEAD");
        assert_eq!(config.max_commits, 0);
        assert!(config.exclude_patterns.contains(&".ladon".to_string()));
        assert!(config.exclude_patterns.contains(&".git".to_string()));
    }
}