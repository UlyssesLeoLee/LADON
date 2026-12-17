//! Pure policy decision core. Caller MUST supply a cryptographically verified
//! principal; caller-controlled tenant / role strings are not authentication.
use serde::{Deserialize, Serialize};
use anyhow::{bail, Result};
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Role { Owner, Admin, Editor, Reviewer, Viewer, Agent }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedPrincipal {
    pub account_id: String,
    pub tenant_id: String,
    pub workspace_id: String,
    pub role: Role,
    pub allowed_scopes: Vec<String>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Permission { List, Read, Comment, Write, Archive, Restore, ManageMembers, Publish }

/// Share link with expiry and audit trail (REQ-067)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareLink {
    pub id: String,
    pub tenant_id: String,
    pub workspace_id: String,
    pub resource_type: String,      // "file" | "folder" | "workspace"
    pub resource_id: String,
    pub role: Role,                 // Role granted via this link
    pub created_by: String,         // account_id of creator
    pub created_at: SystemTime,
    pub expires_at: Option<SystemTime>, // None = no expiry
    pub revoked: bool,
    pub access_count: u64,
    pub last_accessed: Option<SystemTime>,
}

impl ShareLink {
    pub fn is_valid(&self) -> bool {
        !self.revoked && self.expires_at.map_or(true, |exp| SystemTime::now() < exp)
    }

    pub fn can_access(&self, permission: Permission) -> bool {
        if !self.is_valid() { return false; }
        match self.role {
            Role::Owner | Role::Admin => true,
            Role::Editor => !matches!(permission, Permission::ManageMembers),
            Role::Reviewer => matches!(permission, Permission::List | Permission::Read | Permission::Comment),
            Role::Viewer => matches!(permission, Permission::List | Permission::Read),
            Role::Agent => matches!(permission, Permission::List | Permission::Read | Permission::Comment | Permission::Write),
        }
    }
}

pub fn authorize(p: &VerifiedPrincipal, tenant: &str, workspace: &str,
                 permission: Permission, resource_scope: &str, sensitive: bool) -> Result<()> {
    if p.tenant_id != tenant || p.workspace_id != workspace { bail!("tenant/workspace boundary denied"); }
    if p.role == Role::Agent && !p.allowed_scopes.iter().any(|s| resource_scope == s || (s == "read:*" && matches!(permission, Permission::List | Permission::Read))) {
        bail!("agent scope denied");
    }
    if sensitive && matches!(p.role, Role::Viewer | Role::Agent) { bail!("sensitive resource denied"); }
    let allowed = match p.role {
        Role::Owner | Role::Admin => true,
        Role::Editor => !matches!(permission, Permission::ManageMembers),
        Role::Reviewer => matches!(permission, Permission::List | Permission::Read | Permission::Comment),
        Role::Viewer => matches!(permission, Permission::List | Permission::Read),
        Role::Agent => matches!(permission, Permission::List | Permission::Read | Permission::Comment | Permission::Write),
    };
    if !allowed { bail!("role denied"); }
    Ok(())
}

/// Audit event for sharing operations (REQ-067)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareAuditEvent {
    pub event_id: String,
    pub timestamp: SystemTime,
    pub actor_id: String,
    pub tenant_id: String,
    pub workspace_id: String,
    pub action: ShareAction,
    pub resource_type: String,
    pub resource_id: String,
    pub target_role: Option<Role>,
    pub share_link_id: Option<String>,
    pub success: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ShareAction {
    CreateLink,
    RevokeLink,
    AccessLink,
    ModifyRole,
    AddMember,
    RemoveMember,
}

#[cfg(test)] mod tests {
    use super::*;
    fn principal(role: Role) -> VerifiedPrincipal {
        VerifiedPrincipal { account_id: "user".into(), tenant_id: "a".into(), workspace_id: "w".into(), role, allowed_scopes: vec!["read:*".into()] }
    }
    #[test] fn ut_auth_cross_tenant() { assert!(authorize(&principal(Role::Owner), "b", "w", Permission::Read, "file", false).is_err()); }
    #[test] fn ut_auth_reviewer_no_write() { assert!(authorize(&principal(Role::Reviewer), "a", "w", Permission::Write, "file", false).is_err()); }
    #[test] fn ut_auth_viewer_sensitive() { assert!(authorize(&principal(Role::Viewer), "a", "w", Permission::Read, "file", true).is_err()); }
    #[test] fn ut_auth_agent_scoped() { assert!(authorize(&principal(Role::Agent), "a", "w", Permission::Write, "file:42", false).is_err()); }
    
    #[test] fn ut_share_link_expiry() {
        let mut link = ShareLink {
            id: "test".into(), tenant_id: "t".into(), workspace_id: "w".into(),
            resource_type: "file".into(), resource_id: "f1".into(), role: Role::Viewer,
            created_by: "user".into(), created_at: SystemTime::now(),
            expires_at: Some(SystemTime::now() + std::time::Duration::from_secs(3600)),
            revoked: false, access_count: 0, last_accessed: None,
        };
        assert!(link.is_valid());
        link.expires_at = Some(SystemTime::now() - std::time::Duration::from_secs(3600));
        assert!(!link.is_valid());
        link.expires_at = None;
        assert!(link.is_valid());
        link.revoked = true;
        assert!(!link.is_valid());
    }
    
    #[test] fn ut_share_link_permissions() {
        let link = ShareLink {
            id: "test".into(), tenant_id: "t".into(), workspace_id: "w".into(),
            resource_type: "file".into(), resource_id: "f1".into(), role: Role::Reviewer,
            created_by: "user".into(), created_at: SystemTime::now(),
            expires_at: None, revoked: false, access_count: 0, last_accessed: None,
        };
        assert!(link.can_access(Permission::Read));
        assert!(link.can_access(Permission::Comment));
        assert!(!link.can_access(Permission::Write));
        assert!(!link.can_access(Permission::ManageMembers));
    }
}
