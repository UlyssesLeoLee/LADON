//! Rules-based fallback + OpenAI-compatible chat endpoint, no fake vector output.
//! Extended with incremental tagging and human protection for REQ-032/REQ-033.
use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::time::Duration;
use turso::params;
use url::Url;

/// Upper bound for one chat request, so a silent endpoint cannot block tag-folder runs forever.
const AI_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Largest chat response body that is buffered before parsing; larger bodies are rejected.
const AI_RESPONSE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Tag metadata stored alongside each tag.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TagMeta {
    /// Source of the tag: "heuristic", "ai+rules", "human", "rule-described"
    pub source: String,
    /// Version of the rule set that produced this tag
    pub rule_version: String,
    /// Content hash when the tag was applied (for incremental detection)
    pub content_hash: String,
    /// Whether this tag was manually locked by a human
    pub locked: bool,
    /// When the tag was created
    pub created_at: String,
    /// When the tag was last updated
    pub updated_at: String,
}

/// A tag with its metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TagWithMeta {
    pub tag: String,
    pub meta: TagMeta,
}

impl TagWithMeta {
    pub fn new(tag: String, source: &str, rule_version: &str, content_hash: &str, locked: bool) -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            tag,
            meta: TagMeta {
                source: source.to_string(),
                rule_version: rule_version.to_string(),
                content_hash: content_hash.to_string(),
                locked,
                created_at: now.clone(),
                updated_at: now,
            },
        }
    }
}

/// Heuristic tag rules: (label, keywords)
const HEURISTIC_RULES: &[(&str, &[&str])] = &[
    ("requirements", &["要件定義", "requirement", "requirements", "需求"]),
    ("basic-design", &["基本設計", "architecture", "基本设计", "概要设计"]),
    ("detailed-design", &["詳細設計", "detailed design", "详细设计", "仕様"]),
    ("unit-test", &["単体テスト", "unit test", "ut-", "単体"]),
    ("integration-test", &["結合テスト", "integration test", "it-"]),
    ("system-test", &["システムテスト", "system test", "st-"]),
    ("rust", &[".rs", "rust", "cargo"]),
    ("nema", &[".nema", "node-edge", "5w1h", "nema"]),
];

pub fn heuristic_tags(path: &str, text: &str) -> Vec<String> {
    let q = format!("{} {}", path, text).to_lowercase();
    let mut out = Vec::new();
    for (label, keys) in HEURISTIC_RULES {
        if keys.iter().any(|k| q.contains(k)) {
            out.push(label.to_string());
        }
    }
    out
}

pub fn local_endpoint(endpoint: &str) -> Result<bool> {
    let url = Url::parse(endpoint)?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("http(s) endpoint only");
    }
    let host = url.host_str().unwrap_or_default();
    Ok(matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]"))
}

pub async fn ai_tags(endpoint: &str, model: &str, description: &str, filename: &str, preview: &str) -> Result<Vec<String>> {
    ai_tags_with_timeout(endpoint, model, description, filename, preview, AI_REQUEST_TIMEOUT).await
}

/// `ai_tags` with an explicit time budget for the whole request. Callers use `ai_tags`; this entry point exists for tests.
#[doc(hidden)]
pub async fn ai_tags_with_timeout(
    endpoint: &str,
    model: &str,
    description: &str,
    filename: &str,
    preview: &str,
    timeout: Duration,
) -> Result<Vec<String>> {
    let remote = !local_endpoint(endpoint)?;
    if remote && !endpoint.starts_with("https://") {
        bail!("remote AI requires https");
    }
    let mut builder = reqwest::Client::builder().timeout(timeout).redirect(reqwest::redirect::Policy::none());
    // Loopback traffic must not follow HTTP(S)_PROXY or ALL_PROXY, or the excluded-file preview would leave the machine.
    if !remote {
        builder = builder.no_proxy();
    }
    let client = builder.build()?;
    let mut req = client.post(endpoint).json(&json!({
        "model": model,
        "temperature": 0,
        "messages": [
            {"role": "system", "content": "Return a JSON array of 1-8 short lowercase tags, and nothing else. Do not include secrets."},
            {"role": "user", "content": format!("Rule: {description}\nFilename: {filename}\nContent preview:\n{}", preview.chars().take(6000).collect::<String>())}
        ]
    }));
    if let Ok(key) = std::env::var("LADON_AI_API_KEY") {
        req = req.bearer_auth(key);
    }
    let reply = req.send().await?;
    if reply.status().is_redirection() {
        bail!("AI endpoint answered with HTTP {}; redirects are not followed", reply.status());
    }
    let response = read_capped_json(reply.error_for_status()?).await?;
    let body = response.pointer("/choices/0/message/content").and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing chat content"))?;
    let clean = body.trim().trim_start_matches("```json").trim_start_matches("```").trim_end_matches("```").trim();
    let tags: Vec<String> = serde_json::from_str(clean).map_err(|_| anyhow!("AI response was not a JSON tag array"))?;
    Ok(tags.into_iter().filter(|t| !t.trim().is_empty() && t.len() <= 80).take(8).collect())
}

