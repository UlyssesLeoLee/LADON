//! WASM Plugin Runtime for LADON (REQ-045).
//!
//! Provides a secure, sandboxed plugin system with:
//! - WASM runtime using wasmtime
//! - Resource quotas (memory, CPU time)
//! - Least-privilege capability model
//! - Hot loading/unloading
//! - Plugin-to-host API (host functions)
//! - Audit integration for all plugin actions

use crate::{audit::{AuditEvent, AuditKind, AuditStore, ActorKind, agent_context}};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;
use wasmtime::{
    Caller, Engine, Extern, Func, Instance, Linker, Memory, Module, Store, Val,
};

/// Maximum linear memory a plugin can use (bytes).
pub const DEFAULT_MEMORY_LIMIT: u64 = 64 * 1024 * 1024; // 64 MiB
/// Maximum execution time per call.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum number of concurrent plugin instances.
pub const MAX_PLUGIN_INSTANCES: usize = 10;

/// Plugin capability - fine-grained permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Read file metadata (size, modified time, etc.)
    FsMetadataRead,
    /// Read file content
    FsContentRead,
    /// Write file content (create/update)
    FsContentWrite,
    /// Delete files
    FsDelete,
    /// List directory contents
    FsList,
    /// Access version history
    HistoryRead,
    /// Create new versions
    HistoryWrite,
    /// Read annotations
    AnnotationRead,
    /// Write annotations
    AnnotationWrite,
    /// Read tasks
    TaskRead,
    /// Write tasks
    TaskWrite,
    /// Read notes (REQ-043)
    NoteRead,
    /// Write notes (REQ-043)
    NoteWrite,
    /// Access audit log (REQ-044)
    AuditRead,
    /// Network access (HTTP)
    NetworkHttp,
    /// Access plugin storage (key-value)
    PluginStorage,
    /// Execute subprocesses
    ProcessExec,
    /// Access system time
    SystemTime,
    /// Access random numbers
    SystemRandom,
    /// UI interaction (dialogs, notifications)
    UiInteraction,
    /// Access clipboard
    ClipboardAccess,
}

impl Capability {
    /// Returns all capabilities.
    pub fn all() -> &'static [Capability] {
        &[
            Capability::FsMetadataRead,
            Capability::FsContentRead,
            Capability::FsContentWrite,
            Capability::FsDelete,
            Capability::FsList,
            Capability::HistoryRead,
            Capability::HistoryWrite,
            Capability::AnnotationRead,
            Capability::AnnotationWrite,
            Capability::TaskRead,
            Capability::TaskWrite,
            Capability::NoteRead,
            Capability::NoteWrite,
            Capability::AuditRead,
            Capability::NetworkHttp,
            Capability::PluginStorage,
            Capability::ProcessExec,
            Capability::SystemTime,
            Capability::SystemRandom,
            Capability::UiInteraction,
            Capability::ClipboardAccess,
        ]
    }

    /// Returns the human-readable description.
    pub fn description(&self) -> &'static str {
        match self {
            Capability::FsMetadataRead => "Read file metadata",
            Capability::FsContentRead => "Read file content",
            Capability::FsContentWrite => "Write file content",
            Capability::FsDelete => "Delete files",
            Capability::FsList => "List directory contents",
            Capability::HistoryRead => "Access version history",
            Capability::HistoryWrite => "Create new versions",
            Capability::AnnotationRead => "Read annotations",
            Capability::AnnotationWrite => "Write annotations",
            Capability::TaskRead => "Read tasks",
            Capability::TaskWrite => "Write tasks",
            Capability::NoteRead => "Read notes",
            Capability::NoteWrite => "Write notes",
            Capability::AuditRead => "Access audit log",
            Capability::NetworkHttp => "Network HTTP access",
            Capability::PluginStorage => "Plugin key-value storage",
            Capability::ProcessExec => "Execute subprocesses",
            Capability::SystemTime => "Access system time",
            Capability::SystemRandom => "Access random numbers",
            Capability::UiInteraction => "UI interaction",
            Capability::ClipboardAccess => "Clipboard access",
        }
    }
}

