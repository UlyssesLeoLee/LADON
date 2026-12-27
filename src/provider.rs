//! Provider adapters are addressable by content hash, not by user path.
//! Every remote payload is encrypted before entering this interface.
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde_json::json;
use std::{path::{Path,PathBuf},fs,sync::Mutex,time::{Duration,Instant}};
use crate::crypto::is_digest;
use crate::google_oauth;
use crate::app_settings::FolderDefaults;
use crate::storage_rules::ArchiveMode;

#[async_trait]
pub trait StorageProvider: Send+Sync {
    fn name(&self)->&str;
    async fn put(&self,hash:&str,encrypted:&[u8])->Result<String>;
    async fn get(&self,locator:&str)->Result<Vec<u8>>;
    async fn delete(&self,locator:&str)->Result<()>;
}

#[derive(Clone)]
pub struct FilesystemProvider { name:String, root:PathBuf }
impl FilesystemProvider {
    pub fn new(name:impl Into<String>,root:PathBuf)->Self{Self{name:name.into(),root}}
    fn target(&self,hash:&str)->Result<PathBuf>{
        if !is_digest(hash){bail!("invalid content hash");}
        Ok(self.root.join(&hash[..2]).join(format!("{hash}.ladon")))
    }
}
#[async_trait]
impl StorageProvider for FilesystemProvider {
    fn name(&self)->&str{&self.name}
    async fn put(&self,hash:&str,encrypted:&[u8])->Result<String>{
        let target=self.target(hash)?;fs::create_dir_all(target.parent().unwrap())?;
        if !target.exists(){
            let tmp=target.with_extension("ladon.pending");
            fs::write(&tmp,encrypted)?;fs::rename(tmp,&target)?;
        }
        Ok(hash.to_string())
    }
    async fn get(&self,locator:&str)->Result<Vec<u8>>{Ok(fs::read(self.target(locator)?)?)}
    async fn delete(&self,locator:&str)->Result<()>{
        let p=self.target(locator)?;if p.exists(){fs::remove_file(p)?;}Ok(())
    }
}

/// NAS Provider: treats a mounted NAS directory as a filesystem provider.
/// Future: support SMB/WebDAV via smbclient or davfs2 mount integration.
#[derive(Clone)]
pub struct NasProvider { name:String, root:PathBuf }
impl NasProvider {
    pub fn new(name:impl Into<String>,root:PathBuf)->Self{Self{name:name.into(),root}}
    fn target(&self,hash:&str)->Result<PathBuf>{
        if !is_digest(hash){bail!("invalid content hash");}
        Ok(self.root.join(&hash[..2]).join(format!("{hash}.ladon")))
    }
    /// Verify the NAS mount is accessible by checking the root directory.
    pub fn verify_mount(&self)->Result<()>{
        if !self.root.exists(){
            bail!("NAS mount not accessible at {}", self.root.display());
        }
        if !self.root.is_dir(){
            bail!("NAS mount path is not a directory: {}", self.root.display());
        }
        // Try to create a test file to verify write access
        let test_file = self.root.join(".ladon_nas_write_test");
        fs::write(&test_file, b"test")?;
        fs::remove_file(&test_file)?;
        Ok(())
    }
}
#[async_trait]
impl StorageProvider for NasProvider {
    fn name(&self)->&str{&self.name}
    async fn put(&self,hash:&str,encrypted:&[u8])->Result<String>{
        let target=self.target(hash)?;fs::create_dir_all(target.parent().unwrap())?;
        if !target.exists(){
            let tmp=target.with_extension("ladon.pending");
            fs::write(&tmp,encrypted)?;fs::rename(tmp,&target)?;
        }
        Ok(hash.to_string())
    }
    async fn get(&self,locator:&str)->Result<Vec<u8>>{Ok(fs::read(self.target(locator)?)?)}
    async fn delete(&self,locator:&str)->Result<()>{
        let p=self.target(locator)?;if p.exists(){fs::remove_file(p)?;}Ok(())
    }
}

/// Where a Drive request gets its bearer token. A sign-in caches the refreshed access token until shortly before it
/// expires, or until Drive answers 401.
enum TokenSource { Fixed(String), SignIn { client:google_oauth::OAuthClient, refresh_token:String, cache:Mutex<TokenCache> } }

/// A cached access token is dropped this long before Google says it expires.
const TOKEN_EXPIRY_MARGIN:Duration=Duration::from_secs(60);