/// Reads a response body in chunks and parses it as JSON, failing once it exceeds `max_bytes`.
async fn read_capped_json(mut response: reqwest::Response) -> Result<Value> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > AI_RESPONSE_MAX_BYTES {
            bail!("AI response exceeds {AI_RESPONSE_MAX_BYTES} bytes");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&body)?)
}

/// Options for tag_folder_incremental.
#[derive(Debug, Clone)]
pub struct TagFolderOptions<'a> {
    pub presets: &'a str,
    pub description: &'a str,
    pub endpoint: Option<&'a str>,
    pub model: Option<&'a str>,
    pub recursive: bool,
    /// Only re-tag files whose content or rules have changed (REQ-033)
    pub incremental: bool,
    /// Respect human-locked tags (REQ-033)
    pub respect_locks: bool,
}

/// Result of tagging a single file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagFileResult {
    pub relative_path: String,
    pub tags_added: Vec<String>,
    pub tags_preserved: Vec<String>,
    pub tags_skipped_locked: Vec<String>,
    pub content_changed: bool,
    pub rules_changed: bool,
}

/// Extended tag information for a file (includes metadata).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTagsWithMeta {
    pub file_id: String,
    pub relative_path: String,
    pub tags: Vec<TagWithMeta>,
    pub current_content_hash: String,
    pub current_rule_version: String,
}

/// Tag a folder incrementally, respecting human locks and reusing unchanged tags (REQ-032, REQ-033).
pub async fn tag_folder_incremental(
    engine: &crate::engine::Engine,
    options: &TagFolderOptions<'_>,
    incremental: bool,
    respect_locks: bool,
) -> Result<usize> {
    engine.refresh_policy_if_stale()?;
    let mut count = 0;
    let depth = if options.recursive { 32 } else { 1 };
    let walker = walkdir::WalkDir::new(&engine.root)
        .max_depth(depth)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0 || !matches!(e.file_name().to_str(), Some(".ladon" | ".git"))
        })
        .filter_map(std::result::Result::ok);

    for entry in walker {
        if !entry.file_type().is_file() {
            continue;
        }
        if entry
            .path()
            .components()
            .any(|s| s.as_os_str() == ".git" || s.as_os_str() == ".ladon")
            || entry.file_name().eq_ignore_ascii_case(".LADONignore")
        {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(&engine.root)?
            .to_string_lossy()
            .replace('\\', "/");
        let Some(file) = engine.store.find_path(&rel).await? else {
            continue;
        };

        // Read file content
        let mut buf = Vec::new();
        let mut handle = std::fs::File::open(entry.path())?;
        handle.take(16384).read_to_end(&mut buf)?;
        let content = String::from_utf8_lossy(&buf);
        let content_hash = crate::crypto::digest(content.as_bytes());

        // Get existing tags with metadata
        let existing_tags = engine.store.tags_with_meta(&file.id).await?;

        // Check if content or rules changed
        let content_changed = existing_tags.iter().all(|t| t.meta.content_hash != content_hash);
        let rules_changed = existing_tags.iter().all(|t| t.meta.rule_version != options.presets);

        // If incremental and nothing changed, skip AI tagging but preserve existing tags
        if incremental && !content_changed && !rules_changed && !existing_tags.is_empty() {
            // Preserve all existing tags (including locked ones)
            let preserved: Vec<TagWithMeta> = existing_tags.iter().cloned().collect();
            engine.store.set_tags_with_meta(&file.id, &preserved, "heuristic", options.presets, &content_hash).await?;
            count += 1;
            continue;
        }

        // Compute new heuristic tags
        let mut new_tags = heuristic_tags(&rel, &content);

        // AI tagging if endpoint and model provided
        if let (Some(url), Some(model)) = (options.endpoint, options.model) {
            // Check if file is allowed for remote AI
            let allowed = engine.remote_read_allowed(&file).await?;
            if !allowed && !local_endpoint(url)? {
                eprintln!("skipped remote AI tagging for excluded file: {}", rel);
            } else {
                let description = format!("{}; dimensions: {}", options.description, options.presets);
                let ai_tags = ai_tags(url, model, &description, &rel, &content).await?;
                new_tags.extend(ai_tags);
            }
        }

        if !options.description.is_empty() {
            new_tags.push("rule-described".into());
        }

        new_tags.sort();
        new_tags.dedup();

        // Merge with existing tags, respecting locks
        let (merged_tags, _tags_preserved) = merge_tags_with_locks(
            &existing_tags,
            &new_tags,
            options.presets,
            &content_hash,
            respect_locks,
        )?;

        if !merged_tags.is_empty() {
            let source = if options.endpoint.is_some() && options.model.is_some() {
                "ai+rules"
            } else {
                "heuristic"
            };
            engine.store.set_tags_with_meta(&file.id, &merged_tags, source, options.presets, &content_hash).await?;
            count += 1;
        }
    }
    Ok(count)
}