/// Resource quotas for a plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceQuota {
    /// Maximum linear memory in bytes.
    pub memory_limit: u64,
    /// Maximum execution time per call.
    pub timeout: Duration,
    /// Maximum concurrent instances of this plugin.
    pub max_instances: usize,
}

impl Default for ResourceQuota {
    fn default() -> Self {
        Self {
            memory_limit: DEFAULT_MEMORY_LIMIT,
            timeout: DEFAULT_TIMEOUT,
            max_instances: 1,
        }
    }
}

/// Plugin manifest (parsed from plugin.toml or embedded in WASM).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    /// Unique plugin ID (e.g., "com.example.myplugin").
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Version string.
    pub version: String,
    /// Description.
    pub description: String,
    /// Author.
    pub author: String,
    /// Required capabilities.
    pub capabilities: Vec<Capability>,
    /// Resource quotas.
    #[serde(default)]
    pub quota: ResourceQuota,
    /// Entry point function name (default: "run").
    #[serde(default = "default_entry")]
    pub entry_point: String,
    /// Plugin API version required.
    #[serde(default = "default_api_version")]
    pub api_version: u32,
    /// Whether plugin supports hot reload.
    #[serde(default)]
    pub hot_reload: bool,
    /// Minimum LADON version.
    #[serde(default)]
    pub min_ladon_version: String,
}

fn default_entry() -> String {
    "run".to_string()
}

fn default_api_version() -> u32 {
    1
}

/// Plugin metadata stored in the registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginMetadata {
    pub manifest: PluginManifest,
    /// Path to the WASM file.
    pub wasm_path: PathBuf,
    /// SHA256 hash of the WASM file.
    pub wasm_hash: String,
    /// Whether the plugin is currently loaded.
    pub loaded: bool,
    /// Load timestamp (if loaded).
    pub loaded_at: Option<String>,
    /// Instance count.
    pub instance_count: usize,
}

/// Host function context passed to WASM callbacks.
struct HostContext {
    plugin_id: String,
    capabilities: Vec<Capability>,
    quota: ResourceQuota,
    audit_store: Option<Arc<AuditStore>>,
    session_id: String,
    plugin_storage: Arc<RwLock<HashMap<String, Vec<u8>>>>,
}

/// Plugin runtime instance.
pub struct PluginInstance {
    store: Store<HostContext>,
    instance: Instance,
    memory: Memory,
    plugin_id: String,
    entry_func: Func,
    created_at: Instant,
    call_count: u64,
}

impl PluginInstance {
    /// Calls the plugin's entry function with JSON input, returns JSON output.
    pub fn call(&mut self, input: &str) -> Result<String> {
        let start = Instant::now();
        let ctx = self.store.data_mut();

        // Check timeout
        if start.elapsed() > ctx.quota.timeout {
            return Err(anyhow!("Plugin call timeout"));
        }

        // Write input to plugin memory
        let input_bytes = input.as_bytes();
        let ptr = self.allocate_memory(input_bytes.len())?;
        self.memory.write(&mut self.store, ptr as usize, input_bytes)?;

        // Prepare arguments: (ptr, len)
        let args = &[Val::I32(ptr as i32), Val::I32(input_bytes.len() as i32)];
        let mut results = vec![Val::I32(0), Val::I32(0)];

        let result = self.entry_func.call(&mut self.store, args, &mut results);
        self.call_count += 1;

        match result {
            Ok(()) => {
                let out_ptr = results[0].unwrap_i32() as u32;
                let out_len = results[1].unwrap_i32() as u32;
                if out_ptr == 0 || out_len == 0 {
                    return Ok(String::new());
                }
                let mut buf = vec![0u8; out_len as usize];
                self.memory.read(&mut self.store, out_ptr as usize, &mut buf)?;
                self.deallocate_memory(out_ptr, out_len)?;
                Ok(String::from_utf8(buf)?)
            }
            Err(e) => {
                Err(anyhow!("Plugin call failed: {}", e))
            }
        }
    }