/// Access token of a sign-in with the instant after which it is no longer used. Time is passed in, so tests can
/// use a fake clock.
#[derive(Default)]
struct TokenCache { entry:Option<(String,Instant)> }
impl TokenCache {
    fn get(&self,now:Instant)->Option<String>{
        self.entry.as_ref().filter(|(_,until)|now<*until).map(|(token,_)|token.clone())
    }
    /// Keeps `token` for `expires_in` seconds less the margin. A lifetime within the margin, or an unknown lifetime
    /// (0), is not cached.
    fn store(&mut self,token:String,expires_in:u64,now:Instant){
        let life=Duration::from_secs(expires_in).saturating_sub(TOKEN_EXPIRY_MARGIN);
        self.entry=if life.is_zero(){None}else{Some((token,now+life))};
    }
    fn clear(&mut self){self.entry=None;}
}

pub struct GoogleDriveProvider { pub folder_id:Option<String>, pub use_appdata:bool, token_source:TokenSource, client:reqwest::Client, upload_client:reqwest::Client }
impl GoogleDriveProvider {
    pub fn new(access_token:String,folder_id:Option<String>)->Result<Self>{
        if access_token.trim().is_empty(){bail!("OAuth access token required");}
        Self::with_source(TokenSource::Fixed(access_token),folder_id)
    }
    /// Uses a stored sign-in. The client ID comes from the environment; no request is sent here.
    pub fn from_sign_in(refresh_token:String,folder_id:Option<String>)->Result<Self>{
        if refresh_token.trim().is_empty(){bail!("stored sign-in is unreadable");}
        let client=google_oauth::OAuthClient::from_env()?;
        Self::with_source(TokenSource::SignIn{client,refresh_token,cache:Mutex::new(TokenCache::default())},folder_id)
    }
    fn with_source(token_source:TokenSource,folder_id:Option<String>)->Result<Self>{
        Ok(Self{folder_id,use_appdata:false,token_source,
            client:http_client(DRIVE_CONNECT_TIMEOUT,Some(DRIVE_READ_TIMEOUT))?,
            upload_client:http_client(DRIVE_CONNECT_TIMEOUT,None)?})
    }
    /// Returns the bearer token. A sign-in reuses the cached access token while it is valid and otherwise refreshes
    /// it, checking that the sign-in grants the scope of the storage mode.
    async fn bearer(&self)->Result<String>{
        match &self.token_source {
            TokenSource::Fixed(token)=>Ok(token.clone()),
            TokenSource::SignIn{client,refresh_token,cache}=>{
                let cached=lock_cache(cache).get(Instant::now());
                if let Some(token)=cached {return Ok(token);}
                let tokens=google_oauth::refresh_tokens(client,refresh_token).await?;
                google_oauth::check_granted_scope(tokens.scope.as_deref(),google_oauth::required_scope(self.use_appdata))?;
                lock_cache(cache).store(tokens.access_token.clone(),tokens.expires_in,Instant::now());
                Ok(tokens.access_token)
            }
        }
    }
    /// Drops the cached access token. Returns false when the token cannot be renewed (a fixed token).
    fn invalidate_token(&self)->bool{
        match &self.token_source {
            TokenSource::Fixed(_)=>false,
            TokenSource::SignIn{cache,..}=>{lock_cache(cache).clear();true}
        }
    }
    /// Runs one Drive request with retries. A 401 answer drops the cached token and the request is run once more with
    /// a freshly refreshed token.
    async fn authorized<F,Fut,T>(&self,mut request:F)->Result<T>
    where F:FnMut(String)->Fut, Fut:std::future::Future<Output=Result<T>>
    {
        let token=self.bearer().await?;
        match drive_retry(||request(token.clone())).await {
            Err(e) if http_status(&e)==Some(401) && self.invalidate_token() => {
                let token=self.bearer().await?;
                drive_retry(||request(token.clone())).await
            }
            other=>other,
        }
    }
    pub fn set_appdata(mut self, enabled:bool)->Result<Self>{
        if enabled && self.folder_id.is_some(){bail!("appDataFolder and regular Drive folder are mutually exclusive");}
        self.use_appdata=enabled;Ok(self)
    }
    fn validate_id(id:&str)->Result<()> {
        if id.is_empty()||id.len()>256||!id.bytes().all(|c|c.is_ascii_alphanumeric()||c==b'_'||c==b'-') {
            bail!("unsafe Google Drive file ID");
        }
        Ok(())
    }
}

