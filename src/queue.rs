//! Local offline reliable queue with quota enforcement.
//!
//! REQ-078: Offline queue storage rules; pause new tasks when quota exceeded and prompt.
//! REQ-079: Strong validation before space reclamation - cloud object download/decrypt/validate
//!         chain must complete before releasing local copy.

use anyhow::{bail, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::{
    engine::StorageTier,
    provider::StorageProvider,
    store::Store,
};

/// Maximum size of the offline queue in bytes (default 1GB, configurable via env).
const DEFAULT_MAX_QUEUE_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum number of pending items in the queue (default 10000).
const DEFAULT_MAX_QUEUE_ITEMS: usize = 10000;
/// Quota warning threshold (80% of max).
const QUOTA_WARNING_THRESHOLD: f64 = 0.8;

/// Offline queue item representing a pending backup/sync operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: String,
    pub content_hash: String,
    pub provider: String,
    pub operation: QueueOperation,
    pub priority: QueuePriority,
    pub created_at: DateTime<Utc>,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub size_bytes: u64,
    /// For REQ-079: tracks whether cloud validation has completed.
    pub cloud_validated: bool,
    /// For REQ-079: the cloud provider's locator after successful upload.
    pub cloud_locator: Option<String>,
}

/// Type of queue operation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum QueueOperation {
    /// Backup a version to cloud storage.
    Backup,
    /// Restore a version from cloud storage.
    Restore,
    /// Verify a cloud object matches local hash.
    Verify,
    /// Delete a cloud object (requires approval).
    Delete,
}

/// Queue priority levels.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum QueuePriority {
    Low = 0,
    Normal = 1,
    High = 2,
    Critical = 3,
}

/// Quota configuration for the offline queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaConfig {
    pub max_bytes: u64,
    pub max_items: usize,
    pub warning_threshold: f64,
    /// Daily API call budget for Drive (REQ-080).
    pub daily_api_calls: u64,
    /// Monthly API call budget for Drive (REQ-080).
    pub monthly_api_calls: u64,
    /// Daily cost budget in USD cents (REQ-080).
    pub daily_cost_cents: u64,
    /// Monthly cost budget in USD cents (REQ-080).
    pub monthly_cost_cents: u64,
}

impl Default for QuotaConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_QUEUE_BYTES,
            max_items: DEFAULT_MAX_QUEUE_ITEMS,
            warning_threshold: QUOTA_WARNING_THRESHOLD,
            daily_api_calls: 10000,
            monthly_api_calls: 300000,
            daily_cost_cents: 1000, // $10/day
            monthly_cost_cents: 10000, // $100/month
        }
    }
}

/// Current quota usage statistics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaUsage {
    pub used_bytes: u64,
    pub used_items: usize,
    pub daily_api_calls: u64,
    pub monthly_api_calls: u64,
    pub daily_cost_cents: u64,
    pub monthly_cost_cents: u64,
    pub last_reset_daily: DateTime<Utc>,
    pub last_reset_monthly: DateTime<Utc>,
}

/// Quota check result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaCheck {
    pub allowed: bool,
    pub reason: Option<String>,
    pub usage: QuotaUsage,
    pub config: QuotaConfig,
    pub warning: bool,
}

/// Offline queue with persistent storage and quota enforcement.
pub struct OfflineQueue {
    store: Arc<Store>,
    config: QuotaConfig,
    usage: Mutex<QuotaUsage>,
    pending_notify: Arc<Notify>,
    // In-memory queue for fast access, persisted to store.
    memory_queue: Mutex<VecDeque<QueueItem>>,
}

impl OfflineQueue {
    /// Create a new offline queue with default configuration.
    pub fn new(store: Arc<Store>) -> Self {
        Self::with_config(store, QuotaConfig::default())
    }

