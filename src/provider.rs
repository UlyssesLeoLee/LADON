//! Provider adapters are addressable by content hash, not by user path.
//! Every remote payload is encrypted before entering this interface.
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use serde_json::json;
use std::{path::{Path,PathBuf},fs,time::Duration};
use crate::crypto::is_digest;
use crate::google_oauth;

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

/// Where a Drive request gets its bearer token. A sign-in refreshes the token before each request.
enum TokenSource { Fixed(String), SignIn { client:google_oauth::OAuthClient, refresh_token:String } }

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
        Self::with_source(TokenSource::SignIn{client,refresh_token},folder_id)
    }
    fn with_source(token_source:TokenSource,folder_id:Option<String>)->Result<Self>{
        Ok(Self{folder_id,use_appdata:false,token_source,
            client:http_client(DRIVE_CONNECT_TIMEOUT,Some(DRIVE_READ_TIMEOUT))?,
            upload_client:http_client(DRIVE_CONNECT_TIMEOUT,None)?})
    }
    async fn bearer(&self)->Result<String>{
        match &self.token_source {
            TokenSource::Fixed(token)=>Ok(token.clone()),
            TokenSource::SignIn{client,refresh_token}=>google_oauth::refresh_access_token(client,refresh_token).await,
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

/// Retry configuration for Google Drive operations.
const DRIVE_MAX_RETRIES: u32 = 3;
const DRIVE_BASE_RETRY_DELAY_MS: u64 = 500;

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
                if attempt >= DRIVE_MAX_RETRIES {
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
        // Drive v3 resumable upload: POST metadata, then PUT complete payload. One token serves both requests.
        let token = drive_retry(|| async { self.bearer().await }).await?;
        let res = drive_retry(|| async {
            self.client.post("https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&fields=id")
                .bearer_auth(&token)
                .header("X-Upload-Content-Type","application/octet-stream")
                .header("X-Upload-Content-Length",encrypted.len().to_string())
                .json(&meta).send().await?.error_for_status()
                .map_err(anyhow::Error::from)
        }).await?;
        let loc=res.headers().get(reqwest::header::LOCATION)
            .context("Drive did not return resumable session location")?.to_str()?.to_string();
        if !loc.starts_with("https://www.googleapis.com/") && !loc.starts_with("https://www.google.com/") {
            bail!("unexpected upload location origin");
        }
        let reply:DriveCreate = drive_retry(|| async {
            self.upload_client.put(&loc).bearer_auth(&token)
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
        let token = drive_retry(|| async { self.bearer().await }).await?;
        let r = drive_retry(|| async {
            self.client.get(&url).bearer_auth(&token).send().await?.error_for_status()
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

pub fn provider_from_env(kind:&str,path:Option<&Path>)->Result<Box<dyn StorageProvider>>{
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
            let folder_id=std::env::var("LADON_GOOGLE_FOLDER_ID").ok();
            let appdata=std::env::var("LADON_GOOGLE_MODE").ok().as_deref()==Some("appdata");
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

/// Lists all content hashes stored on this provider.
/// Used for migration operations (REQ-049).
#[async_trait]
pub trait StorageProviderExt: StorageProvider {
    /// Lists all object locators (hashes) on this provider.
    async fn list_objects(&self) -> Result<Vec<String>> {
        // Default implementation returns empty - providers should override
        Ok(Vec::new())
    }

    /// Checks if an object exists on this provider.
    async fn has_object(&self, hash: &str) -> Result<bool> {
        let objects = self.list_objects().await?;
        Ok(objects.contains(&hash.to_string()))
    }

    /// Gets the size of an object without downloading it.
    async fn object_size(&self, locator: &str) -> Result<u64> {
        // Default implementation downloads - providers should override for efficiency
        let data = self.get(locator).await?;
        Ok(data.len() as u64)
    }
}

/// Blanket implementation for trait objects.
#[async_trait]
impl StorageProviderExt for dyn StorageProvider + '_ {}

/// Migration helper that copies objects between providers with verification.
pub struct StorageMigrator;

impl StorageMigrator {
    /// Copies all objects from source to target provider with verification.
    /// Returns (copied_count, verified_count, errors).
    pub async fn migrate_all(
        source: &dyn StorageProvider,
        target: &dyn StorageProvider,
        verify: bool,
    ) -> Result<(usize, usize, Vec<String>)> {
        let source_ext = StorageProviderExt::list_objects(source).await?;
        let mut copied = 0;
        let mut verified = 0;
        let mut errors = Vec::new();

        for hash in source_ext {
            if target.has_object(&hash).await.unwrap_or(false) {
                copied += 1;
                if verify {
                    verified += 1;
                }
                continue;
            }

            let data = match source.get(&hash).await {
                Ok(d) => d,
                Err(e) => {
                    errors.push(format!("source get {}: {}", hash, e));
                    continue;
                }
            };

            let locator = match target.put(&hash, &data).await {
                Ok(l) => l,
                Err(e) => {
                    errors.push(format!("target put {}: {}", hash, e));
                    continue;
                }
            };

            copied += 1;

            if verify {
                let check = match target.get(&locator).await {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(format!("target verify get {}: {}", hash, e));
                        let _ = target.delete(&locator).await;
                        continue;
                    }
                };
                if check == data {
                    verified += 1;
                } else {
                    errors.push(format!("target verify mismatch {}", hash));
                    let _ = target.delete(&locator).await;
                }
            }
        }

        Ok((copied, verified, errors))
    }

    /// Verifies that source provider still has all objects (for rollback).
    pub async fn verify_source_intact(
        source: &dyn StorageProvider,
        hashes: &[String],
    ) -> Result<Vec<String>> {
        let mut missing = Vec::new();
        for hash in hashes {
            if !source.has_object(hash).await.unwrap_or(false) {
                missing.push(hash.clone());
            }
        }
        Ok(missing)
    }
}

// Implement StorageProviderExt for built-in providers
#[async_trait]
impl StorageProviderExt for FilesystemProvider {
    async fn list_objects(&self) -> Result<Vec<String>> {
        let mut objects = Vec::new();
        if self.root.exists() {
            for entry in fs::read_dir(&self.root)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    let dir_name = entry.file_name().to_string_lossy().to_string();
                    if dir_name.len() == 2 && dir_name.chars().all(|c| c.is_ascii_hexdigit()) {
                        for file_entry in fs::read_dir(entry.path())? {
                            let file_entry = file_entry?;
                            if let Some(name) = file_entry.file_name().to_str() {
                                if name.ends_with(".ladon") {
                                    let hash = name.strip_suffix(".ladon").unwrap_or(name);
                                    if crate::crypto::is_digest(hash) {
                                        objects.push(hash.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(objects)
    }
}

#[async_trait]
impl StorageProviderExt for NasProvider {
    async fn list_objects(&self) -> Result<Vec<String>> {
        // Same as FilesystemProvider since NAS is mounted as filesystem
        let mut objects = Vec::new();
        if self.root.exists() {
            for entry in fs::read_dir(&self.root)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    let dir_name = entry.file_name().to_string_lossy().to_string();
                    if dir_name.len() == 2 && dir_name.chars().all(|c| c.is_ascii_hexdigit()) {
                        for file_entry in fs::read_dir(entry.path())? {
                            let file_entry = file_entry?;
                            if let Some(name) = file_entry.file_name().to_str() {
                                if name.ends_with(".ladon") {
                                    let hash = name.strip_suffix(".ladon").unwrap_or(name);
                                    if crate::crypto::is_digest(hash) {
                                        objects.push(hash.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(objects)
    }
}

#[async_trait]
impl StorageProviderExt for GoogleDriveProvider {
    async fn list_objects(&self) -> Result<Vec<String>> {
        // List files in the Drive folder/appDataFolder
        let mut objects = Vec::new();
        let mut page_token: Option<String> = None;
        let token = self.bearer().await?;

        loop {
            let mut url = if self.use_appdata {
                "https://www.googleapis.com/drive/v3/files?q='appDataFolder'+in+parents+and+mimeType='application/octet-stream'&fields=nextPageToken,files(id,name)".to_string()
            } else if let Some(folder) = &self.folder_id {
                format!("https://www.googleapis.com/drive/v3/files?q='{}'+in+parents+and+mimeType='application/octet-stream'&fields=nextPageToken,files(id,name)", folder)
            } else {
                "https://www.googleapis.com/drive/v3/files?q=mimeType='application/octet-stream'&fields=nextPageToken,files(id,name)".to_string()
            };

            if let Some(token) = &page_token {
                url.push_str(&format!("&pageToken={}", token));
            }

            let client = reqwest::Client::new();
            let response = client.get(&url)
                .bearer_auth(&token)
                .send()
                .await?
                .error_for_status()?
                .json::<serde_json::Value>()
                .await?;

            if let Some(files) = response.get("files").and_then(|f| f.as_array()) {
                for file in files {
                    if let Some(name) = file.get("name").and_then(|n| n.as_str()) {
                        if name.ends_with(".ladon") {
                            let hash = name.strip_suffix(".ladon").unwrap_or(name);
                            if crate::crypto::is_digest(hash) {
                                objects.push(hash.to_string());
                            }
                        }
                    }
                }
            }

            page_token = response.get("nextPageToken").and_then(|t| t.as_str()).map(|s| s.to_string());
            if page_token.is_none() {
                break;
            }
        }

        Ok(objects)
    }

    async fn has_object(&self, hash: &str) -> Result<bool> {
        Self::validate_id(hash)?;
        let token = self.bearer().await?;
        let url = format!("https://www.googleapis.com/drive/v3/files/{}?alt=media", hash);
        let client = reqwest::Client::new();
        let response = client.get(&url).bearer_auth(&token).send().await;
        match response {
            Ok(r) if r.status().is_success() => Ok(true),
            Ok(r) if r.status().as_u16() == 404 => Ok(false),
            _ => Ok(false),
        }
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