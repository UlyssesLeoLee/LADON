use crate::{archive::{CasStore,assert_under_workspace},crypto::{digest,load_archive_key,seal,open},diff,model::{CaptureResult,FileRecord,StorageObject,VersionRecord},policy::{LadonPolicy,PendingPolicy,RuleStamp},provider::StorageProvider,store::{PendingVersion,Store,BackupJob,BackupJobState}};
use anyhow::{anyhow,bail,Context,Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest,Sha256};
use std::{collections::{HashMap,HashSet},fs,io::{self,Read},path::{Path,PathBuf},sync::{Mutex,RwLock,atomic::{AtomicBool,AtomicUsize,Ordering}},time::{Duration,Instant}};

const MAX_STRUCTURED_DIFF_BYTES:usize=8*1024*1024;
/// Most section keys one version keeps in its changed-section list. A first version of a document with
/// thousands of headings lists every section, which made the stored row and the window's text very large.
/// The list is informational and the event hash does not cover it, so the rest is kept as a count.
const MAX_STORED_SECTIONS:usize=200;

fn bounded_sections(mut sections:Vec<String>)->Vec<String>{
    if sections.len()>MAX_STORED_SECTIONS{
        let rest=sections.len()-MAX_STORED_SECTIONS;
        sections.truncate(MAX_STORED_SECTIONS);
        sections.push(format!("…另有 {rest} 个小节"));
    }
    sections
}
const MAX_ARCHIVE_IN_MEMORY:usize=128*1024*1024;
const LIVE_CHANGED_MESSAGE:&str="live file changed outside ledger; scan before restore";

fn workspace_path(root:&Path,relative:&str)->PathBuf{
    relative.split('/').fold(root.to_path_buf(),|path,part|path.join(part))
}

fn restore_staging_dir(root:&Path)->PathBuf{
    root.join(".ladon").join("restore")
}

pub(crate) fn commit_staging_dir(root:&Path)->PathBuf{
    root.join(".ladon").join("stage")
}