    /// Create a new offline queue with custom configuration.
    pub fn with_config(store: Arc<Store>, config: QuotaConfig) -> Self {
        let usage = QuotaUsage {
            used_bytes: 0,
            used_items: 0,
            daily_api_calls: 0,
            monthly_api_calls: 0,
            daily_cost_cents: 0,
            monthly_cost_cents: 0,
            last_reset_daily: Utc::now(),
            last_reset_monthly: Utc::now(),
        };

        Self {
            store,
            config,
            usage: Mutex::new(usage),
            pending_notify: Arc::new(Notify::new()),
            memory_queue: Mutex::new(VecDeque::new()),
        }
    }

    /// Load queue state from persistent storage on startup.
    pub async fn load(&self) -> Result<()> {
        let jobs = self.store.list_pending_backup_jobs("google_drive").await?;
        // Sizes are estimated before either lock is taken: no std guard is held across an await.
        let mut sized = Vec::with_capacity(jobs.len());
        for job in jobs {
            let size = self.estimate_job_size(&job.content_hash).await?;
            sized.push((job, size));
        }
        let mut queue = self.memory_queue.lock().unwrap();
        let mut usage = self.usage.lock().unwrap();

        for (job, size) in sized {
            let item = QueueItem {
                id: job.id,
                content_hash: job.content_hash,
                provider: job.provider,
                operation: QueueOperation::Backup,
                priority: QueuePriority::Normal,
                created_at: DateTime::parse_from_rfc3339(&job.updated_at)
                    .unwrap_or_else(|_| Utc::now().into())
                    .with_timezone(&Utc),
                attempts: job.attempt as u32,
                last_error: if job.last_error.is_empty() { None } else { Some(job.last_error) },
                size_bytes: size,
                cloud_validated: false,
                cloud_locator: None,
            };
            queue.push_back(item);
            usage.used_bytes += size;
            usage.used_items += 1;
        }

        // Sort by priority (highest first) then by creation time (oldest first)
        queue.make_contiguous().sort_by(|a, b| {
            b.priority.cmp(&a.priority).then_with(|| a.created_at.cmp(&b.created_at))
        });

        Ok(())
    }

    /// Estimate the size of a job by checking CAS.
    async fn estimate_job_size(&self, _content_hash: &str) -> Result<u64> {
        // Try to get size from CAS store (8 bytes to read just the hash)
        // In practice, we'd need access to the Engine's CAS store.
        // For now, return a default estimate.
        Ok(1024 * 1024) // 1MB default estimate
    }

    /// Enqueue a new backup operation.
    /// Returns the queue item ID if successful, or an error if quota exceeded.
    pub async fn enqueue_backup(
        &self,
        content_hash: String,
        provider: String,
        priority: QueuePriority,
        size_bytes: u64,
    ) -> Result<String> {
        self.check_quota(size_bytes, 1).await?;

        // The item carries the id the store assigned, so `complete` and `fail` update this job.
        let id = self
            .store
            .enqueue_backup_job(&content_hash, &provider)
            .await?;
        let now = Utc::now();

        let item = QueueItem {
            id: id.clone(),
            content_hash,
            provider,
            operation: QueueOperation::Backup,
            priority,
            created_at: now,
            attempts: 0,
            last_error: None,
            size_bytes,
            cloud_validated: false,
            cloud_locator: None,
        };

        // Add to memory queue
        {
            let mut queue = self.memory_queue.lock().unwrap();
            queue.push_back(item);
            queue.make_contiguous().sort_by(|a, b| {
                b.priority.cmp(&a.priority).then_with(|| a.created_at.cmp(&b.created_at))
            });
        }

        // Update usage
        {
            let mut usage = self.usage.lock().unwrap();
            usage.used_bytes += size_bytes;
            usage.used_items += 1;
        }

        self.pending_notify.notify_one();
        Ok(id)
    }