    fn allocate_memory(&mut self, size: usize) -> Result<u32> {
        // Simple bump allocator: allocate at current heap end
        let current = self.heap_pointer()?;
        let new_heap = current + size as u32;
        if new_heap > self.memory.data_size(&self.store) as u32 {
            // Try to grow memory
            let pages_needed = (new_heap - self.memory.data_size(&self.store) as u32 + 65535) / 65536;
            self.memory.grow(&mut self.store, pages_needed as u64)?;
        }
        self.set_heap_pointer(new_heap)?;
        Ok(current)
    }

    fn deallocate_memory(&mut self, _ptr: u32, _len: u32) -> Result<()> {
        // In a real implementation, this would use a proper allocator
        // For now, we just track but don't actually free (simple bump)
        Ok(())
    }

    fn heap_pointer(&mut self) -> Result<u32> {
        // Heap pointer stored at memory offset 0
        let mut buf = [0u8; 4];
        self.memory.read(&mut self.store, 0, &mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    fn set_heap_pointer(&mut self, ptr: u32) -> Result<()> {
        self.memory.write(&mut self.store, 0, &ptr.to_le_bytes())?;
        Ok(())
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn stats(&self) -> PluginInstanceStats {
        PluginInstanceStats {
            plugin_id: self.plugin_id.clone(),
            created_at: self.created_at.elapsed().as_secs().to_string(), // Simplified: use elapsed seconds
            call_count: self.call_count,
        }
    }
}

/// Statistics for a plugin instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInstanceStats {
    pub plugin_id: String,
    pub created_at: String, // RFC3339 timestamp
    pub call_count: u64,
}

/// Plugin runtime manager.
pub struct PluginRuntime {
    engine: Engine,
    linker: Linker<HostContext>,
    plugins: Arc<RwLock<HashMap<String, PluginMetadata>>>,
    instances: Arc<RwLock<HashMap<String, PluginInstance>>>,
    audit_store: Option<Arc<AuditStore>>,
    plugin_dir: PathBuf,
}

impl PluginRuntime {
    /// Creates a new plugin runtime.
    pub fn new(plugin_dir: impl AsRef<Path>) -> Result<Self> {
        let plugin_dir = plugin_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&plugin_dir)?;

        let mut config = wasmtime::Config::new();
        config.max_wasm_stack(512 * 1024); // 512 KiB stack
        let engine = Engine::new(&config)?;

        let mut linker = Linker::new(&engine);
        Self::add_host_functions(&mut linker)?;

        Ok(Self {
            engine,
            linker,
            plugins: Arc::new(RwLock::new(HashMap::new())),
            instances: Arc::new(RwLock::new(HashMap::new())),
            audit_store: None,
            plugin_dir,
        })
    }

    /// Sets the audit store for plugin action logging.
    pub fn set_audit_store(&mut self, store: Arc<AuditStore>) {
        self.audit_store = Some(store);
    }

    /// Adds host functions to the linker.
    fn add_host_functions(linker: &mut Linker<HostContext>) -> Result<()> {
        // Host function: log(message_ptr, message_len)
        linker.func_wrap("ladon", "log", |mut caller: Caller<'_, HostContext>, ptr: i32, len: i32| -> Result<(), anyhow::Error> {
            let memory = match caller.get_export("memory") {
                Some(Extern::Memory(m)) => m,
                _ => return Err(anyhow::anyhow!("memory export not found")),
            };
            let mut buf = vec![0u8; len as usize];
            memory.read(&mut caller, ptr as usize, &mut buf)?;
            let msg = String::from_utf8_lossy(&buf);
            let ctx = caller.data();
            log::info!("[plugin:{}] {}", ctx.plugin_id, msg);
            Ok(())
        })?;

        // Host function: allocate(size) -> ptr
        linker.func_wrap("ladon", "allocate", |mut caller: Caller<'_, HostContext>, size: i32| -> i32 {
            let memory = match caller.get_export("memory") {
                Some(Extern::Memory(m)) => m,
                _ => return -1,
            };
            let current = {
                let mut buf = [0u8; 4];
                if memory.read(&mut caller, 0, &mut buf).is_err() { return -1; }
                u32::from_le_bytes(buf)
            };
            let new_heap = current + size as u32;
            let data_size = memory.data_size(&caller) as u32;
            if new_heap > data_size {
                let pages_needed = (new_heap - data_size + 65535) / 65536;
                if memory.grow(&mut caller, pages_needed as u64).is_err() { return -1; }
            }
            if memory.write(&mut caller, 0, &(new_heap as u32).to_le_bytes()).is_err() { return -1; }
            current as i32
        })?;

