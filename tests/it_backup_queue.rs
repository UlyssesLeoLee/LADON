//! Offline backup queue of `engine::Engine`: `enqueue_backup`, `process_backup_queue` and
//! `retry_failed_backups`.
//!
//! This file holds a single test on purpose: it sets the process-wide variables
//! `LADON_ARCHIVE_KEY_HEX` and `LADON_MAX_PENDING_BYTES`, and each integration test file runs
//! in its own process, so the variables cannot race with any other test.
use anyhow::{bail, Result};
use async_trait::async_trait;
use ladon_explorer::{
    engine::Engine,
    provider::{FilesystemProvider, StorageProvider},
    store::{BackupJobState, MAX_BACKUP_ATTEMPTS},
};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

/// Fixed 32-byte virtual test key (64 hex digits). Never a documented example key.
const TEST_KEY: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";

/// A provider whose every call fails.
struct DownProvider;

#[async_trait]
impl StorageProvider for DownProvider {
    fn name(&self) -> &str {
        "down"
    }
    async fn put(&self, _hash: &str, _encrypted: &[u8]) -> Result<String> {
        bail!("provider unreachable")
    }
    async fn get(&self, _locator: &str) -> Result<Vec<u8>> {
        bail!("provider unreachable")
    }
    async fn delete(&self, _locator: &str) -> Result<()> {
        bail!("provider unreachable")
    }
}

/// A filesystem provider whose uploads fail while `up` is false.
struct FlakyProvider {
    inner: FilesystemProvider,
    up: AtomicBool,
}

#[async_trait]
impl StorageProvider for FlakyProvider {
    fn name(&self) -> &str {
        self.inner.name()
    }
    async fn put(&self, hash: &str, encrypted: &[u8]) -> Result<String> {
        if !self.up.load(Ordering::SeqCst) {
            bail!("provider offline");
        }
        self.inner.put(hash, encrypted).await
    }
    async fn get(&self, locator: &str) -> Result<Vec<u8>> {
        self.inner.get(locator).await
    }
    async fn delete(&self, locator: &str) -> Result<()> {
        self.inner.delete(locator).await
    }
}

async fn capture(e: &Engine, root: &Path, name: &str, text: &str) -> String {
    let path = root.join(name);
    fs::write(&path, text).unwrap();
    e.capture(&path, "human", "test").await.unwrap().version_id.unwrap()
}

async fn job_state(e: &Engine, id: &str) -> (BackupJobState, i64, String) {
    let job = e.store.backup_job(id).await.unwrap().expect("job recorded");
    (job.state, job.attempt, job.last_error)
}