/// Get tags with metadata for a file.
async fn get_tags_with_meta(store: &crate::store::Store, file_id: &str) -> Result<FileTagsWithMeta> {
    let conn = store.connect().await?;
    let mut rows = conn
        .query(
            "SELECT tag, source, rule_version, content_hash, locked, created_at, updated_at FROM file_tags WHERE file_id = ?1 ORDER BY tag",
            [file_id],
        )
        .await?;
    let mut tags = Vec::new();
    while let Some(row) = rows.next().await? {
        tags.push(TagWithMeta {
            tag: row.get(0)?,
            meta: TagMeta {
                source: row.get(1)?,
                rule_version: row.get(2)?,
                content_hash: row.get(3)?,
                locked: row.get::<i64>(4)? != 0,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            },
        });
    }
    // Get current rule version and content hash from the latest version
    let current_content_hash = if let Some(version) = store.latest_version(file_id).await? {
        version.content_hash
    } else {
        String::new()
    };
    Ok(FileTagsWithMeta {
        file_id: file_id.to_string(),
        relative_path: String::new(), // Will be filled by caller if needed
        tags,
        current_content_hash,
        current_rule_version: String::new(), // Simplified; in practice would track rule version
    })
}

/// Merge new tags with existing tags, preserving locked tags (REQ-033).
fn merge_tags_with_locks(
    existing: &[TagWithMeta],
    new_tags: &[String],
    rule_version: &str,
    content_hash: &str,
    respect_locks: bool,
) -> Result<(Vec<TagWithMeta>, Vec<String>)> {
    let mut merged = Vec::new();
    let mut preserved = Vec::new();

    // First, add all locked existing tags (they cannot be removed)
    for existing_tag in existing {
        if respect_locks && existing_tag.meta.locked {
            merged.push(existing_tag.clone());
            preserved.push(existing_tag.tag.clone());
            continue;
        }
        // Non-locked tags will be replaced by new tags if present
        if new_tags.contains(&existing_tag.tag) {
            // Tag exists in new set - update metadata
            merged.push(TagWithMeta {
                tag: existing_tag.tag.clone(),
                meta: TagMeta {
                    source: existing_tag.meta.source.clone(),
                    rule_version: rule_version.to_string(),
                    content_hash: content_hash.to_string(),
                    locked: existing_tag.meta.locked,
                    created_at: existing_tag.meta.created_at.clone(),
                    updated_at: Utc::now().to_rfc3339(),
                },
            });
            preserved.push(existing_tag.tag.clone());
        } else {
            // Tag not in new set - drop it (unless locked, handled above)
        }
    }

    // Add new tags that weren't in existing
    for new_tag in new_tags {
        if !existing.iter().any(|e| e.tag == *new_tag) {
            merged.push(TagWithMeta::new(new_tag.clone(), "heuristic", rule_version, content_hash, false));
        }
    }

    // Sort by tag name for consistency
    merged.sort_by(|a, b| a.tag.cmp(&b.tag));

    Ok((merged, preserved))
}