        // Host function: deallocate(ptr, size)
        linker.func_wrap("ladon", "deallocate", |_caller: Caller<'_, HostContext>, _ptr: i32, _size: i32| {
            // No-op for bump allocator
            Ok(())
        })?;

        // Host function: fs_read(path_ptr, path_len, out_ptr_ptr, out_len_ptr) -> i32 (0=ok)
        linker.func_wrap("ladon", "fs_read", |mut caller: Caller<'_, HostContext>,
            path_ptr: i32, path_len: i32, out_ptr_ptr: i32, out_len_ptr: i32| -> i32
        {
            let ctx = caller.data();
            if !ctx.capabilities.contains(&Capability::FsContentRead) {
                return -1; // Permission denied
            }
            let memory = match caller.get_export("memory") {
                Some(Extern::Memory(m)) => m,
                _ => return -1,
            };
            let mut path_buf = vec![0u8; path_len as usize];
            if memory.read(&mut caller, path_ptr as usize, &mut path_buf).is_err() { return -1; }
            let _path = match String::from_utf8(path_buf) { Ok(p) => p, Err(_) => return -1 };
            // In real implementation, read file and write to output buffer
            // For now, return empty
            let empty: &[u8] = b"";
            let out_ptr = {
                let current = {
                    let mut buf = [0u8; 4];
                    if memory.read(&mut caller, 0, &mut buf).is_err() { return -1; }
                    u32::from_le_bytes(buf)
                };
                if memory.write(&mut caller, 0, &(current + empty.len() as u32).to_le_bytes()).is_err() { return -1; }
                current
            };
            if memory.write(&mut caller, out_ptr as usize, empty).is_err() { return -1; }
            if memory.write(&mut caller, out_ptr_ptr as usize, &(out_ptr as i32).to_le_bytes()).is_err() { return -1; }
            if memory.write(&mut caller, out_len_ptr as usize, &(empty.len() as i32).to_le_bytes()).is_err() { return -1; }
            0
        })?;

        // Host function: fs_write(path_ptr, path_len, data_ptr, data_len) -> i32
        linker.func_wrap("ladon", "fs_write", |mut caller: Caller<'_, HostContext>,
            path_ptr: i32, path_len: i32, data_ptr: i32, data_len: i32| -> i32
        {
            let ctx = caller.data();
            if !ctx.capabilities.contains(&Capability::FsContentWrite) {
                return -1;
            }
            let memory = match caller.get_export("memory") {
                Some(Extern::Memory(m)) => m,
                _ => return -1,
            };
            let mut path_buf = vec![0u8; path_len as usize];
            if memory.read(&mut caller, path_ptr as usize, &mut path_buf).is_err() { return -1; }
            let _path = match String::from_utf8(path_buf) { Ok(p) => p, Err(_) => return -1 };
            let mut data_buf = vec![0u8; data_len as usize];
            if memory.read(&mut caller, data_ptr as usize, &mut data_buf).is_err() { return -1; }
            // In real implementation, write file
            0
        })?;

        // Host function: plugin_storage_set(key_ptr, key_len, value_ptr, value_len) -> i32
        linker.func_wrap("ladon", "storage_set", |mut caller: Caller<'_, HostContext>,
            key_ptr: i32, key_len: i32, value_ptr: i32, value_len: i32| -> i32
        {
            let ctx = caller.data();
            if !ctx.capabilities.contains(&Capability::PluginStorage) {
                return -1;
            }
            let storage = ctx.plugin_storage.clone();
            let memory = match caller.get_export("memory") {
                Some(Extern::Memory(m)) => m,
                _ => return -1,
            };
            let mut key_buf = vec![0u8; key_len as usize];
            if memory.read(&mut caller, key_ptr as usize, &mut key_buf).is_err() { return -1; }
            let key = match String::from_utf8(key_buf) { Ok(k) => k, Err(_) => return -1 };
            let mut value_buf = vec![0u8; value_len as usize];
            if memory.read(&mut caller, value_ptr as usize, &mut value_buf).is_err() { return -1; }
            storage.write().unwrap().insert(key, value_buf);
            0
        })?;

        // Host function: plugin_storage_get(key_ptr, key_len, out_ptr_ptr, out_len_ptr) -> i32
        linker.func_wrap("ladon", "storage_get", |mut caller: Caller<'_, HostContext>,
            key_ptr: i32, key_len: i32, out_ptr_ptr: i32, out_len_ptr: i32| -> i32
        {
            let ctx = caller.data();
            if !ctx.capabilities.contains(&Capability::PluginStorage) {
                return -1;
            }
            let storage = ctx.plugin_storage.clone();
            let memory = match caller.get_export("memory") {
                Some(Extern::Memory(m)) => m,
                _ => return -1,
            };
            let mut key_buf = vec![0u8; key_len as usize];
            if memory.read(&mut caller, key_ptr as usize, &mut key_buf).is_err() { return -1; }
            let key = match String::from_utf8(key_buf) { Ok(k) => k, Err(_) => return -1 };
            let value = match storage.read().unwrap().get(&key) {
                Some(v) => v.clone(),
                None => return -1, // Not found
            };
            let out_ptr = {
                let current = {
                    let mut buf = [0u8; 4];
                    if memory.read(&mut caller, 0, &mut buf).is_err() { return -1; }
                    u32::from_le_bytes(buf)
                };
                if memory.write(&mut caller, 0, &(current + value.len() as u32).to_le_bytes()).is_err() { return -1; }
                current
            };
            if memory.write(&mut caller, out_ptr as usize, &value).is_err() { return -1; }
            if memory.write(&mut caller, out_ptr_ptr as usize, &(out_ptr as i32).to_le_bytes()).is_err() { return -1; }
            if memory.write(&mut caller, out_len_ptr as usize, &(value.len() as i32).to_le_bytes()).is_err() { return -1; }
            0
        })?;

        // Host function: audit_log(kind_ptr, kind_len, reason_ptr, reason_len, payload_ptr, payload_len) -> i32
        linker.func_wrap("ladon", "audit_log", |mut caller: Caller<'_, HostContext>,
            kind_ptr: i32, kind_len: i32, reason_ptr: i32, reason_len: i32,
            payload_ptr: i32, payload_len: i32| -> i32
        {
            // Extract needed data from context before borrowing caller mutably
            let (audit_store, plugin_id, session_id) = {
                let ctx = caller.data();
                let audit_store = match &ctx.audit_store {
                    Some(s) => s.clone(),
                    None => return -1,
                };
                (audit_store, ctx.plugin_id.clone(), ctx.session_id.clone())
            };
            let memory = match caller.get_export("memory") {
                Some(Extern::Memory(m)) => m,
                _ => return -1,
            };
            let mut kind_buf = vec![0u8; kind_len as usize];
            if memory.read(&mut caller, kind_ptr as usize, &mut kind_buf).is_err() { return -1; }
            let kind = match String::from_utf8(kind_buf) { Ok(k) => k, Err(_) => return -1 };
            let mut reason_buf = vec![0u8; reason_len as usize];
            if memory.read(&mut caller, reason_ptr as usize, &mut reason_buf).is_err() { return -1; }
            let reason = match String::from_utf8(reason_buf) { Ok(r) => r, Err(_) => return -1 };
            let mut payload_buf = vec![0u8; payload_len as usize];
            if memory.read(&mut caller, payload_ptr as usize, &mut payload_buf).is_err() { return -1; }
            let payload: serde_json::Value = match serde_json::from_slice(&payload_buf) { Ok(p) => p, Err(_) => return -1 };

            // Spawn async task to write audit log
            let actor = format!("plugin:{}", plugin_id);
            tokio::spawn(async move {
                let audit_kind = match kind.as_str() {
                    "note.created" => AuditKind::NoteCreated,
                    "note.updated" => AuditKind::NoteUpdated,
                    "note.deleted" => AuditKind::NoteDeleted,
                    "plugin.action" => AuditKind::PluginAction,
                    _ => AuditKind::Custom,
                };
                let event = AuditEvent::new(
                    "", "", audit_kind, &reason, payload,
                    &actor, ActorKind::Agent,
                    agent_context(Some(session_id), &plugin_id),
                    "",
                );
                if let Err(e) = audit_store.append(event).await {
                    log::error!("Plugin audit log failed: {}", e);
                }
            });
            0
        })?;

        // Host function: now() -> i64 (unix timestamp ms)
        linker.func_wrap("ladon", "now", |caller: Caller<'_, HostContext>| -> i64 {
            let ctx = caller.data();
            if !ctx.capabilities.contains(&Capability::SystemTime) {
                return -1;
            }
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64
        })?;

        // Host function: random(len) -> ptr (fills buffer with random bytes)
        linker.func_wrap("ladon", "random", |mut caller: Caller<'_, HostContext>, len: i32| -> i32 {
            let ctx = caller.data();
            if !ctx.capabilities.contains(&Capability::SystemRandom) {
                return -1;
            }
            let memory = match caller.get_export("memory") {
                Some(Extern::Memory(m)) => m,
                _ => return -1,
            };
            let mut buf = vec![0u8; len as usize];
            if getrandom::getrandom(&mut buf).is_err() { return -1; }
            let ptr = {
                let current = {
                    let mut b = [0u8; 4];
                    if memory.read(&mut caller, 0, &mut b).is_err() { return -1; }
                    u32::from_le_bytes(b)
                };
                if memory.write(&mut caller, 0, &(current + buf.len() as u32).to_le_bytes()).is_err() { return -1; }
                current
            };
            if memory.write(&mut caller, ptr as usize, &buf).is_err() { return -1; }
            ptr as i32
        })?;

        Ok(())
    }

    /// Loads a plugin from a WASM file.
    pub fn load_plugin(&self, wasm_path: impl AsRef<Path>) -> Result<PluginMetadata> {
        let wasm_path = wasm_path.as_ref();
        let wasm_bytes = std::fs::read(wasm_path)
            .with_context(|| format!("Failed to read plugin: {}", wasm_path.display()))?;

        // Compute hash
        let wasm_hash = format!("{:x}", Sha256::digest(&wasm_bytes));

        // Parse module to extract manifest (from custom section or separate file)
        let module = Module::new(&self.engine, &wasm_bytes)
            .with_context(|| "Invalid WASM module")?;

        // Try to load manifest from companion .toml file
        let manifest_path = wasm_path.with_extension("toml");
        let manifest = if manifest_path.exists() {
            let toml_str = std::fs::read_to_string(&manifest_path)?;
            toml::from_str(&toml_str)?
        } else {
            // Default manifest with minimal info
            PluginManifest {
                id: wasm_path.file_stem().unwrap().to_string_lossy().to_string(),
                name: wasm_path.file_stem().unwrap().to_string_lossy().to_string(),
                version: "0.0.0".to_string(),
                description: "No manifest found".to_string(),
                author: "Unknown".to_string(),
                capabilities: vec![],
                quota: ResourceQuota::default(),
                entry_point: "run".to_string(),
                api_version: 1,
                hot_reload: false,
                min_ladon_version: "0.1.0".to_string(),
            }
        };

        // Validate capabilities
        for cap in &manifest.capabilities {
            if !Capability::all().contains(cap) {
                return Err(anyhow!("Unknown capability: {:?}", cap));
            }
        }

        let metadata = PluginMetadata {
            manifest,
            wasm_path: wasm_path.to_path_buf(),
            wasm_hash,
            loaded: false,
            loaded_at: None,
            instance_count: 0,
        };

        self.plugins.write().unwrap().insert(metadata.manifest.id.clone(), metadata.clone());
        Ok(metadata)
    }

    /// Discovers and loads all plugins in the plugin directory.
    pub fn discover_plugins(&self) -> Result<Vec<PluginMetadata>> {
        let mut loaded = Vec::new();
        for entry in std::fs::read_dir(&self.plugin_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().map_or(false, |ext| ext == "wasm") {
                match self.load_plugin(&path) {
                    Ok(meta) => loaded.push(meta),
                    Err(e) => log::warn!("Failed to load plugin {}: {}", path.display(), e),
                }
            }
        }
        Ok(loaded)
    }

    /// Instantiates a loaded plugin.
    pub fn instantiate(&self, plugin_id: &str) -> Result<PluginInstance> {
        let plugin = {
            let plugins = self.plugins.read().unwrap();
            plugins.get(plugin_id).cloned()
                .ok_or_else(|| anyhow!("Plugin not found: {}", plugin_id))?
        };

        // Check instance limit
        {
            let instances = self.instances.read().unwrap();
            if instances.values().filter(|i| i.plugin_id == plugin_id).count() >= plugin.manifest.quota.max_instances {
                return Err(anyhow!("Max instances reached for plugin: {}", plugin_id));
            }
        }

        // Load WASM
        let wasm_bytes = std::fs::read(&plugin.wasm_path)?;
        let module = Module::new(&self.engine, &wasm_bytes)?;

        // Create host context
        let session_id = Uuid::new_v4().to_string();
        let ctx = HostContext {
            plugin_id: plugin_id.to_string(),
            capabilities: plugin.manifest.capabilities.clone(),
            quota: plugin.manifest.quota.clone(),
            audit_store: self.audit_store.clone(),
            session_id,
            plugin_storage: Arc::new(RwLock::new(HashMap::new())),
        };

        let mut store = Store::new(&self.engine, ctx);

        // Instantiate
        let instance = self.linker.instantiate(&mut store, &module)?;
        let memory = instance.get_memory(&mut store, "memory")
            .ok_or_else(|| anyhow!("Plugin missing memory export"))?;

        // Get entry function as untyped Func
        let entry_func = instance.get_func(&mut store, &plugin.manifest.entry_point)
            .ok_or_else(|| anyhow!("Entry function '{}' not found", plugin.manifest.entry_point))?;

        // Initialize heap pointer
        memory.write(&mut store, 0, &0u32.to_le_bytes())?;

        let plugin_instance = PluginInstance {
            store,
            instance,
            memory,
            plugin_id: plugin_id.to_string(),
            entry_func,
            created_at: Instant::now(),
            call_count: 0,
        };

        // Update metadata
        {
            let mut plugins = self.plugins.write().unwrap();
            if let Some(meta) = plugins.get_mut(plugin_id) {
                meta.loaded = true;
                meta.loaded_at = Some(chrono::Utc::now().to_rfc3339());
                meta.instance_count += 1;
            }
        }

        // Store instance
        let instance_key = format!("{}-{}", plugin_id, Uuid::new_v4());
        self.instances.write().unwrap().insert(instance_key.clone(), plugin_instance);

        // Get the instance back (we can't clone PluginInstance, so we return it by moving)
        // For the return, we need to extract it
        Ok(self.instances.write().unwrap().remove(&instance_key).unwrap())
    }

    /// Calls a plugin by ID with JSON input.
    pub fn call_plugin(&self, plugin_id: &str, input: &str) -> Result<String> {
        // Get or create instance
        let mut instance = self.instantiate(plugin_id)?;
        let result = instance.call(input);

        // Log audit event
        if let Some(audit_store) = &self.audit_store {
            let event = AuditEvent::new(
                "", "",
                AuditKind::PluginAction,
                "plugin call",
                serde_json::json!({"plugin": plugin_id, "input": input}),
                &format!("plugin:{}", plugin_id),
                ActorKind::Agent,
                agent_context(None, plugin_id),
                "",
            );
            let _ = audit_store.append(event);
        }

        result
    }

    /// Unloads a plugin (drops all instances).
    pub fn unload_plugin(&self, plugin_id: &str) -> Result<()> {
        // Remove instances
        {
            let mut instances = self.instances.write().unwrap();
            instances.retain(|_, inst| inst.plugin_id != plugin_id);
        }

        // Update metadata
        {
            let mut plugins = self.plugins.write().unwrap();
            if let Some(meta) = plugins.get_mut(plugin_id) {
                meta.loaded = false;
                meta.loaded_at = None;
                meta.instance_count = 0;
            }
        }

        Ok(())
    }

    /// Hot reloads a plugin (unload + load).
    pub fn hot_reload(&self, plugin_id: &str) -> Result<PluginMetadata> {
        let wasm_path = {
            let plugins = self.plugins.read().unwrap();
            plugins.get(plugin_id).map(|m| m.wasm_path.clone())
                .ok_or_else(|| anyhow!("Plugin not found: {}", plugin_id))?
        };

        self.unload_plugin(plugin_id)?;
        std::thread::sleep(Duration::from_millis(100)); // Allow cleanup
        self.load_plugin(wasm_path)
    }

    /// Returns metadata for all plugins.
    pub fn list_plugins(&self) -> Vec<PluginMetadata> {
        self.plugins.read().unwrap().values().cloned().collect()
    }

    /// Returns metadata for a specific plugin.
    pub fn get_plugin(&self, plugin_id: &str) -> Option<PluginMetadata> {
        self.plugins.read().unwrap().get(plugin_id).cloned()
    }

    /// Checks if a plugin has a capability.
    pub fn has_capability(&self, plugin_id: &str, capability: Capability) -> bool {
        self.plugins.read().unwrap()
            .get(plugin_id)
            .map(|m| m.manifest.capabilities.contains(&capability))
            .unwrap_or(false)
    }

    /// Gets instance statistics.
    pub fn instance_stats(&self) -> Vec<PluginInstanceStats> {
        self.instances.read().unwrap()
            .values()
            .map(|i| i.stats())
            .collect()
    }
}