#[tokio::test]
async fn tc_backup_queue_lifecycle() {
    std::env::set_var("LADON_ARCHIVE_KEY_HEX", TEST_KEY);
    std::env::remove_var("LADON_MAX_PENDING_BYTES");
    let tmp = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let e = Engine::init(tmp.path()).await.unwrap();

    // A permanently failing provider: each pass tries each job once and ends; the job is
    // abandoned at the attempt cap and never selected again.
    let doomed = capture(&e, tmp.path(), "doomed.md", "# Doomed\n").await;
    let job = e.enqueue_backup(&doomed, &DownProvider, false).await.unwrap();
    assert!(matches!(job.state, BackupJobState::Pending));
    for attempt in 1..=MAX_BACKUP_ATTEMPTS {
        assert_eq!(e.process_backup_queue(&DownProvider).await.unwrap(), 1, "one try per pass");
        let (state, attempts, error) = job_state(&e, &job.id).await;
        assert_eq!(attempts, attempt);
        assert!(error.contains("provider unreachable"), "{error}");
        if attempt < MAX_BACKUP_ATTEMPTS {
            assert!(matches!(state, BackupJobState::Failed), "{state:?}");
        } else {
            assert!(matches!(state, BackupJobState::Abandoned), "{state:?}");
        }
    }
    assert_eq!(e.process_backup_queue(&DownProvider).await.unwrap(), 0, "an abandoned job is not selected");
    assert_eq!(e.retry_failed_backups(&DownProvider).await.unwrap(), 0, "an abandoned job is not retried");

    // Retry: a failed job goes back to Pending and completes once the provider is reachable.
    let flaky = FlakyProvider { inner: FilesystemProvider::new("flaky", remote.path().to_path_buf()), up: AtomicBool::new(false) };
    let retried = capture(&e, tmp.path(), "retried.md", "# Retried\n").await;
    let job = e.enqueue_backup(&retried, &flaky, false).await.unwrap();
    assert!(matches!(job.state, BackupJobState::Pending));
    e.process_backup_queue(&flaky).await.unwrap();
    assert!(matches!(job_state(&e, &job.id).await.0, BackupJobState::Failed));
    flaky.up.store(true, Ordering::SeqCst);
    assert_eq!(e.retry_failed_backups(&flaky).await.unwrap(), 1);
    assert!(matches!(job_state(&e, &job.id).await.0, BackupJobState::Completed));
    assert_eq!(e.store.archives(&job.content_hash).await.unwrap().len(), 1);

    // A failure after the job is marked Uploading (here: no archive key) leaves it Failed, not
    // Uploading, and the retry reaches it again.
    flaky.up.store(false, Ordering::SeqCst);
    let keyless = capture(&e, tmp.path(), "keyless.md", "# Keyless\n").await;
    let job = e.enqueue_backup(&keyless, &flaky, false).await.unwrap();
    flaky.up.store(true, Ordering::SeqCst);
    std::env::remove_var("LADON_ARCHIVE_KEY_HEX");
    assert_eq!(e.process_backup_queue(&flaky).await.unwrap(), 1);
    let (state, _, error) = job_state(&e, &job.id).await;
    assert!(matches!(state, BackupJobState::Failed), "{state:?}");
    assert!(error.contains("LADON_ARCHIVE_KEY_HEX"), "{error}");
    std::env::set_var("LADON_ARCHIVE_KEY_HEX", TEST_KEY);
    assert_eq!(e.retry_failed_backups(&flaky).await.unwrap(), 1);
    assert!(matches!(job_state(&e, &job.id).await.0, BackupJobState::Completed));

    // Quota: LADON_MAX_PENDING_BYTES bounds the recorded sizes of the queued jobs.
    let quota = FlakyProvider { inner: FilesystemProvider::new("quota", remote.path().join("quota")), up: AtomicBool::new(false) };
    let first = capture(&e, tmp.path(), "first.md", "0123456789").await;
    let second = capture(&e, tmp.path(), "second.md", "abcdefghij").await;
    std::env::set_var("LADON_MAX_PENDING_BYTES", "15");
    e.enqueue_backup(&first, &quota, false).await.unwrap();
    let err = e.enqueue_backup(&second, &quota, false).await.unwrap_err();
    assert!(err.to_string().contains("backup queue quota exceeded: 10 + 10 > 15 bytes"), "{err}");
    assert_eq!(e.store.list_pending_backup_jobs("quota").await.unwrap().len(), 1, "the refused job is not queued");
    std::env::remove_var("LADON_MAX_PENDING_BYTES");

    // Already archived: verified and reported Completed like `archive_version`; the local copy
    // is kept unless eviction was asked for, and a failed verification never evicts.
    let nas = FilesystemProvider::new("nas", remote.path().join("nas"));
    let kept = capture(&e, tmp.path(), "kept.md", "# Kept\n").await;
    let object = e.archive_version(&kept, &nas, false).await.unwrap();
    let job = e.enqueue_backup(&kept, &nas, false).await.unwrap();
    assert!(matches!(job.state, BackupJobState::Completed));
    assert!(e.cas.has(&object.content_hash), "no eviction without evict_local");
    let remote_file = remote.path().join("nas").join(&object.content_hash[..2]).join(format!("{}.ladon", object.content_hash));
    let good = fs::read(&remote_file).unwrap();
    let mut damaged = good.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&remote_file, &damaged).unwrap();
    e.enqueue_backup(&kept, &nas, true).await.unwrap_err();
    assert!(e.cas.has(&object.content_hash), "an error path never evicts");
    fs::write(&remote_file, &good).unwrap();
    e.enqueue_backup(&kept, &nas, true).await.unwrap();
    assert!(!e.cas.has(&object.content_hash), "a verified archive evicts when asked");

    // Policy gate: without a valid root rule file nothing is uploaded or queued.
    fs::remove_file(tmp.path().join(".LADONignore")).unwrap();
    e.reload_policy().unwrap_err();
    let err = e.enqueue_backup(&first, &DownProvider, false).await.unwrap_err();
    assert!(err.to_string().contains("policy reload failed"), "{err}");
    assert!(e.store.list_pending_backup_jobs("down").await.unwrap().is_empty());

    std::env::remove_var("LADON_ARCHIVE_KEY_HEX");
}