fn lock_cache(cache:&Mutex<TokenCache>)->std::sync::MutexGuard<'_,TokenCache>{
    cache.lock().unwrap_or_else(|poisoned|poisoned.into_inner())
}

/// Retry configuration for Google Drive operations.
const DRIVE_MAX_RETRIES: u32 = 3;
const DRIVE_BASE_RETRY_DELAY_MS: u64 = 500;

/// HTTP status carried by a failed Drive request, if the error is an HTTP status error.
fn http_status(e:&anyhow::Error)->Option<u16>{
    e.downcast_ref::<reqwest::Error>().and_then(|r|r.status()).map(|s|s.as_u16())
}

/// Statuses worth a retry: request timeout, rate limit and server errors. Every other 4xx is final.
fn retryable_status(status:u16)->bool{
    status==408 || status==429 || (500..=599).contains(&status)
}

/// A Drive error is retried only for a transport failure (connect, timeout, interrupted transfer) or a retryable
/// status. A reply that could not be decoded is final: Drive may already have acted on the request.
fn is_retryable(e:&anyhow::Error)->bool{
    match e.downcast_ref::<reqwest::Error>() {
        Some(r)=>match r.status() {
            Some(status)=>retryable_status(status.as_u16()),
            None=>!r.is_decode() && !r.is_builder() && !r.is_redirect(),
        },
        None=>false,
    }
}

/// Runs `f` up to `DRIVE_MAX_RETRIES` times while its error is retryable (see `is_retryable`).
async fn drive_retry<F, Fut, T>(mut f: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut attempt = 0;
    loop {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) => {
                attempt += 1;
                if attempt >= DRIVE_MAX_RETRIES || !is_retryable(&e) {
                    return Err(e);
                }
                // Exponential backoff with jitter
                let delay = DRIVE_BASE_RETRY_DELAY_MS * (1u64 << (attempt - 1));
                let jitter = rand::random::<u64>() % 250;
                tokio::time::sleep(Duration::from_millis(delay + jitter)).await;
            }
        }
    }
}

#[async_trait]
impl StorageProvider for GoogleDriveProvider {
    fn name(&self)->&str{"google_drive"}
    async fn put(&self,hash:&str,encrypted:&[u8])->Result<String>{
        if !is_digest(hash){bail!("invalid digest");}
        let mut meta=json!({"name":format!("{hash}.ladon"),"mimeType":"application/octet-stream"});
        if self.use_appdata {meta["parents"]=json!(["appDataFolder"]);} else if let Some(folder)=&self.folder_id {Self::validate_id(folder)?;meta["parents"]=json!([folder]);}
        // Drive v3 resumable upload: POST metadata, then PUT complete payload.
        // Retry safety: a retried session-creation POST at worst leaves an unused session, which creates no file and
        // expires. The PUT is retried only against the same session URI, so one put yields at most one file; the put
        // never starts a second session after the PUT has been sent.
        let meta=&meta;
        let res = self.authorized(|token| async move {
            self.client.post("https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&fields=id")
                .bearer_auth(&token)
                .header("X-Upload-Content-Type","application/octet-stream")
                .header("X-Upload-Content-Length",encrypted.len().to_string())
                .json(meta).send().await?.error_for_status()
                .map_err(anyhow::Error::from)
        }).await?;
        let loc=res.headers().get(reqwest::header::LOCATION)
            .context("Drive did not return resumable session location")?.to_str()?.to_string();
        if !loc.starts_with("https://www.googleapis.com/") && !loc.starts_with("https://www.google.com/") {
            bail!("unexpected upload location origin");
        }
        let loc=&loc;
        let reply:DriveCreate = self.authorized(|token| async move {
            self.upload_client.put(loc).bearer_auth(&token)
                .header(reqwest::header::CONTENT_TYPE,"application/octet-stream")
                .timeout(upload_deadline(encrypted.len()))
                .body(encrypted.to_vec()).send().await?.error_for_status()?.json().await
                .map_err(anyhow::Error::from)
        }).await?;
        Self::validate_id(&reply.id)?;
        Ok(reply.id)
    }
    async fn get(&self,locator:&str)->Result<Vec<u8>>{
        Self::validate_id(locator)?;
        let url=format!("https://www.googleapis.com/drive/v3/files/{locator}?alt=media");
        let url=&url;
        let r = self.authorized(|token| async move {
            self.client.get(url).bearer_auth(&token).send().await?.error_for_status()
                .map_err(anyhow::Error::from)
        }).await?;
        Ok(r.bytes().await?.to_vec())
    }
    async fn delete(&self,_locator:&str)->Result<()>{
        bail!("remote deletion disabled in prototype; retention/approval adapter required")
    }
}
/// Connect timeout for every Drive request.
const DRIVE_CONNECT_TIMEOUT:Duration=Duration::from_secs(30);
/// Longest wait for response headers or for the next body chunk. A progressing transfer is not cut off.
const DRIVE_READ_TIMEOUT:Duration=Duration::from_secs(60);
/// Upload deadline: base plus one second per MIN_UPLOAD_BYTES_PER_SEC bytes.
const UPLOAD_BASE_DEADLINE:Duration=Duration::from_secs(180);
const MIN_UPLOAD_BYTES_PER_SEC:usize=64*1024;