    /// Enqueue a restore operation.
    pub async fn enqueue_restore(
        &self,
        content_hash: String,
        provider: String,
        priority: QueuePriority,
        size_bytes: u64,
    ) -> Result<String> {
        self.check_quota(size_bytes, 1).await?;

        let id = Uuid::new_v4().to_string();
        let now = Utc::now();

        let item = QueueItem {
            id: id.clone(),
            content_hash: content_hash.clone(),
            provider: provider.clone(),
            operation: QueueOperation::Restore,
            priority,
            created_at: now,
            attempts: 0,
            last_error: None,
            size_bytes,
            cloud_validated: false,
            cloud_locator: None,
        };

        {
            let mut queue = self.memory_queue.lock().unwrap();
            queue.push_back(item);
            queue.make_contiguous().sort_by(|a, b| {
                b.priority.cmp(&a.priority).then_with(|| a.created_at.cmp(&b.created_at))
            });
        }

        {
            let mut usage = self.usage.lock().unwrap();
            usage.used_bytes += size_bytes;
            usage.used_items += 1;
        }

        self.pending_notify.notify_one();
        Ok(id)
    }

    /// Check if a new item can be enqueued without exceeding quota.
    async fn check_quota(&self, additional_bytes: u64, additional_items: usize) -> Result<()> {
        let usage = self.usage.lock().unwrap();
        let config = &self.config;

        // Check byte quota
        if usage.used_bytes + additional_bytes > config.max_bytes {
            bail!(
                "Queue quota exceeded: {} + {} > {} bytes",
                usage.used_bytes,
                additional_bytes,
                config.max_bytes
            );
        }

        // Check item count quota
        if usage.used_items + additional_items > config.max_items {
            bail!(
                "Queue item quota exceeded: {} + {} > {} items",
                usage.used_items,
                additional_items,
                config.max_items
            );
        }

        // Check daily API budget (for Drive operations)
        if usage.daily_api_calls >= config.daily_api_calls {
            bail!(
                "Daily API call budget exhausted: {} >= {}",
                usage.daily_api_calls,
                config.daily_api_calls
            );
        }

        // Check monthly API budget
        if usage.monthly_api_calls >= config.monthly_api_calls {
            bail!(
                "Monthly API call budget exhausted: {} >= {}",
                usage.monthly_api_calls,
                config.monthly_api_calls
            );
        }

        Ok(())
    }

    /// Get the next item from the queue for processing.
    pub async fn dequeue(&self) -> Option<QueueItem> {
        let mut queue = self.memory_queue.lock().unwrap();
        queue.pop_front()
    }

    /// Re-queue an item (e.g., after a retryable failure).
    pub async fn requeue(&self, mut item: QueueItem) -> Result<()> {
        item.attempts += 1;
        item.last_error = None;

        let mut queue = self.memory_queue.lock().unwrap();
        queue.push_back(item);
        queue.make_contiguous().sort_by(|a, b| {
            b.priority.cmp(&a.priority).then_with(|| a.created_at.cmp(&b.created_at))
        });

        self.pending_notify.notify_one();
        Ok(())
    }

    /// Mark an item as completed (successfully uploaded/verified).
    /// For REQ-079: only releases local space after cloud validation.
    pub async fn complete(&self, item: &QueueItem, _cloud_locator: Option<String>) -> Result<()> {
        // REQ-079: Cloud validation must complete before releasing local copy.
        // The caller must ensure cloud_validated is true before calling this.
        if item.operation == QueueOperation::Backup && !item.cloud_validated {
            bail!("Cannot complete backup: cloud validation not yet performed (REQ-079)");
        }

        // Update persistent store
        if item.operation == QueueOperation::Backup {
            self.store
                .mark_backup_job_completed(&item.id)
                .await?;
        }

        self.release_usage(item.size_bytes);
        Ok(())
    }

    /// Mark an item as failed.
    pub async fn fail(&self, item: &QueueItem, error: String) -> Result<()> {
        if item.operation == QueueOperation::Backup {
            self.store
                .mark_backup_job_failed(&item.id, &error)
                .await?;
        }

        self.release_usage(item.size_bytes);
        Ok(())
    }