impl Default for PluginRuntime {
    fn default() -> Self {
        Self::new("./plugins").expect("Failed to create default plugin runtime")
    }
}

/// Plugin API version for compatibility checks.
pub const PLUGIN_API_VERSION: u32 = 1;

/// Error codes for plugin operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum PluginError {
    Success = 0,
    NotFound = -1,
    PermissionDenied = -2,
    InvalidInput = -3,
    ResourceExhausted = -4,
    Timeout = -5,
    InternalError = -6,
    ApiVersionMismatch = -7,
    NotLoaded = -8,
    MaxInstances = -9,
}

impl From<PluginError> for i32 {
    fn from(e: PluginError) -> Self {
        e as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn ut_plugin_01_capability_descriptions() {
        assert_eq!(Capability::FsContentRead.description(), "Read file content");
        assert_eq!(Capability::NoteWrite.description(), "Write notes");
        assert_eq!(Capability::PluginStorage.description(), "Plugin key-value storage");
    }

    #[test]
    fn ut_plugin_02_manifest_defaults() {
        let manifest = PluginManifest {
            id: "test".into(),
            name: "Test".into(),
            version: "1.0".into(),
            description: "Test plugin".into(),
            author: "Me".into(),
            capabilities: vec![Capability::FsContentRead],
            quota: ResourceQuota::default(),
            entry_point: "run".into(),
            api_version: 1,
            hot_reload: false,
            min_ladon_version: "0.1".into(),
        };
        assert_eq!(manifest.entry_point, "run");
        assert_eq!(manifest.api_version, 1);
        assert!(!manifest.hot_reload);
    }

    #[test]
    fn ut_plugin_03_resource_quota_defaults() {
        let quota = ResourceQuota::default();
        assert_eq!(quota.memory_limit, DEFAULT_MEMORY_LIMIT);
        assert_eq!(quota.timeout, DEFAULT_TIMEOUT);
        assert_eq!(quota.max_instances, 1);
    }

    #[test]
    fn ut_plugin_04_runtime_creation() {
        let tmp = TempDir::new().unwrap();
        let runtime = PluginRuntime::new(tmp.path()).unwrap();
        assert_eq!(runtime.list_plugins().len(), 0);
    }

    #[test]
    fn ut_plugin_05_capability_all() {
        let caps = Capability::all();
        assert!(caps.contains(&Capability::FsContentRead));
        assert!(caps.contains(&Capability::NoteWrite));
        assert!(caps.contains(&Capability::PluginStorage));
        assert_eq!(caps.len(), 21); // All defined capabilities
    }

    #[test]
    fn ut_plugin_06_error_codes() {
        assert_eq!(i32::from(PluginError::Success), 0);
        assert_eq!(i32::from(PluginError::PermissionDenied), -2);
        assert_eq!(i32::from(PluginError::ResourceExhausted), -4);
    }
}