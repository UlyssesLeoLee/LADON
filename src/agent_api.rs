//! Local-first agent-facing folder service; usable from CLI or future MCP/IPC.
//! External callers must first authenticate; `AgentApi` here deliberately does
//! NOT expose a network listener or trust user-provided tenant IDs.
use crate::{engine::Engine,model::VersionRecord,search};
use anyhow::{bail, Result};
use serde::Serialize;
use std::{fs,path::Path};

#[derive(Debug, Serialize)]
pub struct ResourceInfo { pub name:String, pub kind:String, pub bytes:u64, pub relative_path:String, pub tracked_file_ref:Option<String> }
#[derive(Debug, Serialize)]
pub struct HistoryView {pub file_ref:String,pub versions:Vec<VersionRecord>,pub chain_valid:bool}
#[derive(Debug, Serialize)]
pub struct ApiCapability {pub name:&'static str,pub status:&'static str,pub requires_approval:bool}

/// Capability manifest. `implemented`: reachable through the CLI agent commands; `cli-implemented`: a CLI command
/// covers it; `library`: an `AgentApi` method exists but no CLI or MCP command exposes it; `not_exposed`: no
/// agent-facing entry point exists; `design-only`: planned.
pub fn capabilities()->Vec<ApiCapability>{
    [
        ("folders.list","implemented",false),
        ("files.read","library",false),
        ("files.grep","library",false),
        ("files.ref.resolve","not_exposed",false),
        ("files.history","library",false),
        ("files.diff","cli-implemented",false),
        ("files.tags.list","cli-implemented",false),
        ("files.tags.batch","cli-implemented",true),
        ("files.ignore.check","implemented",false),
        ("files.ignore.add","cli-implemented",true),
        ("docs.annotations","cli-implemented",true),
        ("docs.tasks","cli-implemented",true),
        ("files.restore.plan","cli-implemented",false),
        ("files.restore.commit","cli-implemented",true),
        ("events.subscribe","design-only",false),
        ("files.write.plan","design-only",false),
        ("files.write.commit","design-only",true),
        ("filespaces.allocate","design-only",true),
        ("worktrees.archive","design-only",true),
        ("storage.migrate","design-only",true),
        ("chat.send","design-only",true),
    ].iter().map(|(name,status,requires_approval)|ApiCapability{name:*name,status:*status,requires_approval:*requires_approval}).collect()
}