#[cfg(windows)]
fn is_reparse_point(meta:&fs::Metadata)->bool{
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT:u32=0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_reparse_point(meta:&fs::Metadata)->bool{
    meta.file_type().is_symlink()
}

pub fn normalise_relative(input:&str)->String{
    input.replace('\\',"/").split('/').filter(|part|!part.is_empty()&&*part!=".").collect::<Vec<_>>().join("/")
}

const DIGEST_CHUNK_BYTES:usize=64*1024;

fn digest_file(path:&Path)->Result<String>{
    let mut file=fs::File::open(path)?;
    let mut hasher=Sha256::new();
    let mut buf=vec![0u8;DIGEST_CHUNK_BYTES];
    loop {
        let n=file.read(&mut buf)?;
        if n==0{break;}
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn place_without_replacing(src:&Path,dst:&Path)->io::Result<()>{
    match fs::hard_link(src,dst){
        Err(e) if hard_links_unsupported(&e)=>copy_without_replacing(src,dst),
        other=>other,
    }
}

fn hard_links_unsupported(err:&io::Error)->bool{
    err.kind()==io::ErrorKind::Unsupported||matches!(err.raw_os_error(),Some(1)|Some(50)|Some(95))
}

fn copy_without_replacing(src:&Path,dst:&Path)->io::Result<()>{
    let mut out=fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
    let copied=fs::File::open(src).and_then(|mut input|io::copy(&mut input,&mut out));
    if copied.is_err(){
        drop(out);
        let _=fs::remove_file(dst);
    }
    copied.map(|_|())
}

fn assert_restore_target_inside(root:&Path,target:&Path)->Result<()>{
    let mut ancestor=target.parent();
    while let Some(dir)=ancestor{
        if dir==root{return Ok(());}
        match fs::symlink_metadata(dir){
            Ok(meta)=>{
                if meta.file_type().is_symlink(){bail!("restore target is reached through a link: {}",dir.display());}
                if !dir.canonicalize()?.starts_with(root){bail!("path escapes the workspace");}
            }
            Err(err) if err.kind()==io::ErrorKind::NotFound=>{}
            Err(err)=>return Err(err.into()),
        }
        ancestor=dir.parent();
    }
    Ok(())
}

const NESTED_REFRESH_INTERVAL:Duration=Duration::from_secs(30);

struct RuleState {
    stamp: RuleStamp,
    last_scan: Instant,
    inflight: Option<PendingPolicy>,
}

struct WriteCoordinator {
    pending: Mutex<HashMap<String, (String, String, Instant)>>,
    prep_ttl: Duration,
}

impl WriteCoordinator {
    fn new(prep_ttl: Duration) -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            prep_ttl,
        }
    }

    fn prepare_write(
        &self,
        file_path: &str,
        agent_id: &str,
        expected_hash: &str,
        current_hash_fn: impl FnOnce() -> Result<String>,
    ) -> Result<()> {
        let mut pending = self.pending.lock().map_err(|_| anyhow!("write coordinator lock poisoned"))?;
        
        let now = Instant::now();
        pending.retain(|_, (_, _, prepared_at)| now.duration_since(*prepared_at) < self.prep_ttl);
        
        if let Some((existing_agent, _, _)) = pending.get(file_path) {
            if existing_agent != agent_id {
                bail!("write coordination conflict: file {} is being prepared by agent {}", file_path, existing_agent);
            }
        }
        
        let current_hash = current_hash_fn()?;
        if current_hash != expected_hash {
            bail!("write coordination version conflict: file {} has changed (expected {}, got {})", file_path, expected_hash, current_hash);
        }
        
        pending.insert(file_path.to_string(), (agent_id.to_string(), expected_hash.to_string(), now));
        Ok(())
    }

    fn complete_write(&self, file_path: &str, agent_id: &str) -> Result<()> {
        let mut pending = self.pending.lock().map_err(|_| anyhow!("write coordinator lock poisoned"))?;
        if let Some((existing_agent, _, _)) = pending.get(file_path) {
            if existing_agent == agent_id {
                pending.remove(file_path);
            }
        }
        Ok(())
    }

    fn abort_write(&self, file_path: &str, agent_id: &str) -> Result<()> {
        let mut pending = self.pending.lock().map_err(|_| anyhow!("write coordinator lock poisoned"))?;
        if let Some((existing_agent, _, _)) = pending.get(file_path) {
            if existing_agent == agent_id {
                pending.remove(file_path);
            }
        }
        Ok(())
    }

    fn is_prepared_by_other(&self, file_path: &str, agent_id: &str) -> bool {
        if let Ok(pending) = self.pending.lock() {
            if let Some((existing_agent, _, prepared_at)) = pending.get(file_path) {
                if existing_agent != agent_id && prepared_at.elapsed() < self.prep_ttl {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StorageTier {
    HotLocalOnly,
    HotLocalAndColdRemote,
    ColdRemoteOnly,
    Missing,
}

/// Restore preview and authorization information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestorePlan {
    pub file_id: String,
    pub file_path: String,
    pub target_version: i64,
    pub target_version_id: String,
    pub target_hash: String,
    pub target_size: i64,
    pub target_created_at: String,
    pub target_actor: String,
    pub target_reason: String,
    pub current_version: i64,
    pub current_hash: String,
    pub target_exists: bool,
    pub hash_changed: bool,
    /// Diff preview as (current_text, target_text) if both are available and text.
    pub diff_preview: Option<(String, String)>,
    /// Sections that differ between current and target version.
    pub changed_sections: Vec<String>,
    pub requires_approval: bool,
    /// Whether the restore is authorized (not expired, user has permission).
    pub authorization_valid: bool,
    /// Reason if authorization is not valid.
    pub authorization_message: Option<String>,
}

impl RestorePlan {
    /// Check if the restore is authorized (not expired, user has permission).
    /// This is a placeholder for future RBAC/expiration logic.
    pub fn check_authorization(&mut self) {
        // TODO: Implement actual authorization checks (REQ-011 is Partial until then):
        // - Check if the restoring actor has restore permission for this file; `Engine::restore_as`
        //   only records the actor today
        // - Check if restore request has expired
        // - Check if version is eligible for restore (not archived-only without provider)
        // For now, always authorized.
        self.authorization_valid = true;
        self.authorization_message = None;
    }
}

/// Result of `Engine::verify_content`: the stored content of each version of one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentCheck {
    /// Versions whose local CAS object was re-hashed and matched its content hash.
    pub verified: usize,
    /// Versions whose content is not local but has an archive record; not re-hashed.
    pub cold: usize,
    /// Version numbers whose local CAS object does not hash to the version's content hash.
    pub mismatched: Vec<i64>,
    /// Version numbers whose content is neither in the local CAS nor archived.
    pub missing: Vec<i64>,
}

impl ContentCheck {
    /// True when no version is mismatched or missing.
    pub fn is_intact(&self) -> bool { self.mismatched.is_empty() && self.missing.is_empty() }
}

pub struct Engine { pub root: PathBuf, pub cas: CasStore, pub store: Store, policy: RwLock<PendingPolicy>, policy_valid: AtomicBool, rules: Mutex<RuleState>, rule_traversals: AtomicUsize, nested_interval: Duration, write_coordinator: WriteCoordinator }

impl Engine {
    pub async fn init(path:&Path)->Result<Self>{
        let root=path.canonicalize().context("directory does not exist")?;
        fs::create_dir_all(root.join(".ladon"))?;
        let db=root.join(".ladon/meta.turso");
        let store=Store::new(db);
        store.init().await?;
        let rule=root.join(".LADONignore");
        if !rule.exists() {fs::write(rule,include_str!("../config/examples/.LADONignore"))?;}
        LadonPolicy::check_root(&root)?;
        let stamp=RuleStamp::read(&root);
        let policy=PendingPolicy::start(&root);
        Ok(Self{root:root.clone(),cas:CasStore::new(root.join(".ladon/cas")),store,policy:RwLock::new(policy),policy_valid:AtomicBool::new(true),rules:Mutex::new(RuleState{stamp,last_scan:Instant::now(),inflight:None}),rule_traversals:AtomicUsize::new(0),nested_interval:NESTED_REFRESH_INTERVAL,write_coordinator:WriteCoordinator::new(Duration::from_secs(60))})
    }
    pub async fn open(path:&Path)->Result<Self>{
        let root=path.canonicalize().context("workspace does not exist")?;
        let db=root.join(".ladon/meta.turso");
        if !db.exists(){bail!("workspace not initialized; run `ladon init`");}
        LadonPolicy::check_root(&root)?;
        let stamp=RuleStamp::read(&root);
        let policy=PendingPolicy::start(&root);
        Ok(Self{root:root.clone(),cas:CasStore::new(root.join(".ladon/cas")),store:Store::new(db),policy:RwLock::new(policy),policy_valid:AtomicBool::new(true),rules:Mutex::new(RuleState{stamp,last_scan:Instant::now(),inflight:None}),rule_traversals:AtomicUsize::new(0),nested_interval:NESTED_REFRESH_INTERVAL,write_coordinator:WriteCoordinator::new(Duration::from_secs(60))})
    }
    pub fn reload_policy(&self)->Result<()> {
        let mut state=self.rules.lock().map_err(|_|anyhow!("rule state lock poisoned"))?;
        state.inflight=None;
        if let Err(err)=LadonPolicy::check_root(&self.root){
            self.policy_valid.store(false,Ordering::SeqCst);
            if !LadonPolicy::has_root_rule_file(&self.root){
                *self.policy.write().map_err(|_|anyhow!("policy lock poisoned"))?=PendingPolicy::failed(format!("{err:#}"));
            }
            return Err(err);
        }
        state.stamp=RuleStamp::read(&self.root);
        state.last_scan=Instant::now();
        *self.policy.write().map_err(|_|anyhow!("policy lock poisoned"))?=PendingPolicy::start(&self.root);
        self.policy_valid.store(true,Ordering::SeqCst);
        Ok(())
    }
    pub fn refresh_policy_if_stale(&self)->Result<()> {
        let stamp=RuleStamp::read(&self.root);
        let mut state=self.rules.lock().map_err(|_|anyhow!("rule state lock poisoned"))?;
        if stamp!=state.stamp||!self.policy_valid.load(Ordering::SeqCst) {
            state.inflight=None;
            if let Err(err)=LadonPolicy::check_root(&self.root){
                self.policy_valid.store(false,Ordering::SeqCst);
                if !LadonPolicy::has_root_rule_file(&self.root){
                    *self.policy.write().map_err(|_|anyhow!("policy lock poisoned"))?=PendingPolicy::failed(format!("{err:#}"));
                }
                return Err(err);
            }
            self.rule_traversals.fetch_add(1,Ordering::SeqCst);
            state.last_scan=Instant::now();
            *self.policy.write().map_err(|_|anyhow!("policy lock poisoned"))?=PendingPolicy::ready(LadonPolicy::load(&self.root));
            self.policy_valid.store(true,Ordering::SeqCst);
            state.stamp=stamp;
            return Ok(());
        }
        if let Some(pending)=state.inflight.take(){
            if pending.is_ready(){
                *self.policy.write().map_err(|_|anyhow!("policy lock poisoned"))?=pending;
            } else {
                state.inflight=Some(pending);
            }
        }
        if state.inflight.is_none()&&state.last_scan.elapsed()>=self.nested_interval{
            self.rule_traversals.fetch_add(1,Ordering::SeqCst);
            state.last_scan=Instant::now();
            state.inflight=Some(PendingPolicy::start(&self.root));
        }
        Ok(())
    }
    pub fn rule_traversals(&self)->usize{
        self.rule_traversals.load(Ordering::SeqCst)
    }
    fn rules_usable(&self)->Result<bool>{
        if self.refresh_policy_if_stale().is_err(){return Ok(false);}
        if !self.policy_valid.load(Ordering::SeqCst){return Ok(false);}
        Ok(self.policy.read().map_err(|_|anyhow!("policy lock poisoned"))?.with(|_| Ok(())).is_ok())
    }
    pub async fn remote_read_allowed(&self,file:&FileRecord)->Result<bool>{
        if !self.rules_usable()?||file.sensitive{return Ok(false);}
        let external=self.policy.read().map_err(|_|anyhow!("policy lock poisoned"))?
            .with(|policy| policy.allow_external(Path::new(&file.relative_path))).is_ok();
        if !external{return Ok(false);}
        Ok(!self.content_is_excluded(&file.current_hash).await?)
    }
    pub async fn remote_version_allowed(&self,version:&VersionRecord)->Result<bool>{
        if !self.rules_usable()?||version.sensitive{return Ok(false);}
        Ok(!self.content_is_excluded(&version.content_hash).await?)
    }
    pub async fn remote_path_allowed(&self,relative:&Path)->Result<bool>{
        if !self.rules_usable()?{return Ok(false);}
        let external=self.policy.read().map_err(|_|anyhow!("policy lock poisoned"))?
            .with(|policy| policy.allow_external(relative)).is_ok();
        if !external{return Ok(false);}
        let key=self.relative_for_input(relative).unwrap_or_else(|_|relative.to_string_lossy().replace('\\',"/"));
        match self.store.find_path(&key).await?{
            Some(file)=>self.remote_read_allowed(&file).await,
            None=>Ok(true),
        }
    }
    pub fn resolve(&self,path:&Path)->Result<(PathBuf,String)> {
        let path=if path.is_absolute(){path.to_path_buf()}else{self.root.join(path)};
        let canonical=assert_under_workspace(&self.root,&path)?;
        let rel=self.ledger_path(&canonical)?;
        Ok((canonical,rel))
    }
    fn ledger_path(&self,canonical:&Path)->Result<String>{
        let relative=canonical.strip_prefix(&self.root).map_err(|_|anyhow!("path escapes the workspace"))?;
        if canonical.components().any(|x|x.as_os_str()==".ladon"||x.as_os_str()==".git") {bail!("internal file cannot be tracked");}
        Ok(relative.to_string_lossy().replace('\\',"/"))
    }
    pub fn relative_for_input(&self,path:&Path)->Result<String>{
        if let Ok(relative)=path.strip_prefix(&self.root){
            return Ok(relative.to_string_lossy().replace('\\',"/"));
        }
        if let (true,Some(parent),Some(name))=(path.is_absolute(),path.parent(),path.file_name()){
            return self.ledger_path(&parent.canonicalize()?.join(name));
        }
        let (_,relative)=self.resolve(path)?;
        Ok(relative)
    }
    pub async fn capture(&self,path:&Path,actor:&str,reason:&str)->Result<CaptureResult>{
        let (path,relative)=self.resolve(path)?;
        let sensitive=self.policy.read().map_err(|_|anyhow!("policy lock poisoned"))?.with(|policy| policy.excluded(&path))?;
        let existing=self.store.find_path(&relative).await?;
        let (hash,size)=self.cas.put_file(&path)?;
        if let Some(e)=&existing {
            if e.current_hash==hash && !e.deleted {
                return Ok(CaptureResult{file_id:e.id.clone(),version_id:None,event_id:None,status:"unchanged".into(),sensitive,changed_sections:vec![]});
            }
        }
        let previous_was_cold=existing.as_ref().map(|e|!self.cas.has(&e.current_hash)).unwrap_or(false);
        let before=if let Some(e)=&existing{
            if self.cas.has(&e.current_hash){self.cas.load_bytes(&e.current_hash,MAX_STRUCTURED_DIFF_BYTES).unwrap_or_default()}else{vec![]}
        }else{vec![]};
        let after=if size <=MAX_STRUCTURED_DIFF_BYTES as u64 {self.cas.load_bytes(&hash,MAX_STRUCTURED_DIFF_BYTES)?}else{vec![]};
        let ext=path.extension().and_then(|x|x.to_str()).unwrap_or("").to_ascii_lowercase();
        let sections=if previous_was_cold {vec!["DIFF_DEFERRED_PREVIOUS_COLD".into()]}
          else if size>MAX_STRUCTURED_DIFF_BYTES as u64 {vec!["LARGE_BINARY_OR_TEXT".into()]}
          else if !before.is_empty() && after==before {vec![]}
          else {diff::changed_sections(&before,&after,&ext)};
        let sections=bounded_sections(sections);
        let (fid,vid,eid)=self.store.append_version(PendingVersion{path:relative,hash,size:size as i64,sections:sections.clone(),actor:actor.into(),reason:reason.into(),sensitive}).await?;
        Ok(CaptureResult{file_id:fid,version_id:Some(vid),event_id:Some(eid),status:"captured".into(),sensitive,changed_sections:sections})
    }
    pub async fn scan(&self,actor:&str)->Result<Vec<CaptureResult>>{
        let walk=walkdir::WalkDir::new(&self.root).follow_links(false).into_iter()
            .filter_entry(|e| e.depth()==0 || !matches!(e.file_name().to_str(),Some(".ladon"|".git")));
        self.scan_walk(walk,actor).await
    }
    async fn scan_walk(&self,walk:impl Iterator<Item=walkdir::Result<walkdir::DirEntry>>,actor:&str)->Result<Vec<CaptureResult>>{
        let mut out=Vec::new();let mut seen=HashSet::new();let mut failed=Vec::new();
        for step in walk {
            let entry=crate::policy::walk_entry(step)?;
            if entry.file_type().is_dir(){continue;}
            if !entry.file_type().is_file(){continue;}
            let rel=entry.path().strip_prefix(&self.root)?.to_string_lossy().replace('\\',"/");
            if rel.eq_ignore_ascii_case(".LADONignore")||rel.starts_with(".ladon/")||rel.starts_with(".git/"){continue;}
            self.rules_ready()?;
            match self.capture(entry.path(),actor,"scan").await {
                Ok(result)=>out.push(result),
                Err(err)=>failed.push(format!("{rel} ({err:#})")),
            }
            seen.insert(rel);
        }
        for f in self.store.list_files().await? {
            if !f.deleted&&!seen.contains(&f.relative_path) {
                self.store.mark_deleted(&f,actor,"missing during full scan").await?;
            }
        }
        if !failed.is_empty(){
            bail!("scan could not capture {} file(s): {}",failed.len(),failed.join("; "));
        }
        Ok(out)
    }
    fn rules_ready(&self)->Result<()>{
        self.policy.read().map_err(|_|anyhow!("policy lock poisoned"))?.with(|_| Ok(()))
    }
    pub async fn file_by_path(&self,path:&str)->Result<FileRecord>{
        self.store.find_path(&path.replace('\\',"/")).await?.ok_or_else(||anyhow!("file not found in ledger"))
    }
    pub async fn content_is_excluded(&self,hash:&str)->Result<bool>{
        let holders=self.store.paths_for_hash(hash).await?;
        let held_by_excluded_path=self.policy.read().map_err(|_|anyhow!("policy lock poisoned"))?.with(|policy| {
            for rel in &holders {if policy.excluded(&workspace_path(&self.root,rel))?{return Ok(true);}}
            Ok(false)
        })?;
        Ok(held_by_excluded_path||self.store.is_hash_sensitive(hash).await?)
    }
    pub async fn archive_version(&self,version_id:&str,provider:&dyn StorageProvider,evict_local:bool)->Result<StorageObject>{
        if !self.policy_valid.load(Ordering::SeqCst){bail!("policy reload failed: all external archive transfers blocked");}
        let version=self.store.version(version_id).await?.ok_or_else(||anyhow!("unknown version"))?;
        self.check_external_transfer(&version).await?;
        let key=load_archive_key()?;
        for prior in self.store.archives(&version.content_hash).await? {
            if prior.provider==provider.name(){
                let data=provider.get(&prior.provider_locator).await?;
                open(&data,&key,&version.content_hash)?;
                if evict_local{self.cas.evict(&version.content_hash)?;}
                return Ok(prior);
            }
        }
        let plain=self.cas.load_bytes(&version.content_hash,MAX_ARCHIVE_IN_MEMORY)
            .context("local copy unavailable for first archive; restore from an existing provider first")?;
        let sealed=seal(&plain,&key)?;
        let locator=provider.put(&version.content_hash,&sealed).await?;
        let check=provider.get(&locator).await?;
        open(&check,&key,&version.content_hash)?;
        let obj=StorageObject{content_hash:version.content_hash.clone(),provider:provider.name().into(),provider_locator:locator,encrypted:true,verified_at:Utc::now().to_rfc3339()};
        self.store.archive_record(&obj).await?;
        if evict_local {self.cas.evict(&version.content_hash)?;}
        Ok(obj)
    }
    /// Path policy, sensitivity and workspace archive policy gate shared by every external transfer of `version`.
    /// Callers check `policy_valid` first.
    async fn check_external_transfer(&self,version:&VersionRecord)->Result<()>{
        let current=self.store.file_by_id(&version.file_id).await?.ok_or_else(||anyhow!("missing tracked file"))?;
        self.policy.read().map_err(|_|anyhow!("policy lock poisoned"))?.with(|policy| policy.allow_external(Path::new(&current.relative_path)))?;
        if version.sensitive||self.content_is_excluded(&version.content_hash).await? {bail!("sensitive version blocked from external storage");}
        crate::folder_policy::check_external(&self.root)?;
        Ok(())
    }
    /// Uploads `version_id` now, or queues a backup job when the upload fails.
    /// A version already archived on `provider` is verified and reported as `Completed`, like `archive_version`.
    /// A job is queued only while `LADON_MAX_PENDING_BYTES` (when set) leaves room for the version's size.
    pub async fn enqueue_backup(&self, version_id: &str, provider: &dyn StorageProvider, evict_local: bool) -> Result<BackupJob> {
        if !self.policy_valid.load(Ordering::SeqCst) { bail!("policy reload failed: all external archive transfers blocked"); }
        let version = self.store.version(version_id).await?.ok_or_else(|| anyhow!("unknown version"))?;
        self.check_external_transfer(&version).await?;
        let key = load_archive_key()?;
        let completed = |content_hash: String| BackupJob {
            id: uuid::Uuid::new_v4().to_string(),
            content_hash,
            provider: provider.name().into(),
            state: BackupJobState::Completed,
            attempt: 1,
            last_error: String::new(),
            updated_at: Utc::now().to_rfc3339(),
        };
        for prior in self.store.archives(&version.content_hash).await? {
            if prior.provider == provider.name() {
                let data = provider.get(&prior.provider_locator).await?;
                open(&data, &key, &version.content_hash)?;
                if evict_local { self.cas.evict(&version.content_hash)?; }
                return Ok(completed(version.content_hash));
            }
        }
        let plain = self.cas.load_bytes(&version.content_hash, MAX_ARCHIVE_IN_MEMORY)
            .context("local copy unavailable for backup; restore from an existing provider first")?;
        let sealed = seal(&plain, &key)?;
        match provider.put(&version.content_hash, &sealed).await {
            Ok(locator) => {
                let check = provider.get(&locator).await?;
                open(&check, &key, &version.content_hash)?;
                let obj = StorageObject {
                    content_hash: version.content_hash.clone(),
                    provider: provider.name().into(),
                    provider_locator: locator,
                    encrypted: true,
                    verified_at: Utc::now().to_rfc3339(),
                };
                self.store.archive_record(&obj).await?;
                if evict_local { self.cas.evict(&version.content_hash)?; }
                Ok(completed(version.content_hash))
            }
            Err(e) => {
                let size = u64::try_from(version.byte_size).unwrap_or(0);
                if let Err(quota) = self.ensure_backup_quota(provider.name(), size, self.get_max_pending_bytes()).await {
                    bail!("{quota:#}; upload failed: {e:#}");
                }
                let job_id = self.store.enqueue_backup_job(&version.content_hash, provider.name()).await?;
                Ok(BackupJob {
                    id: job_id,
                    content_hash: version.content_hash,
                    provider: provider.name().into(),
                    state: BackupJobState::Pending,
                    attempt: 0,
                    last_error: e.to_string(),
                    updated_at: Utc::now().to_rfc3339(),
                })
            }
        }
    }
    /// One pass over the queue: every `Pending` or `Failed` job selected at the start is tried
    /// once, so the pass always ends. A failed try marks the job `Failed`, or `Abandoned` at
    /// `MAX_BACKUP_ATTEMPTS`; no job is left `Uploading` by an error of the upload itself.
    pub async fn process_backup_queue(&self, provider: &dyn StorageProvider) -> Result<usize> {
        let jobs = self.store.list_pending_backup_jobs(provider.name()).await?;
        let mut processed = 0;
        for job in jobs {
            self.store.mark_backup_job_uploading(&job.id).await?;
            match self.upload_backup_job(&job, provider).await {
                Ok(()) => self.store.mark_backup_job_completed(&job.id).await?,
                Err(e) => self.store.mark_backup_job_failed(&job.id, &format!("{e:#}")).await?,
            }
            processed += 1;
        }
        Ok(processed)
    }
    /// Uploads, reads back and records one queued job; any error leaves the job for the caller to mark failed.
    async fn upload_backup_job(&self, job: &BackupJob, provider: &dyn StorageProvider) -> Result<()> {
        if !self.policy_valid.load(Ordering::SeqCst) { bail!("policy reload failed: all external archive transfers blocked"); }
        let version = self.store.version_by_hash(&job.content_hash).await?.ok_or_else(|| anyhow!("version not found"))?;
        self.check_external_transfer(&version).await?;
        let key = load_archive_key()?;
        let plain = self.cas.load_bytes(&job.content_hash, MAX_ARCHIVE_IN_MEMORY).map_err(|e| anyhow!("local copy unavailable: {e}"))?;
        let sealed = seal(&plain, &key)?;
        let locator = provider.put(&job.content_hash, &sealed).await?;
        let check = provider.get(&locator).await.map_err(|e| anyhow!("read-back verification failed: {e}"))?;
        open(&check, &key, &job.content_hash).map_err(|e| anyhow!("verification failed: {e}"))?;
        let obj = StorageObject {
            content_hash: job.content_hash.clone(),
            provider: provider.name().into(),
            provider_locator: locator,
            encrypted: true,
            verified_at: Utc::now().to_rfc3339(),
        };
        self.store.archive_record(&obj).await.map_err(|e| anyhow!("archive record failed: {e}"))?;
        Ok(())
    }
    /// Moves every `Failed` job back to `Pending` and runs one queue pass.
    pub async fn retry_failed_backups(&self, provider: &dyn StorageProvider) -> Result<usize> {
        let jobs = self.store.list_pending_backup_jobs(provider.name()).await?;
        let failed_jobs: Vec<_> = jobs.into_iter().filter(|j| matches!(j.state, BackupJobState::Failed)).collect();
        for job in &failed_jobs {
            self.store.mark_backup_job_pending(&job.id).await?;
        }
        if !failed_jobs.is_empty() {
            self.process_backup_queue(provider).await?;
        }
        Ok(failed_jobs.len())
    }
    fn get_max_pending_bytes(&self) -> Option<u64> {
        std::env::var("LADON_MAX_PENDING_BYTES").ok().and_then(|v| v.parse().ok())
    }
    /// Fails when queuing `additional` more bytes would take the queued bytes of `provider` past `max`.
    async fn ensure_backup_quota(&self, provider: &str, additional: u64, max: Option<u64>) -> Result<()> {
        let Some(max) = max else { return Ok(()); };
        let pending = self.pending_backup_bytes(provider).await?;
        if pending.saturating_add(additional) > max {
            bail!("backup queue quota exceeded: {pending} + {additional} > {max} bytes");
        }
        Ok(())
    }
    /// Sum of the recorded version sizes of the `Pending` and `Failed` jobs of `provider`; no content is read.
    async fn pending_backup_bytes(&self, provider: &str) -> Result<u64> {
        let mut total = 0u64;
        for job in self.store.list_pending_backup_jobs(provider).await? {
            if let Some(version) = self.store.version_by_hash(&job.content_hash).await? {
                total = total.saturating_add(u64::try_from(version.byte_size).unwrap_or(0));
            }
        }
        Ok(total)
    }
    /// Re-hashes the local CAS object of every version of `file_id` and compares it with the
    /// version's content hash. Each distinct object is read once, in chunks.
    pub async fn verify_content(&self, file_id: &str) -> Result<ContentCheck> {
        let mut check = ContentCheck::default();
        let mut seen: HashMap<String, bool> = HashMap::new();
        for version in self.store.versions(file_id).await? {
            let hash = &version.content_hash;
            if self.cas.has(hash) {
                let matches = match seen.get(hash) {
                    Some(matches) => *matches,
                    None => { let matches = self.cas.verify_object(hash)?; seen.insert(hash.clone(), matches); matches }
                };
                if matches { check.verified += 1; } else { check.mismatched.push(version.number); }
            } else if self.store.archives(hash).await?.is_empty() {
                check.missing.push(version.number);
            } else {
                check.cold += 1;
            }
        }
        Ok(check)
    }
    pub async fn storage_tier(&self, content_hash: &str) -> Result<StorageTier> {
        let local = self.cas.has(content_hash);
        let archives = self.store.archives(content_hash).await?;
        let remote = !archives.is_empty();
        Ok(match (local, remote) {
            (true, false) => StorageTier::HotLocalOnly,
            (true, true) => StorageTier::HotLocalAndColdRemote,
            (false, true) => StorageTier::ColdRemoteOnly,
            (false, false) => StorageTier::Missing,
        })
    }
    pub async fn evict_if_cold_verified(&self, content_hash: &str, provider: &dyn StorageProvider) -> Result<bool> {
        let archives = self.store.archives(content_hash).await?;
        let record = archives.iter().find(|a| a.provider == provider.name());
        if let Some(record) = record {
            let key = load_archive_key()?;
            let data = provider.get(&record.provider_locator).await?;
            open(&data, &key, content_hash)?;
            self.cas.evict(content_hash)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    pub async fn load_version(&self, version_id: &str, provider: Option<&dyn StorageProvider>) -> Result<Vec<u8>> {
        let v = self.store.version(version_id).await?.ok_or_else(|| anyhow!("unknown version"))?;
        if self.cas.has(&v.content_hash) { return self.cas.load_bytes(&v.content_hash, MAX_ARCHIVE_IN_MEMORY); }
        let provider = provider.context("historical content is cold; supply matching provider")?;
        let key = load_archive_key()?;
        let archives = self.store.archives(&v.content_hash).await?;
        let record = archives.iter().find(|a| a.provider == provider.name()).context("no archived location found")?;
        let bytes = open(&provider.get(&record.provider_locator).await?, &key, &v.content_hash)?;
        Ok(bytes)
    }
    pub async fn restore_plan(&self, version_id: &str) -> Result<RestorePlan> {
        let v = self.store.version(version_id).await?.ok_or_else(|| anyhow!("unknown version"))?;
        let file = self.store.list_files().await?.into_iter().find(|x| x.id == v.file_id).ok_or_else(|| anyhow!("unknown resource"))?;
        let target = self.root.join(&file.relative_path);
        let target_exists = target.exists();
        let current_hash = if target_exists { Some(digest_file(&target)?) } else { None };
        let hash_changed = current_hash.as_ref() != Some(&file.current_hash);
        
        // Load both versions for diff preview
        let (diff_preview, changed_sections) = if target_exists && current_hash.as_deref() == Some(&v.content_hash) {
            (None, vec![])
        } else if target_exists {
            // Both current and target version available locally
            let current_bytes = self.cas.load_bytes(&file.current_hash, MAX_STRUCTURED_DIFF_BYTES).unwrap_or_default();
            let target_bytes = self.cas.load_bytes(&v.content_hash, MAX_STRUCTURED_DIFF_BYTES).unwrap_or_default();
            let ext = target.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
            let sections = diff::changed_sections(&current_bytes, &target_bytes, &ext);
            let diff_text = if !current_bytes.is_empty() && !target_bytes.is_empty() && current_bytes.len() <= MAX_STRUCTURED_DIFF_BYTES && target_bytes.len() <= MAX_STRUCTURED_DIFF_BYTES {
                match (std::str::from_utf8(&current_bytes), std::str::from_utf8(&target_bytes)) {
                    (Ok(current_text), Ok(target_text)) => Some((current_text.to_string(), target_text.to_string())),
                    _ => None,
                }
            } else { None };
            (diff_text, sections)
        } else {
            (None, vec![])
        };

        Ok(RestorePlan {
            file_id: file.id,
            file_path: file.relative_path,
            target_version: v.number,
            target_version_id: v.id,
            target_hash: v.content_hash,
            target_size: v.byte_size,
            target_created_at: v.created_at,
            target_actor: v.actor,
            target_reason: v.reason,
            current_version: file.version_no,
            current_hash: file.current_hash,
            target_exists,
            hash_changed,
            diff_preview,
            changed_sections,
            requires_approval: true,
            authorization_valid: true,
            authorization_message: None,
        })
    }
    /// Restores `version_id`; the new version is recorded with actor `restore`. See `restore_as`.
    pub async fn restore(&self, version_id: &str, approve: bool, provider: Option<&dyn StorageProvider>) -> Result<CaptureResult> {
        self.restore_as(version_id, approve, provider, "restore").await
    }
    /// Restores `version_id` and records the new version with `actor`. The actor is recorded only;
    /// `RestorePlan::check_authorization` does not check it yet.
    pub async fn restore_as(&self, version_id: &str, approve: bool, provider: Option<&dyn StorageProvider>, actor: &str) -> Result<CaptureResult> {
        let mut plan = self.restore_plan(version_id).await?;
        plan.check_authorization();
        if !plan.authorization_valid {
            bail!("restore not authorized: {}", plan.authorization_message.unwrap_or_else(|| "unknown reason".to_string()));
        }
        if !approve { bail!("restore requires explicit approval"); }
        self.restore_with_hook(version_id, provider, actor, |_| {}, |_| {}, |_| Ok(()), |_| {}).await
    }
    #[allow(clippy::too_many_arguments)]
    async fn restore_with_hook(&self, version_id: &str, provider: Option<&dyn StorageProvider>, actor: &str, before_backup: impl FnOnce(&Path), before_place: impl FnOnce(&Path), before_capture: impl FnOnce(&Path) -> Result<()>, before_rollback_removal: impl FnOnce(&Path)) -> Result<CaptureResult> {
        let v = self.store.version(version_id).await?.ok_or_else(|| anyhow!("unknown version"))?;
        let file = self.store.list_files().await?.into_iter().find(|f| f.id == v.file_id).ok_or_else(|| anyhow!("file not found"))?;
        let target = self.root.join(&file.relative_path);
        assert_restore_target_inside(&self.root, &target)?;
        if target.exists() && digest_file(&target)? != file.current_hash { bail!(LIVE_CHANGED_MESSAGE); }
        let data = self.load_version(version_id, provider).await?;
        if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
        let name = target.file_name().ok_or_else(|| anyhow!("restore target has no file name"))?;
        let staging = restore_staging_dir(&self.root);
        fs::create_dir_all(&staging)?;
        let staged = |kind: &str| staging.join(name).with_extension(format!("ladon-{kind}-{}", uuid::Uuid::new_v4()));
        let tmp = staged("restore");
        fs::write(&tmp, &data)?;
        let backup = staged("backup");
        before_backup(&target);
        let had_target = target.exists();
        if had_target {
            fs::rename(&target, &backup)?;
            let moved_intact = digest_file(&backup).map(|hash| hash == file.current_hash).unwrap_or(false);
            if !moved_intact {
                let _ = fs::remove_file(&tmp);
                fs::rename(&backup, &target).with_context(|| format!("live file changed during restore and could not be put back; its bytes are at {}", backup.display()))?;
                bail!(LIVE_CHANGED_MESSAGE);
            }
        }
        before_place(&target);
        let placed = place_without_replacing(&tmp, &target);
        let _ = fs::remove_file(&tmp);
        if let Err(e) = placed {
            if e.kind() == io::ErrorKind::AlreadyExists {
                let backup_note = if had_target { format!("; the pre-restore bytes are at {}", backup.display()) } else { String::new() };
                bail!("a file appeared at {} during restore and was left as it is{}", target.display(), backup_note);
            }
            if had_target && place_without_replacing(&backup, &target).is_ok() { let _ = fs::remove_file(&backup); }
            return Err(e.into());
        }
        let captured = match before_capture(&target) {
            Ok(()) => self.capture(&target, actor, &format!("restore from version {}", v.id)).await,
            Err(err) => Err(err),
        };
        match captured {
            Ok(result) => {
                if had_target { let _ = fs::remove_file(&backup); }
                Ok(result)
            }
            Err(err) => {
                let restored_digest = digest(&data);
                let backup_note = if had_target { format!("; the pre-restore bytes are at {}", backup.display()) } else { String::new() };
                let aside = staged("discard");
                let moved_aside = fs::rename(&target, &aside).is_ok();
                let aside_holds_restore = moved_aside && digest_file(&aside).map(|hash| hash == restored_digest).unwrap_or(false);
                if !aside_holds_restore {
                    if moved_aside {
                        fs::rename(&aside, &target).with_context(|| format!("live file changed during rollback and could not be put back; its bytes are at {}", aside.display()))?;
                    }
                    bail!("restore capture failed ({:#}); the live file at {} no longer holds the restored bytes and was left as it is{}", err, target.display(), backup_note);
                }
                before_rollback_removal(&target);
                let _ = fs::remove_file(&aside);
                if had_target && target.exists() {
                    bail!("restore capture failed ({:#}); an edit was written to {} during rollback and was left as it is{}", err, target.display(), backup_note);
                }
                if had_target { let _ = fs::rename(&backup, &target); }
                Err(err)
            }
        }
    }
    pub(crate) fn verify_commit_target(&self, relative_path: &str) -> Result<PathBuf> {
        if relative_path.is_empty()
            || relative_path.starts_with('/')
            || relative_path.starts_with('\\')
        {
            bail!("commit target must be workspace-relative: {relative_path}");
        }
        for part in relative_path.split(['/', '\\']) {
            if part == ".." || part.contains(':') {
                bail!("commit target contains forbidden path segment: {relative_path}");
            }
            if part.eq_ignore_ascii_case(".ladon") || part.eq_ignore_ascii_case(".git") {
                bail!("commit target inside internal folder is forbidden: {relative_path}");
            }
        }
        let norm = normalise_relative(relative_path);
        if norm.is_empty() {
            bail!("commit target path is empty");
        }
        let mut current = self.root.clone();
        for seg in norm.split('/') {
            if seg.eq_ignore_ascii_case(".ladon") || seg.eq_ignore_ascii_case(".git") {
                bail!("commit target inside internal folder is forbidden: {norm}");
            }
            current.push(seg);
            let meta = fs::symlink_metadata(&current).with_context(|| {
                format!("commit target component unavailable: {}", current.display())
            })?;
            if is_reparse_point(&meta) {
                bail!(
                    "commit target passes through a symlink or junction: {}",
                    current.display()
                );
            }
        }
        let root_canon = self.root.canonicalize()?;
        let parent_canon = current
            .parent()
            .ok_or_else(|| anyhow!("commit target has no parent directory"))?
            .canonicalize()?;
        if !parent_canon.starts_with(&root_canon) {
            bail!("commit target escapes the workspace: {}", current.display());
        }
        Ok(current)
    }

    pub async fn commit_text(
        &self,
        relative_path: &str,
        expected_hash: &str,
        bytes: &[u8],
        actor: &str,
        reason: &str,
        stage_path: &Path,
        backup_path: &Path,
    ) -> Result<CaptureResult> {
        self.commit_text_with_hook(
            relative_path,
            expected_hash,
            bytes,
            actor,
            reason,
            stage_path,
            backup_path,
            &NoopCommitHooks,
        )
        .await
    }

    pub async fn commit_text_with_hook(
        &self,
        relative_path: &str,
        expected_hash: &str,
        bytes: &[u8],
        actor: &str,
        reason: &str,
        stage_path: &Path,
        backup_path: &Path,
        hooks: &dyn CommitHooks,
    ) -> Result<CaptureResult> {
        let target = self.verify_commit_target(relative_path)?;
        let stage_dir = commit_staging_dir(&self.root);
        check_stage_location(&stage_dir, stage_path, "stage")?;
        check_stage_location(&stage_dir, backup_path, "backup")?;
        if digest_file(&target)? != expected_hash {
            bail!(LIVE_CHANGED_MESSAGE);
        }
        fs::create_dir_all(&stage_dir)?;
        if backup_path.exists() {
            bail!("commit backup already exists at {}", backup_path.display());
        }
        fs::write(stage_path, bytes)?;
        if let Err(err) = hooks.before_backup(&target).await {
            if err.downcast_ref::<SimulatedCommitCrash>().is_none() {
                let _ = fs::remove_file(stage_path);
            }
            return Err(err);
        }
        if let Err(err) = fs::rename(&target, backup_path) {
            let _ = fs::remove_file(stage_path);
            return Err(err.into());
        }
        let moved_intact = digest_file(backup_path)
            .map(|h| h == expected_hash)
            .unwrap_or(false);
        if !moved_intact {
            let _ = fs::remove_file(stage_path);
            let _ = place_without_replacing(backup_path, &target);
            let _ = fs::remove_file(backup_path);
            bail!(LIVE_CHANGED_MESSAGE);
        }
        if let Err(err) = hooks.before_place(&target).await {
            if err.downcast_ref::<SimulatedCommitCrash>().is_none() {
                let _ = fs::remove_file(stage_path);
                if place_without_replacing(backup_path, &target).is_ok() {
                    let _ = fs::remove_file(backup_path);
                }
            }
            return Err(err);
        }
        let placed = place_without_replacing(stage_path, &target);
        let _ = fs::remove_file(stage_path);
        if let Err(err) = placed {
            if err.kind() == io::ErrorKind::AlreadyExists {
                bail!(
                    "a file appeared at {} during commit; pre-commit bytes are at {}",
                    target.display(),
                    backup_path.display()
                );
            }
            if place_without_replacing(backup_path, &target).is_ok() {
                let _ = fs::remove_file(backup_path);
            }
            return Err(err.into());
        }
        let captured = match hooks.before_capture(&target).await {
            Ok(()) => self.capture(&target, actor, reason).await,
            Err(err) => Err(err),
        };
        match captured {
            Ok(result) => {
                let _ = fs::remove_file(backup_path);
                Ok(result)
            }
            Err(err) => {
                if err.downcast_ref::<SimulatedCommitCrash>().is_some() {
                    return Err(err);
                }
                let expected_new = digest(bytes);
                let aside = stage_path.with_extension("discard");
                let moved_aside = fs::rename(&target, &aside).is_ok();
                let aside_holds_new = moved_aside
                    && digest_file(&aside)
                        .map(|h| h == expected_new)
                        .unwrap_or(false);
                if !aside_holds_new {
                    if moved_aside {
                        fs::rename(&aside, &target).with_context(|| {
                            format!(
                                "live file changed during rollback and could not be restored; bytes at {}",
                                aside.display()
                            )
                        })?;
                    }
                    bail!(
                        "commit capture failed ({:#}); live file at {} was preserved; pre-commit bytes are at {}",
                        err,
                        target.display(),
                        backup_path.display()
                    );
                }
                let _ = hooks.before_rollback_removal(&target).await;
                let _ = fs::remove_file(&aside);
                if target.exists() {
                    bail!(
                        "commit capture failed ({:#}); a live edit at {} was preserved; pre-commit bytes are at {}",
                        err,
                        target.display(),
                        backup_path.display()
                    );
                }
                if place_without_replacing(backup_path, &target).is_ok() {
                    let _ = fs::remove_file(backup_path);
                }
                Err(err)
            }
        }
    }
}

#[async_trait::async_trait]
pub trait CommitHooks: Send + Sync {
    async fn before_backup(&self, _target: &Path) -> Result<()> { Ok(()) }
    async fn before_place(&self, _target: &Path) -> Result<()> { Ok(()) }
    async fn before_capture(&self, _target: &Path) -> Result<()> { Ok(()) }
    async fn before_rollback_removal(&self, _target: &Path) -> Result<()> { Ok(()) }
}

struct NoopCommitHooks;

#[async_trait::async_trait]
impl CommitHooks for NoopCommitHooks {}

#[derive(Debug)]
pub struct SimulatedCommitCrash(pub &'static str);

impl std::fmt::Display for SimulatedCommitCrash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "simulated crash: {}", self.0)
    }
}

impl std::error::Error for SimulatedCommitCrash {}

pub(crate) fn digest_path(path: &Path) -> Result<String> {
    digest_file(path)
}

pub(crate) fn place_file_without_replacing(src: &Path, dst: &Path) -> io::Result<()> {
    place_without_replacing(src, dst)
}

fn check_stage_location(stage_dir: &Path, path: &Path, label: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("{label} path must sit inside .ladon/stage: {}", path.display()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("{label} path has invalid file name"))?;
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        bail!("{label} file name is invalid: {name}");
    }
    if parent != stage_dir {
        bail!("{label} must live in {}, got {}", stage_dir.display(), path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_sections_keeps_the_first_keys_and_counts_the_rest() {
        let short: Vec<String> = (0..3).map(|i| format!("H1:{i}#1")).collect();
        assert_eq!(bounded_sections(short.clone()), short, "a short list is kept whole");
        let long: Vec<String> = (0..MAX_STORED_SECTIONS + 5).map(|i| format!("H1:{i}#1")).collect();
        let kept = bounded_sections(long.clone());
        assert_eq!(kept.len(), MAX_STORED_SECTIONS + 1);
        assert_eq!(kept[..MAX_STORED_SECTIONS], long[..MAX_STORED_SECTIONS]);
        assert_eq!(kept.last().unwrap(), "…另有 5 个小节");
    }

    #[tokio::test]
    async fn restore_rolls_back_when_live_file_changes_after_digest_check() {
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("x.txt");
        fs::write(&file, "one").unwrap();
        let first = e.capture(&file, "human", "v1").await.unwrap();
        fs::write(&file, "two").unwrap();
        e.capture(&file, "human", "v2").await.unwrap();

        let version_id = first.version_id.clone().unwrap();
        let outcome = e
            .restore_with_hook(&version_id, None, "restore", |path| fs::write(path, "live edit").unwrap(), |_| {}, |_| Ok(()), |_| {})
            .await;

        let err = match outcome {
            Ok(_) => panic!("restore replaced a live edit made after the digest check"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("live file changed outside ledger"), "{err}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "live edit");
        let events = e.store.events(&first.file_id).await.unwrap();
        let kinds: Vec<&str> = events.iter().map(|ev| ev.kind.as_str()).collect();
        assert_eq!(kinds, vec!["created", "modified"], "a rolled-back restore must not be recorded");
        let leftovers: Vec<String> = fs::read_dir(restore_staging_dir(tmp.path()))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("ladon-restore") || name.contains("ladon-backup"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn restore_keeps_live_edit_when_capture_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("x.txt");
        fs::write(&file, "one").unwrap();
        let first = e.capture(&file, "human", "v1").await.unwrap();
        fs::write(&file, "two").unwrap();
        e.capture(&file, "human", "v2").await.unwrap();

        let version_id = first.version_id.clone().unwrap();
        let outcome = e
            .restore_with_hook(&version_id, None, "restore", |_| {}, |_| {}, |path| {
                fs::write(path, "live edit").unwrap();
                Err(anyhow!("simulated capture failure"))
            }, |_| {})
            .await;

        let err = match outcome {
            Ok(_) => panic!("a failed capture must not report a restore"),
            Err(err) => err,
        };
        assert_eq!(fs::read_to_string(&file).unwrap(), "live edit", "the rollback must not discard a live edit");
        let backups: Vec<PathBuf> = fs::read_dir(restore_staging_dir(&e.root))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("x.ladon-backup-"))
            .collect();
        assert_eq!(backups.len(), 1, "the pre-restore bytes must stay in a backup: {backups:?}");
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "two");
        assert!(err.to_string().contains(&backups[0].display().to_string()), "{err}");
    }

    #[tokio::test]
    async fn restore_keeps_edit_written_during_rollback() {
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("x.txt");
        fs::write(&file, "one").unwrap();
        let first = e.capture(&file, "human", "v1").await.unwrap();
        fs::write(&file, "two").unwrap();
        e.capture(&file, "human", "v2").await.unwrap();

        let version_id = first.version_id.clone().unwrap();
        let outcome = e
            .restore_with_hook(
                &version_id,
                None,
                "restore",
                |_| {},
                |_| {},
                |_| Err(anyhow!("simulated capture failure")),
                |path| fs::write(path, "user edit").unwrap(),
            )
            .await;

        let err = match outcome {
            Ok(_) => panic!("a failed capture must not report a restore"),
            Err(err) => err,
        };
        assert_eq!(fs::read_to_string(&file).unwrap(), "user edit", "the rollback must not remove an edit written during rollback");
        let backups: Vec<PathBuf> = fs::read_dir(restore_staging_dir(&e.root))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("x.ladon-backup-"))
            .collect();
        assert_eq!(backups.len(), 1, "the pre-restore bytes must stay in a backup: {backups:?}");
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "two");
        assert!(err.to_string().contains(&backups[0].display().to_string()), "{err}");
    }

    #[tokio::test]
    async fn restore_keeps_temporary_files_out_of_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("x.txt");
        fs::write(&file, "one").unwrap();
        let first = e.capture(&file, "human", "v1").await.unwrap();
        fs::write(&file, "two").unwrap();
        e.capture(&file, "human", "v2").await.unwrap();

        let mut seen_in_root: Vec<String> = Vec::new();
        let version_id = first.version_id.clone().unwrap();
        let outcome = e
            .restore_with_hook(&version_id, None, "restore", |_| {}, |_| {}, |_| {
                for entry in fs::read_dir(tmp.path()).unwrap() {
                    let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                    if ["ladon-backup", "ladon-restore", "ladon-discard"].iter().any(|marker| name.contains(marker)) {
                        seen_in_root.push(name);
                    }
                }
                Ok(())
            }, |_| {})
            .await;

        outcome.expect("restore should succeed");
        assert_eq!(fs::read_to_string(&file).unwrap(), "one");
        assert!(seen_in_root.is_empty(), "restore left temporary files in the workspace root: {seen_in_root:?}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn restore_succeeds_when_backup_cannot_be_removed() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("x.txt");
        fs::write(&file, "one").unwrap();
        let first = e.capture(&file, "human", "v1").await.unwrap();
        fs::write(&file, "two").unwrap();
        e.capture(&file, "human", "v2").await.unwrap();

        let mut held_backup = None;
        let version_id = first.version_id.clone().unwrap();
        let outcome = e
            .restore_with_hook(&version_id, None, "restore", |_| {}, |_| {}, |_| {
                let backup = fs::read_dir(restore_staging_dir(tmp.path()))
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("x.ladon-backup-"))
                    .unwrap();
                held_backup = Some(fs::OpenOptions::new().read(true).share_mode(0).open(&backup).unwrap());
                Ok(())
            }, |_| {})
            .await;

        let restored = outcome.expect("the restored version is already recorded, so a backup that cannot be removed must not fail the restore");
        assert_eq!(restored.status, "captured");
        assert!(restored.version_id.is_some());
        assert_eq!(fs::read_to_string(&file).unwrap(), "one");
        drop(held_backup);
        let backups: Vec<PathBuf> = fs::read_dir(restore_staging_dir(tmp.path()))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("x.ladon-backup-"))
            .collect();
        assert_eq!(backups.len(), 1, "the pre-restore bytes must stay in the backup: {backups:?}");
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "two");
    }

    #[tokio::test]
    async fn restore_does_not_replace_file_created_during_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("x.txt");
        fs::write(&file, "one").unwrap();
        let first = e.capture(&file, "human", "v1").await.unwrap();
        fs::write(&file, "two").unwrap();
        e.capture(&file, "human", "v2").await.unwrap();

        let version_id = first.version_id.clone().unwrap();
        let outcome = e
            .restore_with_hook(&version_id, None, "restore", |_| {}, |path| fs::write(path, "user bytes").unwrap(), |_| Ok(()), |_| {})
            .await;

        assert_eq!(fs::read_to_string(&file).unwrap(), "user bytes", "restore replaced a file created during restore");
        let err = match outcome {
            Ok(_) => panic!("a restore that cannot place the restored file must not report success"),
            Err(err) => err,
        };
        let backups: Vec<PathBuf> = fs::read_dir(restore_staging_dir(&e.root))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("x.ladon-backup-"))
            .collect();
        assert_eq!(backups.len(), 1, "the pre-restore bytes must stay in a backup: {backups:?}");
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "two");
        assert!(err.to_string().contains(&backups[0].display().to_string()), "{err}");
        assert!(err.to_string().contains(&e.root.join("x.txt").display().to_string()), "{err}");
        let events = e.store.events(&first.file_id).await.unwrap();
        let kinds: Vec<&str> = events.iter().map(|ev| ev.kind.as_str()).collect();
        assert_eq!(kinds, vec!["created", "modified"], "a restore that failed to place its file must not be recorded");
    }

    #[test]
    fn copy_without_replacing_keeps_existing_target() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.txt");
        let dst = tmp.path().join("dst.txt");
        fs::write(&src, "restored").unwrap();
        fs::write(&dst, "user bytes").unwrap();

        let err = copy_without_replacing(&src, &dst).expect_err("an existing target must not be replaced");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
        assert_eq!(fs::read_to_string(&dst).unwrap(), "user bytes");

        let fresh = tmp.path().join("fresh.txt");
        copy_without_replacing(&src, &fresh).unwrap();
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "restored");
    }

    #[tokio::test]
    async fn scan_records_no_deletion_when_walk_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("kept.txt");
        fs::write(&file, "one").unwrap();
        e.capture(&file, "human", "v1").await.unwrap();

        let walk = walkdir::WalkDir::new(tmp.path().join("unlistable")).into_iter();
        let outcome = e.scan_walk(walk, "scanner").await;

        let record = e.file_by_path("kept.txt").await.unwrap();
        assert!(!record.deleted, "a walk error must not mark a tracked file deleted");
        let err = outcome.expect_err("the scan must report the walk error");
        assert!(err.to_string().contains("failed to scan the workspace"), "{err}");
    }

    #[test]
    fn normalise_relative_drops_dot_components() {
        assert_eq!(normalise_relative(r".\docs\a.md"), "docs/a.md");
        assert_eq!(normalise_relative("./docs/a.md"), "docs/a.md");
        assert_eq!(normalise_relative("docs//a.md"), "docs/a.md");
        assert_eq!(normalise_relative(r"docs\a.md"), "docs/a.md");
    }

    #[tokio::test]
    async fn digest_file_matches_whole_file_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("large.bin");
        let first: Vec<u8> = (0..300 * 1024).map(|i| (i % 251) as u8).collect();
        fs::write(&path, &first).unwrap();
        assert_eq!(digest_file(&path).unwrap(), digest(&first));

        let empty = tmp.path().join("empty.bin");
        fs::write(&empty, b"").unwrap();
        assert_eq!(digest_file(&empty).unwrap(), digest(b""));

        let _env = crate::policy::lock_global_ignore();
        let e = Engine::init(tmp.path()).await.unwrap();
        let captured = e.capture(&path, "human", "v1").await.unwrap();
        fs::write(&path, vec![7u8; 300 * 1024]).unwrap();
        e.capture(&path, "human", "v2").await.unwrap();

        let restored = e.restore(captured.version_id.as_deref().unwrap(), true, None).await.unwrap();
        assert_eq!(restored.status, "captured");
        assert_eq!(fs::read(&path).unwrap(), first);
    }

    fn backdate_last_scan(e: &Engine) {
        e.rules.lock().unwrap().last_scan = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
    }

    fn wait_for_background_scan(e: &Engine) {
        let started = Instant::now();
        loop {
            let finished = e.rules.lock().unwrap().inflight.as_ref().map_or(true, |p| p.is_ready());
            if finished {
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(30), "background rule scan did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[tokio::test]
    async fn ut_nested_rule_edit_is_applied_by_background_scan() {
        let _env = crate::policy::lock_global_ignore();
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(".LADONignore"), "").unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("sub").join("a.txt"), "nested one").unwrap();
        e.capture(&tmp.path().join("sub").join("a.txt"), "human", "ut859").await.unwrap();
        let file = e.file_by_path("sub/a.txt").await.unwrap();
        assert!(e.remote_read_allowed(&file).await.unwrap());

        fs::write(tmp.path().join("sub").join(".LADONignore"), "a.txt\n").unwrap();
        backdate_last_scan(&e);
        let base = e.rule_traversals();
        assert!(e.remote_read_allowed(&file).await.unwrap(), "the rules in force stay in use while the new ones load");
        assert_eq!(e.rule_traversals(), base + 1, "the nested edit starts one background traversal");
        e.remote_read_allowed(&file).await.unwrap();
        assert_eq!(e.rule_traversals(), base + 1);

        wait_for_background_scan(&e);
        assert!(!e.remote_read_allowed(&file).await.unwrap(), "the finished traversal is in force after the next call");
        assert_eq!(e.rule_traversals(), base + 1);
    }

    #[tokio::test]
    async fn ut_failed_nested_scan_denies_until_fixed() {
        let _env = crate::policy::lock_global_ignore();
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(".LADONignore"), "").unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("sub").join("b.txt"), "nested two").unwrap();
        e.capture(&tmp.path().join("sub").join("b.txt"), "human", "ut859").await.unwrap();
        let file = e.file_by_path("sub/b.txt").await.unwrap();

        fs::write(tmp.path().join("sub").join(".LADONignore"), "[z-a]\n").unwrap();
        backdate_last_scan(&e);
        let base = e.rule_traversals();
        e.remote_read_allowed(&file).await.unwrap();
        assert_eq!(e.rule_traversals(), base + 1);
        wait_for_background_scan(&e);
        assert!(!e.remote_read_allowed(&file).await.unwrap(), "a failed nested traversal refuses transfers");

        fs::write(tmp.path().join("sub").join(".LADONignore"), "# fixed\n").unwrap();
        backdate_last_scan(&e);
        assert!(!e.remote_read_allowed(&file).await.unwrap(), "the failed rules stay in force until a traversal succeeds");
        assert_eq!(e.rule_traversals(), base + 2);
        wait_for_background_scan(&e);
        assert!(e.remote_read_allowed(&file).await.unwrap(), "the repaired traversal restores transfers");
        assert_eq!(e.rule_traversals(), base + 2);
    }

    #[tokio::test]
    async fn ut_reload_policy_discards_a_finished_older_traversal() {
        let _env = crate::policy::lock_global_ignore();
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(".LADONignore"), "").unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("sub").join("a.txt"), "nested one").unwrap();
        e.capture(&tmp.path().join("sub").join("a.txt"), "human", "tc1042").await.unwrap();
        let file = e.file_by_path("sub/a.txt").await.unwrap();

        backdate_last_scan(&e);
        assert!(e.remote_read_allowed(&file).await.unwrap());
        wait_for_background_scan(&e);

        fs::write(tmp.path().join("sub").join(".LADONignore"), "a.txt\n").unwrap();
        e.reload_policy().unwrap();
        assert!(
            !e.remote_read_allowed(&file).await.unwrap(),
            "the rule set that reload_policy started stays in force; the older traversal is not installed over it"
        );
    }

    #[tokio::test]
    async fn ut_verify_content_reports_mismatched_and_missing_objects() {
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("doc.md");
        fs::write(&file, "# Doc\nv1\n").unwrap();
        let first = e.capture(&file, "human", "v1").await.unwrap();
        fs::write(&file, "# Doc\nv2\n").unwrap();
        let second = e.capture(&file, "human", "v2").await.unwrap();
        let check = e.verify_content(&first.file_id).await.unwrap();
        assert_eq!(check, ContentCheck { verified: 2, ..ContentCheck::default() });
        assert!(check.is_intact());

        let v1 = e.store.version(first.version_id.as_deref().unwrap()).await.unwrap().unwrap();
        let v2 = e.store.version(second.version_id.as_deref().unwrap()).await.unwrap().unwrap();
        let replacement = zstd::stream::encode_all(&b"tampered"[..], 3).unwrap();
        fs::write(e.cas.local_object_path(&v1.content_hash).unwrap(), replacement).unwrap();
        e.cas.evict(&v2.content_hash).unwrap();
        let check = e.verify_content(&first.file_id).await.unwrap();
        assert_eq!(check.mismatched, vec![1]);
        assert_eq!(check.missing, vec![2]);
        assert_eq!(check.verified, 0);
        assert!(!check.is_intact());
    }

    #[tokio::test]
    async fn ut_restore_as_records_the_given_actor() {
        let tmp = tempfile::tempdir().unwrap();
        let e = Engine::init(tmp.path()).await.unwrap();
        let file = tmp.path().join("doc.md");
        fs::write(&file, "one").unwrap();
        let first = e.capture(&file, "human", "v1").await.unwrap();
        fs::write(&file, "two").unwrap();
        e.capture(&file, "human", "v2").await.unwrap();
        let restored = e.restore_as(first.version_id.as_deref().unwrap(), true, None, "alice").await.unwrap();
        let version = e.store.version(restored.version_id.as_deref().unwrap()).await.unwrap().unwrap();
        assert_eq!(version.actor, "alice");
        let events = e.store.events(&first.file_id).await.unwrap();
        assert_eq!(events.last().unwrap().actor, "alice");
    }
}