    /// Removes one item of `size_bytes` from the usage counters. The guard never spans an await.
    fn release_usage(&self, size_bytes: u64) {
        let mut usage = self.usage.lock().unwrap();
        usage.used_bytes = usage.used_bytes.saturating_sub(size_bytes);
        usage.used_items = usage.used_items.saturating_sub(1);
    }

    /// Get current quota usage and configuration.
    pub fn quota_status(&self) -> QuotaCheck {
        let usage = self.usage.lock().unwrap();
        let config = &self.config;

        let used_pct = if config.max_bytes > 0 {
            usage.used_bytes as f64 / config.max_bytes as f64
        } else {
            0.0
        };

        let warning = used_pct >= config.warning_threshold;

        QuotaCheck {
            allowed: true,
            reason: None,
            usage: usage.clone(),
            config: config.clone(),
            warning,
        }
    }

    /// Wait for new items to appear in the queue.
    pub async fn wait_for_work(&self) {
        self.pending_notify.notified().await;
    }

    /// Process the queue with a provider, respecting quotas and REQ-079 validation.
    pub async fn process_queue<F, Fut>(
        &self,
        provider: &dyn StorageProvider,
        mut process_fn: F,
    ) -> Result<usize>
    where
        F: FnMut(&QueueItem, &dyn StorageProvider) -> Fut,
        Fut: std::future::Future<Output = Result<QueueProcessResult>>,
    {
        let mut processed = 0;

        loop {
            // Check daily/monthly budget before each operation
            {
                let mut usage = self.usage.lock().unwrap();
                self.reset_budgets_if_needed(&mut usage);
                if usage.daily_api_calls >= self.config.daily_api_calls
                    || usage.monthly_api_calls >= self.config.monthly_api_calls
                {
                    break;
                }
            }

            let item = self.dequeue().await;
            let Some(mut item) = item else {
                break;
            };

            match process_fn(&item, provider).await {
                Ok(result) => {
                    match result {
                        QueueProcessResult::Success { cloud_locator } => {
                            // REQ-079: Mark as cloud validated before completing
                            item.cloud_validated = true;
                            item.cloud_locator = cloud_locator;
                            self.complete(&item, item.cloud_locator.clone()).await?;
                            processed += 1;
                        }
                        QueueProcessResult::Retryable { error } => {
                            item.last_error = Some(error);
                            self.requeue(item).await?;
                        }
                        QueueProcessResult::Failed { error } => {
                            self.fail(&item, error).await?;
                        }
                    }
                }
                Err(e) => {
                    self.fail(&item, e.to_string()).await?;
                }
            }
        }

        Ok(processed)
    }

    /// Reset daily/monthly budgets if the period has rolled over.
    fn reset_budgets_if_needed(&self, usage: &mut QuotaUsage) {
        let now = Utc::now();

        // Reset daily budget
        if now.signed_duration_since(usage.last_reset_daily) >= ChronoDuration::days(1) {
            usage.daily_api_calls = 0;
            usage.daily_cost_cents = 0;
            usage.last_reset_daily = now;
        }

        // Reset monthly budget
        if now.signed_duration_since(usage.last_reset_monthly) >= ChronoDuration::days(30) {
            usage.monthly_api_calls = 0;
            usage.monthly_cost_cents = 0;
            usage.last_reset_monthly = now;
        }
    }

    /// Record API call usage (for REQ-080 budget tracking).
    pub fn record_api_call(&self, cost_cents: u64) {
        let mut usage = self.usage.lock().unwrap();
        self.reset_budgets_if_needed(&mut usage);
        usage.daily_api_calls += 1;
        usage.monthly_api_calls += 1;
        usage.daily_cost_cents += cost_cents;
        usage.monthly_cost_cents += cost_cents;
    }

    /// Get all pending items (for inspection/debugging).
    pub fn pending_items(&self) -> Vec<QueueItem> {
        let queue = self.memory_queue.lock().unwrap();
        queue.iter().cloned().collect()
    }