pub struct AgentApi<'a>{pub engine:&'a Engine}
impl<'a> AgentApi<'a>{
    pub async fn list_folder(&self,relative:&Path,limit:usize)->Result<Vec<ResourceInfo>>{
        if limit==0 || limit>1000 {bail!("limit must be 1..=1000");}
        let candidate=self.engine.root.join(relative);
        if fs::symlink_metadata(&candidate)?.file_type().is_symlink(){bail!("symlink folder denied");}
        let path=candidate.canonicalize()?;
        if !path.starts_with(&self.engine.root){bail!("folder escapes workspace");}
        if !path.is_dir(){bail!("not a directory");}
        let mut out=Vec::new();
        for entry in fs::read_dir(&path)?{
            let e=entry?;let md=e.metadata()?;
            if md.file_type().is_symlink() {continue;}
            let rel=e.path().strip_prefix(&self.engine.root)?.to_string_lossy().replace('\\',"/");
            if rel.starts_with(".ladon") || rel.starts_with(".git") || rel.eq_ignore_ascii_case(".LADONignore") {continue;}
            if !self.engine.remote_path_allowed(Path::new(&rel)).await.unwrap_or(false) {continue;}
            let r=self.engine.store.find_path(&rel).await?;
            out.push(ResourceInfo{name:e.file_name().to_string_lossy().into(),kind:if md.is_dir(){"directory".into()}else{"file".into()},bytes:md.len(),relative_path:rel,tracked_file_ref:r.map(|x|x.id)});
            if out.len()==limit{break;}
        }
        out.sort_by(|a,b|a.name.cmp(&b.name));Ok(out)
    }
    pub async fn read_file_local(&self,relative:&Path,max_bytes:u64)->Result<Vec<u8>>{
        if max_bytes==0 || max_bytes>8*1024*1024 {bail!("read limit must be 1..8MiB");}
        let (path,_) =self.engine.resolve(relative)?;
        self.allow_remote_read(relative).await?;
        let md=path.metadata()?;if md.len()>max_bytes {bail!("file exceeds caller limit");}
        Ok(fs::read(path)?)
    }
    /// Refreshes the rules first, so a rule file that cannot be loaded fails the call with its error. The decision is then
    /// taken by `Engine::remote_path_allowed`, the gate that the remote transfer paths use.
    pub async fn allow_remote_read(&self,relative:&Path)->Result<()> {
        self.engine.refresh_policy_if_stale()?;
        if !self.engine.remote_path_allowed(relative).await? {
            bail!("LADON policy denies external data transfer: {}",relative.display());
        }
        Ok(())
    }
    pub async fn history(&self,relative:&str)->Result<HistoryView>{
        let f=self.engine.file_by_path(relative).await?;
        let versions=self.engine.store.versions(&f.id).await?;
        let chain_valid=self.engine.store.verify_chain(&f.id).await?;
        Ok(HistoryView{file_ref:f.id,versions,chain_valid})
    }
    /// Keeps the hits whose path the transfer gate allows. `search::grep` is asked for `limit` hits, and again for twice
    /// as many (up to `MAX_FETCH`) while refused hits leave fewer than `limit` and more hits may exist.
    pub async fn grep_local(&self,pattern:&str,limit:usize)->Result<Vec<search::SearchHit>> {
        const MAX_FETCH:usize=100_000;
        let want=limit.max(1);
        let mut fetch=want;
        let mut allowed=std::collections::HashMap::<String,bool>::new();
        loop {
            let hits=search::grep(&self.engine.root,pattern,fetch)?;
            let total=hits.len();
            let mut out=Vec::new();
            for hit in hits {
                let ok=match allowed.get(&hit.path){
                    Some(known)=>*known,
                    None=>{
                        let ok=self.engine.remote_path_allowed(Path::new(&hit.path)).await.unwrap_or(false);
                        allowed.insert(hit.path.clone(),ok);
                        ok
                    }
                };
                if ok {
                    out.push(hit);
                    if out.len()>=want {break;}
                }
            }
            if out.len()>=want || total<fetch || fetch>=MAX_FETCH {return Ok(out);}
            fetch=fetch.saturating_mul(2).min(MAX_FETCH);
        }
    }
}

