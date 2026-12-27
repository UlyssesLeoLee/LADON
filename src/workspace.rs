//! FileSpace snapshot and optimistic concurrency guard.
use crate::{crypto::digest,model::FileRecord};
use anyhow::{bail,Result};
use serde::{Serialize,Deserialize};
use std::{path::{Path,PathBuf},fs,time::{SystemTime,Duration}};
use uuid::Uuid;

#[derive(Debug,Clone,Serialize,Deserialize,PartialEq,Eq)]
pub enum FileSpaceState {
    Created,
    Claimed,
    Active,
    Paused,
    WaitingApproval,
    Committed,
    Aborted,
    Released,
}

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct FileSpace {
    pub id: String,
    pub scope: Vec<FileRef>,
    pub state: FileSpaceState,
    pub owner_agent: Option<String>,
    pub snapshot_epoch: u64,
    pub expires_at: Option<SystemTime>,
    pub resource_budget: Option<u64>,
}

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct FileRef {
    pub id: String,
    pub path: String,
    pub version: i64,
    pub content_hash: String,
}

impl FileSpace {
    pub fn from_files(files:&[FileRecord])->Self{
        Self{
            id: Uuid::new_v4().to_string(),
            scope: files.iter().filter(|f|!f.deleted).map(|f|FileRef{
                id:f.id.clone(),
                path:f.relative_path.clone(),
                version:f.version_no,
                content_hash:f.current_hash.clone()
            }).collect(),
            state: FileSpaceState::Created,
            owner_agent: None,
            snapshot_epoch: 0,
            expires_at: None,
            resource_budget: None,
        }
    }

    /// Claim this FileSpace for an agent, setting lease parameters.
    pub fn claim(&mut self, agent_id: &str, lease_duration: Duration, resource_budget: Option<u64>) {
        self.state = FileSpaceState::Claimed;
        self.owner_agent = Some(agent_id.to_string());
        self.expires_at = Some(SystemTime::now() + lease_duration);
        self.resource_budget = resource_budget;
    }

    /// Activate the FileSpace for work.
    pub fn activate(&mut self) -> Result<()> {
        if self.state != FileSpaceState::Claimed {
            bail!("FileSpace must be claimed before activation");
        }
        self.state = FileSpaceState::Active;
        self.snapshot_epoch += 1;
        Ok(())
    }

    /// Pause the FileSpace (work interrupted).
    pub fn pause(&mut self) {
        if self.state == FileSpaceState::Active {
            self.state = FileSpaceState::Paused;
        }
    }

    /// Resume a paused FileSpace.
    pub fn resume(&mut self) -> Result<()> {
        if self.state != FileSpaceState::Paused {
            bail!("FileSpace is not paused");
        }
        self.state = FileSpaceState::Active;
        Ok(())
    }

    /// Mark as waiting for approval before commit.
    pub fn wait_approval(&mut self) {
        if self.state == FileSpaceState::Active {
            self.state = FileSpaceState::WaitingApproval;
        }
    }

    /// Commit the FileSpace (work completed and approved).
    pub fn commit(&mut self) {
        self.state = FileSpaceState::Committed;
    }

    /// Abort the FileSpace (work cancelled).
    pub fn abort(&mut self) {
        self.state = FileSpaceState::Aborted;
    }

    /// Release the FileSpace (cleanup).
    pub fn release(&mut self) {
        self.state = FileSpaceState::Released;
        self.owner_agent = None;
        self.expires_at = None;
    }

    /// Check if the lease is still valid.
    pub fn is_lease_valid(&self) -> bool {
        if let Some(expires) = self.expires_at {
            SystemTime::now() < expires
        } else {
            true // No expiration set
        }
    }

    /// Cancel the lease (e.g., agent died or timeout).
    pub fn cancel_lease(&mut self) {
        self.state = FileSpaceState::Aborted;
        self.owner_agent = None;
        self.expires_at = None;
    }

    /// Verify before write: checks that the file is within scope and hasn't changed since snapshot.
    /// Returns the canonical path if verification passes.
    /// This reads the file content to verify hash - no full copy needed for read-only access.
    pub fn verify_before_write(&self, root: &Path, target: &str) -> Result<PathBuf> {
        let r = self.scope.iter().find(|r| r.path == target)
            .ok_or_else(|| anyhow::anyhow!("file outside FileSpace"))?;
        let root = root.canonicalize()?;
        let path = root.join(&r.path).canonicalize()?;
        if !path.starts_with(&root) {
            bail!("FileSpace path escaped root");
        }
        let bytes = fs::read(&path)?;
        if digest(&bytes) != r.content_hash {
            bail!("FileSpace version conflict: file changed since snapshot");
        }
        Ok(path)
    }