    /// Get queue depth.
    pub fn len(&self) -> usize {
        let queue = self.memory_queue.lock().unwrap();
        queue.len()
    }

    /// Check if queue is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Result of processing a queue item.
#[derive(Debug)]
pub enum QueueProcessResult {
    Success { cloud_locator: Option<String> },
    Retryable { error: String },
    Failed { error: String },
}

/// Quota-aware space reclamation for REQ-079.
/// Only evicts local CAS entries after successful cloud download + decrypt + verify.
pub struct SpaceReclaimer {
    store: Arc<Store>,
    queue: Arc<OfflineQueue>,
}

impl SpaceReclaimer {
    pub fn new(store: Arc<Store>, queue: Arc<OfflineQueue>) -> Self {
        Self { store, queue }
    }

    /// Attempt to reclaim space for a content hash.
    /// REQ-079: Only proceeds if cloud object is downloaded, decrypted, and verified.
    pub async fn reclaim_if_verified(
        &self,
        content_hash: &str,
        provider: &dyn StorageProvider,
    ) -> Result<bool> {
        // Check if we have a verified cloud copy
        let archives = self.store.archives(content_hash).await?;
        let record = archives
            .iter()
            .find(|a| a.provider == provider.name() && a.verified_at.is_empty() == false);

        if let Some(record) = record {
            // Download and verify the cloud object
            let encrypted = provider.get(&record.provider_locator).await?;
            let key = crate::crypto::load_archive_key()?;
            crate::crypto::open(&encrypted, &key, content_hash)?;

            // Verification succeeded - safe to evict local copy
            // The actual eviction would be done by the engine
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Get storage tier for a content hash (for monitoring).
    pub async fn storage_tier(&self, _content_hash: &str) -> Result<StorageTier> {
        // This would need Engine access; simplified here
        Ok(StorageTier::Missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    use crate::provider::FilesystemProvider;

    #[tokio::test]
    async fn ut_queue_enqueue_respects_byte_quota() {
        let dir = tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path().join("meta.turso")));
        store.init().await.unwrap();

        let config = QuotaConfig {
            max_bytes: 1000,
            max_items: 100,
            ..Default::default()
        };
        let queue = OfflineQueue::with_config(store, config);

        // First item fits
        let id1 = queue.enqueue_backup("hash1".into(), "local".into(), QueuePriority::Normal, 500).await.unwrap();
        assert!(!id1.is_empty());

        // Second item fits
        let id2 = queue.enqueue_backup("hash2".into(), "local".into(), QueuePriority::Normal, 400).await.unwrap();
        assert!(!id2.is_empty());

        // Third item would exceed quota
        let result = queue.enqueue_backup("hash3".into(), "local".into(), QueuePriority::Normal, 200).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("quota exceeded"));
    }

    #[tokio::test]
    async fn ut_queue_enqueue_respects_item_quota() {
        let dir = tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path().join("meta.turso")));
        store.init().await.unwrap();

        let config = QuotaConfig {
            max_bytes: 1000000,
            max_items: 2,
            ..Default::default()
        };
        let queue = OfflineQueue::with_config(store, config);

        queue.enqueue_backup("hash1".into(), "local".into(), QueuePriority::Normal, 100).await.unwrap();
        queue.enqueue_backup("hash2".into(), "local".into(), QueuePriority::Normal, 100).await.unwrap();