/// Builds a Drive HTTP client. `read` bounds each wait for response data; `None` leaves it unbounded.
fn http_client(connect:Duration,read:Option<Duration>)->Result<reqwest::Client>{
    let builder=reqwest::Client::builder().connect_timeout(connect);
    let builder=match read { Some(t)=>builder.read_timeout(t), None=>builder };
    Ok(builder.build()?)
}
/// Per-request deadline for a resumable upload of `len` bytes. The PUT is answered only after its whole body is sent,
/// so a read timeout cannot bound it.
fn upload_deadline(len:usize)->Duration{
    UPLOAD_BASE_DEADLINE+Duration::from_secs((len/MIN_UPLOAD_BYTES_PER_SEC) as u64)
}
#[derive(serde::Deserialize)]
struct DriveCreate{ id:String }

/// Where new objects go in Google Drive.
#[derive(Debug,Clone,PartialEq,Eq)]
struct DrivePlace { folder_id:Option<String>, appdata:bool }

/// The archive mode of the workspace decides the place. Without a workspace policy, or with a
/// local-only one (which the engine refuses anyway), the environment decides.
fn drive_place(policy:Option<&FolderDefaults>,folder_id:Option<String>,env_appdata:bool)->Result<DrivePlace>{
    match policy.map(|p|p.archive_mode) {
        Some(ArchiveMode::PersonalAppData)=>Ok(DrivePlace{folder_id:None,appdata:true}),
        Some(ArchiveMode::TeamDriveFolder)=>{
            let folder_id=folder_id.filter(|id|!id.trim().is_empty()).context(TEAM_FOLDER_MISSING)?;
            Ok(DrivePlace{folder_id:Some(folder_id),appdata:false})
        }
        Some(ArchiveMode::LocalOnly)|None=>Ok(DrivePlace{folder_id,appdata:env_appdata}),
    }
}

/// Error text when a workspace archives to a team Drive folder and no folder is configured.
pub const TEAM_FOLDER_MISSING:&str="LADON_GOOGLE_FOLDER_ID is required for the team Drive folder";

pub fn provider_from_env(kind:&str,path:Option<&Path>)->Result<Box<dyn StorageProvider>>{
    provider_for_policy(kind,path,None)
}