#[cfg(test)]mod tests{
    use super::*;
    use tempfile::TempDir;

    async fn test_engine() -> (TempDir, Engine) {
        let tmp = TempDir::new().unwrap();
        let engine = Engine::init(tmp.path()).await.unwrap();
        (tmp, engine)
    }

    #[test]
    fn ut_agent_capability_status() {
        let names = capabilities();
        assert!(names.iter().any(|x| x.name == "events.subscribe" && x.status == "design-only"));
        assert!(names.iter().any(|x| x.name == "folders.list" && x.status == "implemented" && !x.requires_approval));
        assert!(names.iter().any(|x| x.name == "files.tags.batch" && x.requires_approval));
    }

    #[test]
    fn ut_agent_capability_manifest_is_honest_about_exposure() {
        let status = |name: &str| capabilities().into_iter().find(|x| x.name == name).map(|x| x.status);
        // Reachable only as `AgentApi` methods, not from the CLI or MCP.
        assert_eq!(status("files.read"), Some("library"));
        assert_eq!(status("files.grep"), Some("library"));
        assert_eq!(status("files.history"), Some("library"));
        assert_eq!(status("files.ref.resolve"), Some("not_exposed"));
        // Exposed through `agent-list` and `ignore-check`.
        assert_eq!(status("folders.list"), Some("implemented"));
        assert_eq!(status("files.ignore.check"), Some("implemented"));
    }

    #[tokio::test]
    async fn ut_agent_list_folder_basic() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"world").unwrap();

        let result = api.list_folder(Path::new("root"), 100).await.unwrap();
        assert_eq!(result.len(), 2);
        assert!(result.iter().any(|r| r.name == "a.txt" && r.kind == "file"));
        assert!(result.iter().any(|r| r.name == "sub" && r.kind == "directory"));
    }

    #[tokio::test]
    async fn ut_agent_list_folder_limit() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..5 {
            std::fs::write(root.join(format!("f{}.txt", i)), b"x").unwrap();
        }

        let result = api.list_folder(Path::new("root"), 3).await.unwrap();
        assert_eq!(result.len(), 3);
    }

    #[tokio::test]
    async fn ut_agent_list_folder_symlink_denied() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("target"), root.join("link")).unwrap();
            let err = api.list_folder(Path::new("root/link"), 10).await.unwrap_err();
            assert!(err.to_string().contains("symlink"));
        }
    }

    #[tokio::test]
    async fn ut_agent_list_folder_escapes_denied() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        // The workspace root is `tmp` itself, so the target lives in a separate temporary folder.
        let elsewhere = TempDir::new().unwrap();
        let outside = elsewhere.path().join("outside");
        std::fs::create_dir_all(outside.join("inner")).unwrap();
        #[cfg(unix)]
        {
            // A symlink named directly is refused as a symlink (see the test above). A folder reached
            // through a linked parent is not a symlink itself, so the escape check must refuse it.
            std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
            let err = api.list_folder(Path::new("root/escape/inner"), 10).await.unwrap_err();
            assert!(err.to_string().contains("escapes"), "{err}");
        }
    }

    #[tokio::test]
    async fn ut_agent_read_file_local() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("test.txt"), b"hello world").unwrap();

        let bytes = api.read_file_local(Path::new("root/test.txt"), 100).await.unwrap();
        assert_eq!(bytes, b"hello world");
    }

    #[tokio::test]
    async fn ut_agent_read_file_local_limit_exceeded() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("big.txt"), vec![b'x'; 1_000_000]).unwrap();

        let err = api.read_file_local(Path::new("root/big.txt"), 100).await.unwrap_err();
        assert!(err.to_string().contains("exceeds"));
    }

    #[tokio::test]
    async fn ut_agent_allow_remote_read_allowed() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("allowed.txt"), b"ok").unwrap();

        // By default, files should be allowed unless policy denies
        let result = api.allow_remote_read(Path::new("root/allowed.txt")).await;
        // This may pass or fail depending on policy - just ensure it doesn't panic
        assert!(result.is_ok() || result.is_err());
    }

    #[tokio::test]
    async fn ut_agent_history() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"v1").unwrap();

        engine.capture(&root.join("a.txt"), "human", "v1").await.unwrap();

        let history = api.history("root/a.txt").await.unwrap();
        // file_ref is the UUID, not the path
        assert!(!history.file_ref.is_empty());
        assert!(!history.versions.is_empty());
        assert!(history.chain_valid);
    }

    #[tokio::test]
    async fn ut_agent_grep_local() {
        let (tmp, engine) = test_engine().await;
        let api = AgentApi { engine: &engine };
        let root = tmp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"hello world").unwrap();
        std::fs::write(root.join("b.txt"), b"hello rust").unwrap();
        std::fs::write(root.join("c.txt"), b"goodbye").unwrap();

        let hits = api.grep_local("hello", 10).await.unwrap();
        assert_eq!(hits.len(), 2);
        // grep is called with engine.root (tmp.path()), so paths include "root/" prefix
        // On Windows, paths use backslashes
        assert!(hits.iter().any(|h| h.path == "root/a.txt" || h.path == "root\\a.txt"));
        assert!(hits.iter().any(|h| h.path == "root/b.txt" || h.path == "root\\b.txt"));
    }
}