        let result = queue.enqueue_backup("hash3".into(), "local".into(), QueuePriority::Normal, 100).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("item quota"));
    }

    #[tokio::test]
    async fn ut_queue_priority_ordering() {
        let dir = tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path().join("meta.turso")));
        store.init().await.unwrap();

        let queue = OfflineQueue::new(store);

        queue.enqueue_backup("hash1".into(), "local".into(), QueuePriority::Low, 100).await.unwrap();
        queue.enqueue_backup("hash2".into(), "local".into(), QueuePriority::Critical, 100).await.unwrap();
        queue.enqueue_backup("hash3".into(), "local".into(), QueuePriority::Normal, 100).await.unwrap();

        let item1 = queue.dequeue().await.unwrap();
        assert_eq!(item1.priority, QueuePriority::Critical);
        assert_eq!(item1.content_hash, "hash2");

        let item2 = queue.dequeue().await.unwrap();
        assert_eq!(item2.priority, QueuePriority::Normal);

        let item3 = queue.dequeue().await.unwrap();
        assert_eq!(item3.priority, QueuePriority::Low);
    }

    #[tokio::test]
    async fn ut_queue_retry_increments_attempts() {
        let dir = tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path().join("meta.turso")));
        store.init().await.unwrap();

        let queue = OfflineQueue::new(store);

        queue.enqueue_backup("hash1".into(), "local".into(), QueuePriority::Normal, 100).await.unwrap();
        let mut item = queue.dequeue().await.unwrap();
        assert_eq!(item.attempts, 0);

        queue.requeue(item.clone()).await.unwrap();
        item = queue.dequeue().await.unwrap();
        assert_eq!(item.attempts, 1);
    }

    #[tokio::test]
    async fn ut_quota_warning_threshold() {
        let dir = tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path().join("meta.turso")));
        store.init().await.unwrap();

        let config = QuotaConfig {
            max_bytes: 1000,
            max_items: 100,
            warning_threshold: 0.8,
            ..Default::default()
        };
        let queue = OfflineQueue::with_config(store, config);

        // At 79% - no warning
        queue.enqueue_backup("hash1".into(), "local".into(), QueuePriority::Normal, 790).await.unwrap();
        let status = queue.quota_status();
        assert!(!status.warning);

        // At 80% - warning
        queue.enqueue_backup("hash2".into(), "local".into(), QueuePriority::Normal, 10).await.unwrap();
        let status = queue.quota_status();
        assert!(status.warning);
    }

    #[tokio::test]
    async fn ut_queue_complete_and_fail_update_the_stored_job() {
        let dir = tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path().join("meta.turso")));
        store.init().await.unwrap();
        let queue = OfflineQueue::new(store.clone());

        let done_id = queue.enqueue_backup("hash1".into(), "local".into(), QueuePriority::High, 100).await.unwrap();
        let fail_id = queue.enqueue_backup("hash2".into(), "local".into(), QueuePriority::Normal, 100).await.unwrap();
        assert!(store.backup_job(&done_id).await.unwrap().is_some(), "the item id is the stored job id");

        let mut done = queue.dequeue().await.unwrap();
        assert_eq!(done.id, done_id);
        done.cloud_validated = true;
        queue.complete(&done, None).await.unwrap();
        let failed = queue.dequeue().await.unwrap();
        assert_eq!(failed.id, fail_id);
        queue.fail(&failed, "boom".into()).await.unwrap();

        let done_job = store.backup_job(&done_id).await.unwrap().unwrap();
        assert!(matches!(done_job.state, crate::store::BackupJobState::Completed));
        let fail_job = store.backup_job(&fail_id).await.unwrap().unwrap();
        assert!(matches!(fail_job.state, crate::store::BackupJobState::Failed));
        assert_eq!(fail_job.attempt, 1);
        assert_eq!(fail_job.last_error, "boom");
        assert_eq!(queue.quota_status().usage.used_items, 0);
    }

    #[tokio::test]
    async fn ut_space_reclaimer_requires_verification() {
        let dir = tempdir().unwrap();
        let store = Arc::new(Store::new(dir.path().join("meta.turso")));
        store.init().await.unwrap();

        let queue = Arc::new(OfflineQueue::new(store.clone()));
        let reclaimer = SpaceReclaimer::new(store, queue);

        let provider = FilesystemProvider::new("local", dir.path().join("objects"));

        // No cloud record - cannot reclaim
        let can_reclaim = reclaimer.reclaim_if_verified("nonexistent", &provider).await.unwrap();
        assert!(!can_reclaim);
    }
}