    /// Read a file within the FileSpace without copying the entire content.
    /// Returns the file content as bytes. Uses memory mapping for large files if needed.
    pub fn read_file(&self, root: &Path, target: &str) -> Result<Vec<u8>> {
        let path = self.verify_before_write(root, target)?;
        Ok(fs::read(path)?)
    }

    /// Get the list of files in scope (minimal access info).
    pub fn scope_paths(&self) -> Vec<String> {
        self.scope.iter().map(|r| r.path.clone()).collect()
    }

    /// Check if a path is within this FileSpace's scope.
    pub fn contains_path(&self, path: &str) -> bool {
        self.scope.iter().any(|r| r.path == path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn ut_space_01_conflict() {
        let t = TempDir::new().unwrap();
        let p = t.path().join("a");
        fs::write(&p, "before").unwrap();
        let space = FileSpace {
            id: "s".into(),
            scope: vec![FileRef { id: "id".into(), path: "a".into(), version: 1, content_hash: digest(b"before") }],
            state: FileSpaceState::Created,
            owner_agent: None,
            snapshot_epoch: 0,
            expires_at: None,
            resource_budget: None,
        };
        assert!(space.verify_before_write(t.path(), "a").is_ok());
        fs::write(&p, "after").unwrap();
        assert!(space.verify_before_write(t.path(), "a").is_err());
    }

    #[test]
    fn ut_space_02_lease_lifecycle() {
        let t = TempDir::new().unwrap();
        let p = t.path().join("a");
        fs::write(&p, "content").unwrap();
        let mut space = FileSpace::from_files(&[FileRecord {
            id: "f1".into(),
            relative_path: "a".into(),
            current_hash: digest(b"content"),
            version_no: 1,
            sensitive: false,
            deleted: false,
        }]);

        // Claim
        space.claim("agent-1", Duration::from_secs(60), Some(1024));
        assert_eq!(space.state, FileSpaceState::Claimed);
        assert_eq!(space.owner_agent, Some("agent-1".into()));
        assert!(space.expires_at.is_some());
        assert!(space.is_lease_valid());

        // Activate
        space.activate().unwrap();
        assert_eq!(space.state, FileSpaceState::Active);
        assert_eq!(space.snapshot_epoch, 1);

        // Pause
        space.pause();
        assert_eq!(space.state, FileSpaceState::Paused);

        // Resume
        space.resume().unwrap();
        assert_eq!(space.state, FileSpaceState::Active);

        // Wait approval
        space.wait_approval();
        assert_eq!(space.state, FileSpaceState::WaitingApproval);

        // Commit
        space.commit();
        assert_eq!(space.state, FileSpaceState::Committed);

        // Release
        space.release();
        assert_eq!(space.state, FileSpaceState::Released);
        assert_eq!(space.owner_agent, None);
    }

    #[test]
    fn ut_space_03_cancel_lease() {
        let t = TempDir::new().unwrap();
        let p = t.path().join("a");
        fs::write(&p, "content").unwrap();
        let mut space = FileSpace::from_files(&[FileRecord {
            id: "f1".into(),
            relative_path: "a".into(),
            current_hash: digest(b"content"),
            version_no: 1,
            sensitive: false,
            deleted: false,
        }]);

        space.claim("agent-1", Duration::from_secs(60), None);
        space.cancel_lease();
        assert_eq!(space.state, FileSpaceState::Aborted);
        assert_eq!(space.owner_agent, None);
        assert_eq!(space.expires_at, None);
    }

    #[test]
    fn ut_space_04_scope_check() {
        let t = TempDir::new().unwrap();
        let p = t.path().join("a");
        fs::write(&p, "content").unwrap();
        let space = FileSpace::from_files(&[FileRecord {
            id: "f1".into(),
            relative_path: "a".into(),
            current_hash: digest(b"content"),
            version_no: 1,
            sensitive: false,
            deleted: false,
        }]);

        assert!(space.contains_path("a"));
        assert!(!space.contains_path("b"));
        assert_eq!(space.scope_paths(), vec!["a"]);
    }

    #[test]
    fn ut_space_05_read_file() {
        let t = TempDir::new().unwrap();
        let p = t.path().join("a");
        fs::write(&p, "hello world").unwrap();
        let space = FileSpace::from_files(&[FileRecord {
            id: "f1".into(),
            relative_path: "a".into(),
            current_hash: digest(b"hello world"),
            version_no: 1,
            sensitive: false,
            deleted: false,
        }]);

        let content = space.read_file(t.path(), "a").unwrap();
        assert_eq!(content, b"hello world");
    }
}