/// `provider_from_env` for an upload from a workspace with the given archive policy.
pub fn provider_for_policy(kind:&str,path:Option<&Path>,policy:Option<&FolderDefaults>)->Result<Box<dyn StorageProvider>>{
    match kind {
        "local"=>{
            let root=path.context("--destination required for local storage")?;
            Ok(Box::new(FilesystemProvider::new(kind,root.to_path_buf())))
        }
        "nas"=>{
            let root=path.context("--destination required for nas storage")?;
            let provider = NasProvider::new("nas", root.to_path_buf());
            // Verify the mount is accessible
            provider.verify_mount()?;
            Ok(Box::new(provider))
        }
        "google_drive"=>{
            let env_appdata=std::env::var("LADON_GOOGLE_MODE").ok().as_deref()==Some("appdata");
            let DrivePlace{folder_id,appdata}=drive_place(policy,std::env::var("LADON_GOOGLE_FOLDER_ID").ok(),env_appdata)?;
            // Order: a non-empty environment token, then the stored sign-in, then the error.
            let provider=match std::env::var("LADON_GOOGLE_ACCESS_TOKEN").ok().filter(|t|!t.trim().is_empty()) {
                Some(token)=>GoogleDriveProvider::new(token,folder_id)?,
                None=>{
                    let stored=match google_oauth::settings_dir() {
                        Some(dir)=>google_oauth::load_refresh_token(&dir)?,
                        None=>None,
                    };
                    let refresh=stored.ok_or_else(||anyhow!("Google Drive is not connected"))?;
                    GoogleDriveProvider::from_sign_in(refresh,folder_id).map_err(|_|anyhow!("Google Drive is not connected"))?
                }
            };
            Ok(Box::new(provider.set_appdata(appdata)?))
        }
        _=>bail!("unknown provider: {}",kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn ut_provider_01_local_roundtrip(){
        let dir=tempfile::tempdir().unwrap();let p=FilesystemProvider::new("local",dir.path().join("objects"));
        let hash=crate::crypto::digest(b"hello");
        let locator=p.put(&hash,b"encrypted payload").await.unwrap();
        assert_eq!(p.get(&locator).await.unwrap(),b"encrypted payload");
    }
    #[test]
    fn drive_place_follows_the_workspace_mode(){
        let policy=|archive_mode|FolderDefaults{archive_mode,allow_remote:true};
        let folder=||Some("folder-1".to_string());
        let personal=policy(ArchiveMode::PersonalAppData);
        assert_eq!(drive_place(Some(&personal),folder(),false).unwrap(),DrivePlace{folder_id:None,appdata:true});
        let team=policy(ArchiveMode::TeamDriveFolder);
        assert_eq!(drive_place(Some(&team),folder(),true).unwrap(),DrivePlace{folder_id:folder(),appdata:false});
        for missing in [None,Some(" ".to_string())] {
            assert_eq!(drive_place(Some(&team),missing,false).unwrap_err().to_string(),TEAM_FOLDER_MISSING);
        }
        assert_eq!(drive_place(None,folder(),false).unwrap(),DrivePlace{folder_id:folder(),appdata:false});
        assert_eq!(drive_place(None,None,true).unwrap(),DrivePlace{folder_id:None,appdata:true});
    }
    #[test]
    fn ut_provider_02_id_validation(){
        assert!(GoogleDriveProvider::validate_id("abc_123-X").is_ok());
        assert!(GoogleDriveProvider::validate_id("../../etc/passwd").is_err());
    }
    /// Reads one HTTP request (headers and any Content-Length body) from the stream.
    fn read_request(stream:&mut std::net::TcpStream){
        use std::io::Read;
        let mut head=Vec::new();
        let mut byte=[0u8;1];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).unwrap()==0 {break;}
            head.push(byte[0]);
        }
        let text=String::from_utf8_lossy(&head).to_ascii_lowercase();
        let len=text.lines().find_map(|l|l.strip_prefix("content-length:").map(|v|v.trim().parse::<usize>().unwrap())).unwrap_or(0);
        let mut body=vec![0u8;len];
        stream.read_exact(&mut body).unwrap();
    }
    /// Serves one connection on a background thread and returns the base URL.
    fn serve(respond:impl FnOnce(&mut std::net::TcpStream)+Send+'static)->String{
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr=listener.local_addr().unwrap();
        std::thread::spawn(move||{
            let (mut stream,_)=listener.accept().unwrap();
            read_request(&mut stream);
            respond(&mut stream);
        });
        format!("http://{addr}/")
    }
    const HEAD_10K:&[u8]=b"HTTP/1.1 200 OK\r\nContent-Length: 10000\r\nConnection: close\r\n\r\n";
    #[tokio::test]
    async fn ut_provider_03_drive_download_survives_slow_transfer(){
        let url=serve(|s|{
            use std::io::Write;
            s.write_all(HEAD_10K).unwrap();
            for _ in 0..10 { s.write_all(&[7u8;1000]).unwrap(); s.flush().unwrap(); std::thread::sleep(Duration::from_millis(100)); }
        });
        let client=http_client(Duration::from_secs(1),Some(Duration::from_millis(300))).unwrap();
        let body=client.get(url).send().await.unwrap().bytes().await.unwrap();
        assert_eq!(body.len(),10000);
    }
    #[tokio::test]
    async fn ut_provider_04_drive_download_stall_fails(){
        let url=serve(|s|{
            use std::io::Write;
            s.write_all(HEAD_10K).unwrap();
            s.write_all(&[7u8;1000]).unwrap();
            s.flush().unwrap();
            std::thread::sleep(Duration::from_secs(2));
        });
        let client=http_client(Duration::from_secs(1),Some(Duration::from_millis(300))).unwrap();
        let result=client.get(url).send().await.unwrap().bytes().await;
        assert!(result.unwrap_err().is_timeout());
    }
    #[test]
    fn ut_provider_06_retryable_status_classification(){
        for status in [408u16,429,500,502,503,504,599] { assert!(retryable_status(status),"{status}"); }
        for status in [200u16,301,400,401,403,404,409,410,412,499,600] { assert!(!retryable_status(status),"{status}"); }
        assert!(!is_retryable(&anyhow!("not an HTTP error")));
    }
    /// Answers every connection with `status` and counts the requests.
    fn serve_status(status:u16)->(String,std::sync::Arc<std::sync::atomic::AtomicUsize>){
        use std::sync::{Arc,atomic::{AtomicUsize,Ordering}};
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr=listener.local_addr().unwrap();
        let count=Arc::new(AtomicUsize::new(0));
        let seen=count.clone();
        std::thread::spawn(move||{
            for stream in listener.incoming() {
                let Ok(mut stream)=stream else {break};
                read_request(&mut stream);
                seen.fetch_add(1,Ordering::SeqCst);
                use std::io::Write;
                let _=write!(stream,"HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        (format!("http://{addr}/"),count)
    }
    async fn retry_count(status:u16)->(Option<u16>,usize){
        let (url,count)=serve_status(status);
        let client=http_client(Duration::from_secs(1),Some(Duration::from_secs(2))).unwrap();
        let err=drive_retry(||async{
            client.get(&url).send().await?.error_for_status().map_err(anyhow::Error::from)
        }).await.unwrap_err();
        (http_status(&err),count.load(std::sync::atomic::Ordering::SeqCst))
    }
    #[tokio::test]
    async fn ut_provider_07_drive_retry_stops_on_client_errors(){
        for status in [400u16,401,403,404] {
            assert_eq!(retry_count(status).await,(Some(status),1));
        }
    }
    #[tokio::test]
    async fn ut_provider_08_drive_retry_repeats_server_errors_and_rate_limits(){
        assert_eq!(retry_count(503).await,(Some(503),DRIVE_MAX_RETRIES as usize));
        assert_eq!(retry_count(429).await,(Some(429),DRIVE_MAX_RETRIES as usize));
    }
    #[tokio::test]
    async fn ut_provider_09_transport_errors_are_retryable(){
        // A port with no listener refuses the connection.
        let addr=std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let client=http_client(Duration::from_secs(1),None).unwrap();
        let err=client.get(format!("http://{addr}/")).send().await.map_err(anyhow::Error::from).unwrap_err();
        assert!(is_retryable(&err));
        assert_eq!(http_status(&err),None);
    }
    #[test]
    fn ut_provider_10_token_cache_honours_expiry_with_margin(){
        let t0=Instant::now();
        let mut cache=TokenCache::default();
        assert_eq!(cache.get(t0),None);
        cache.store("tok".into(),3600,t0);
        assert_eq!(cache.get(t0).as_deref(),Some("tok"));
        assert_eq!(cache.get(t0+Duration::from_secs(3539)).as_deref(),Some("tok"));
        assert_eq!(cache.get(t0+Duration::from_secs(3540)),None);
        cache.clear();
        assert_eq!(cache.get(t0),None);
        // An unknown lifetime or one inside the margin is not cached.
        cache.store("tok".into(),0,t0);
        assert_eq!(cache.get(t0),None);
        cache.store("tok".into(),60,t0);
        assert_eq!(cache.get(t0),None);
    }
    #[test]
    fn ut_provider_11_fixed_token_cannot_be_invalidated(){
        let p=GoogleDriveProvider::new("static".into(),None).unwrap();
        assert!(!p.invalidate_token());
    }
    #[tokio::test]
    async fn ut_provider_05_drive_upload_response_may_wait_past_read_timeout(){
        let url=serve(|s|{
            use std::io::Write;
            std::thread::sleep(Duration::from_millis(600));
            let body=r#"{"id":"abc"}"#;
            write!(s,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
        });
        let client=http_client(Duration::from_secs(1),None).unwrap();
        let res=client.put(url).body(vec![7u8;4096]).timeout(Duration::from_secs(5)).send().await.unwrap();
        assert!(res.status().is_success());
    }
}