/// Lock or unlock a tag for a file (human protection).
pub async fn lock_tag(store: &crate::store::Store, file_id: &str, tag: &str, locked: bool) -> Result<()> {
    let conn = store.connect().await?;
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "UPDATE file_tags SET locked = ?1, updated_at = ?2 WHERE file_id = ?3 AND tag = ?4",
        params![if locked { 1i64 } else { 0i64 }, now.as_str(), file_id, tag],
    )
    .await?;
    Ok(())
}

/// Get locked status of tags for a file.
pub async fn get_tag_locks(store: &crate::store::Store, file_id: &str) -> Result<HashMap<String, bool>> {
    use std::collections::HashMap;
    let conn = store.connect().await?;
    let mut rows = conn.query("SELECT tag, locked FROM file_tags WHERE file_id = ?1", params![file_id]).await?;
    let mut locks = HashMap::new();
    while let Some(row) = rows.next().await? {
        locks.insert(row.get::<String>(0)?, row.get::<i64>(1)? != 0);
    }
    Ok(locks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn ut_tag_01_heuristic() {
        assert!(heuristic_tags("requirements.md", "要件定義").contains(&"requirements".into()));
    }

    #[test]
    fn ut_tag_02_localhost() {
        assert!(local_endpoint("http://localhost:11434/v1/chat/completions").unwrap());
        assert!(!local_endpoint("https://api.openai.com/v1/chat/completions").unwrap());
    }

    #[test]
    fn ut_tag_03_heuristic_multiple_matches() {
        let tags = heuristic_tags("src/main.rs", "fn main() { println!(\"hello\"); }");
        assert!(tags.contains(&"rust".to_string()));
    }

    #[test]
    fn ut_tag_04_heuristic_case_insensitive() {
        let tags = heuristic_tags("REQUIREMENTS.md", "REQUIREMENT SPEC");
        assert!(tags.contains(&"requirements".to_string()));
    }

    #[test]
    fn ut_tag_05_heuristic_no_matches() {
        let tags = heuristic_tags("random.txt", "no keywords here");
        assert!(tags.is_empty());
    }

    #[test]
    fn ut_tag_06_heuristic_nema() {
        let tags = heuristic_tags("spec.nema", "node-edge 5w1h");
        assert!(tags.contains(&"nema".to_string()));
    }

    #[test]
    fn ut_tag_07_local_endpoint_ipv6() {
        assert!(local_endpoint("http://[::1]:11434/v1/chat/completions").unwrap());
        assert!(local_endpoint("http://127.0.0.1:11434/v1/chat/completions").unwrap());
    }

    #[test]
    fn ut_tag_08_local_endpoint_rejects_non_http() {
        assert!(local_endpoint("ws://localhost:11434").is_err());
        assert!(local_endpoint("ftp://localhost:21").is_err());
    }

    #[test]
    fn test_tag_meta_creation() {
        let tag = TagWithMeta::new("test".into(), "heuristic", "v1", "abc123", false);
        assert_eq!(tag.tag, "test");
        assert_eq!(tag.meta.source, "heuristic");
        assert_eq!(tag.meta.rule_version, "v1");
        assert_eq!(tag.meta.content_hash, "abc123");
        assert!(!tag.meta.locked);
    }

    #[test]
    fn test_merge_tags_preserves_locked() {
        let existing = vec![
            TagWithMeta::new("locked-tag".into(), "human", "v1", "hash1", true),
            TagWithMeta::new("unlocked-tag".into(), "heuristic", "v1", "hash1", false),
        ];
        let new_tags = vec!["new-tag".to_string(), "unlocked-tag".to_string()];
        let (merged, preserved) = merge_tags_with_locks(&existing, &new_tags, "v2", "hash2", true).unwrap();

        assert_eq!(merged.len(), 3);
        assert!(merged.iter().any(|t| t.tag == "locked-tag" && t.meta.locked));
        assert!(merged.iter().any(|t| t.tag == "unlocked-tag" && !t.meta.locked));
        assert!(merged.iter().any(|t| t.tag == "new-tag" && !t.meta.locked));
        assert!(preserved.contains(&"locked-tag".to_string()));
        assert!(preserved.contains(&"unlocked-tag".to_string()));
    }

    #[test]
    fn test_merge_tags_drops_unlocked_not_in_new() {
        let existing = vec![
            TagWithMeta::new("old-tag".into(), "heuristic", "v1", "hash1", false),
        ];
        let new_tags = vec!["new-tag".to_string()];
        let (merged, _preserved) = merge_tags_with_locks(&existing, &new_tags, "v2", "hash2", true).unwrap();

        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].tag, "new-tag");
    }
}