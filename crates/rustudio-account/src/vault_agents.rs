//! One-click "Add Vault Agents" flow for the Manage Collaborators window.
//!
//! Reads the non-secret Roblox agent account list from Vault Platform's
//! dashboard state endpoint (`GET <base>/api/dashboard/state`), resolves
//! missing Roblox user ids through the existing username lookup, and turns the
//! accounts into the same `permissions_batched` changes the Collaborators
//! window saves. Tokens and cookies are never stored or included in errors.

use std::collections::HashSet;
use std::fmt;

use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
use crate::cloud::CloudApi;
use crate::cloud::CreatorKind;
use crate::collaborators::{
    CollaborateSnapshot, CollaboratorAction, PermissionChange, SubjectType,
};
use crate::{Error, Result};

pub const VAULT_PLATFORM_URL_ENV: &str = "VAULT_PLATFORM_URL";
pub const VAULT_PLATFORM_ADMIN_TOKEN_ENV: &str = "VAULT_PLATFORM_ADMIN_TOKEN";

const DASHBOARD_STATE_PATH: &str = "/api/dashboard/state";

#[derive(Clone, PartialEq, Eq)]
pub struct VaultPlatformConfig {
    pub base_url: String,
    pub admin_token: String,
}

impl fmt::Debug for VaultPlatformConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultPlatformConfig")
            .field("base_url", &self.base_url)
            .field("admin_token", &"<redacted>")
            .finish()
    }
}

impl VaultPlatformConfig {
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Result<Self> {
        let raw_url = lookup(VAULT_PLATFORM_URL_ENV).unwrap_or_default();
        let base_url = raw_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return Err(Error::new(format!(
                "Set {VAULT_PLATFORM_URL_ENV} to the Vault Platform base URL (for example http://127.0.0.1:8788)."
            )));
        }
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            return Err(Error::new(format!(
                "{VAULT_PLATFORM_URL_ENV} must start with http:// or https://."
            )));
        }
        let admin_token = lookup(VAULT_PLATFORM_ADMIN_TOKEN_ENV)
            .unwrap_or_default()
            .trim()
            .to_string();
        if admin_token.is_empty() {
            return Err(Error::new(format!(
                "Set {VAULT_PLATFORM_ADMIN_TOKEN_ENV} to a Vault Platform admin token."
            )));
        }
        Ok(Self {
            base_url,
            admin_token,
        })
    }

    pub fn dashboard_state_url(&self) -> String {
        format!(
            "{}{}",
            self.base_url.trim_end_matches('/'),
            DASHBOARD_STATE_PATH
        )
    }
}

/// One non-secret Roblox agent account from Vault Platform's dashboard state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultAgentAccount {
    pub id: String,
    pub label: String,
    pub username: String,
    pub roblox_user_id: Option<u64>,
    pub display_name: String,
    pub enabled: bool,
    pub status: String,
}

fn json_u64_field(value: &Value, key: &str) -> Option<u64> {
    let field = value.get(key)?;
    if let Some(number) = field.as_u64() {
        return Some(number);
    }
    if let Some(text) = field.as_str() {
        return text.trim().parse::<u64>().ok();
    }
    None
}

fn json_text_field(value: &Value, key: &str) -> String {
    let Some(field) = value.get(key) else {
        return String::new();
    };
    if let Some(text) = field.as_str() {
        return text.trim().to_string();
    }
    if let Some(number) = field.as_u64() {
        return number.to_string();
    }
    String::new()
}

/// Parses the `roblox.accounts` list from `GET /api/dashboard/state`.
pub fn parse_dashboard_accounts(value: &Value) -> Result<Vec<VaultAgentAccount>> {
    let accounts_value = value.pointer("/roblox/accounts").ok_or_else(|| {
        Error::new("Vault Platform dashboard state did not include roblox.accounts.")
    })?;
    let accounts = accounts_value.as_array().ok_or_else(|| {
        Error::new("Vault Platform dashboard state roblox.accounts was not a list.")
    })?;

    let mut out = Vec::new();
    for item in accounts {
        if !item.is_object() {
            continue;
        }
        let id = json_text_field(item, "id");
        let username = json_text_field(item, "username");
        let mut label = json_text_field(item, "label");
        if label.is_empty() {
            if username.is_empty() {
                label = id.clone();
            } else {
                label = username.clone();
            }
        }
        let mut display_name = json_text_field(item, "displayName");
        if display_name.is_empty() {
            display_name = username.clone();
        }
        let roblox_user_id = json_u64_field(item, "robloxUserId").filter(|&id| id > 0);
        let enabled = item
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let status = json_text_field(item, "status");
        out.push(VaultAgentAccount {
            id,
            label,
            username,
            roblox_user_id,
            display_name,
            enabled,
            status,
        });
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_dashboard_accounts(config: &VaultPlatformConfig) -> Result<Vec<VaultAgentAccount>> {
    use crate::session::session_agent;

    let url = config.dashboard_state_url();
    let mut response = session_agent()
        .get(&url)
        .header("Accept", "application/json")
        .header("Authorization", &format!("Bearer {}", config.admin_token))
        .call()
        .map_err(|e| {
            Error::new(format!(
                "Could not reach Vault Platform at {}: {e}",
                config.base_url
            ))
        })?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .with_config()
        .limit(2 << 20)
        .read_to_string()
        .map_err(|e| {
            Error::new(format!(
                "Could not read Vault Platform dashboard state: {e}"
            ))
        })?;

    if status == 401 || status == 403 {
        return Err(Error::new(format!(
            "Vault Platform rejected the admin token (HTTP {status}). Check {VAULT_PLATFORM_ADMIN_TOKEN_ENV}."
        )));
    }
    if !(200..300).contains(&status) {
        let raw_snippet: String = text.trim().chars().take(160).collect();
        let snippet = raw_snippet.replace(&config.admin_token, "<redacted>");
        let detail = if snippet.is_empty() {
            String::new()
        } else {
            format!(": {snippet}")
        };
        return Err(Error::new(format!(
            "Vault Platform dashboard state failed (HTTP {status}){detail}"
        )));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| Error::new("Vault Platform dashboard state was not valid JSON."))?;
    parse_dashboard_accounts(&value)
}

/// How one Vault Platform account is classified by the planning step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentPlanOutcome {
    AddEdit,
    UpgradeToEdit,
    SkipOwner,
    SkipDisabled,
    SkipAlreadyHasAccess(CollaboratorAction),
    SkipDuplicate,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPlanEntry {
    pub account_id: String,
    pub label: String,
    pub username: String,
    pub user_id: Option<u64>,
    pub outcome: AgentPlanOutcome,
}

#[derive(Debug, Clone, Default)]
pub struct AgentAccessPlan {
    pub grants: Vec<PermissionChange>,
    pub revokes: Vec<PermissionChange>,
    pub entries: Vec<AgentPlanEntry>,
}

fn plan_entry(
    account: &VaultAgentAccount,
    user_id: Option<u64>,
    outcome: AgentPlanOutcome,
) -> AgentPlanEntry {
    AgentPlanEntry {
        account_id: account.id.clone(),
        label: account.label.clone(),
        username: account.username.clone(),
        user_id,
        outcome,
    }
}

/// Filters enabled Vault Platform accounts and diffs them against the current
/// collaborators. New accounts receive Edit, existing Play collaborators are
/// upgraded to Edit, the owner and existing Edit/Admin accounts are skipped.
pub fn plan_agent_access(
    accounts: &[VaultAgentAccount],
    snapshot: &CollaborateSnapshot,
    mut resolve_username: impl FnMut(&str) -> Result<Option<u64>>,
) -> AgentAccessPlan {
    let mut plan = AgentAccessPlan::default();
    let mut seen_user_ids: HashSet<u64> = HashSet::new();

    for account in accounts {
        if !account.enabled {
            plan.entries.push(plan_entry(
                account,
                account.roblox_user_id,
                AgentPlanOutcome::SkipDisabled,
            ));
            continue;
        }

        let mut user_id = account.roblox_user_id.filter(|&id| id > 0);
        if user_id.is_none() {
            let username = account.username.trim();
            if username.is_empty() {
                plan.entries.push(plan_entry(
                    account,
                    None,
                    AgentPlanOutcome::Failed("missing Roblox username and user ID".into()),
                ));
                continue;
            }
            match resolve_username(username) {
                Ok(Some(id)) if id > 0 => user_id = Some(id),
                Ok(_) => {
                    plan.entries.push(plan_entry(
                        account,
                        None,
                        AgentPlanOutcome::Failed(format!(
                            "Roblox username @{username} was not found"
                        )),
                    ));
                    continue;
                }
                Err(e) => {
                    plan.entries.push(plan_entry(
                        account,
                        None,
                        AgentPlanOutcome::Failed(format!("Could not resolve @{username}: {e}")),
                    ));
                    continue;
                }
            }
        }
        let uid = user_id.expect("resolved user id");
        let username = account.username.trim();

        let is_owner = snapshot.owner_type == CreatorKind::User
            && (snapshot.owner_id == uid
                || (!snapshot.owner_name.is_empty()
                    && !username.is_empty()
                    && snapshot.owner_name.eq_ignore_ascii_case(username)));
        if is_owner {
            plan.entries
                .push(plan_entry(account, Some(uid), AgentPlanOutcome::SkipOwner));
            continue;
        }
        if !seen_user_ids.insert(uid) {
            plan.entries.push(plan_entry(
                account,
                Some(uid),
                AgentPlanOutcome::SkipDuplicate,
            ));
            continue;
        }

        let existing = snapshot
            .collaborators
            .iter()
            .find(|entry| entry.subject_type == SubjectType::User && entry.subject_id == uid);
        let Some(existing) = existing else {
            plan.grants.push(PermissionChange {
                subject_type: SubjectType::User,
                subject_id: uid,
                action: CollaboratorAction::Edit,
            });
            plan.entries
                .push(plan_entry(account, Some(uid), AgentPlanOutcome::AddEdit));
            continue;
        };

        if existing.is_owner {
            plan.entries
                .push(plan_entry(account, Some(uid), AgentPlanOutcome::SkipOwner));
            continue;
        }
        match existing.action {
            CollaboratorAction::Edit | CollaboratorAction::Admin => {
                plan.entries.push(plan_entry(
                    account,
                    Some(uid),
                    AgentPlanOutcome::SkipAlreadyHasAccess(existing.action),
                ));
            }
            CollaboratorAction::Play => {
                if !existing.can_grant(CollaboratorAction::Edit) {
                    plan.entries.push(plan_entry(
                        account,
                        Some(uid),
                        AgentPlanOutcome::Failed(
                            "Edit access is not allowed for this collaborator".into(),
                        ),
                    ));
                    continue;
                }
                plan.revokes.push(PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: uid,
                    action: CollaboratorAction::Play,
                });
                plan.grants.push(PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: uid,
                    action: CollaboratorAction::Edit,
                });
                plan.entries.push(plan_entry(
                    account,
                    Some(uid),
                    AgentPlanOutcome::UpgradeToEdit,
                ));
            }
            CollaboratorAction::NoAccess => {
                plan.grants.push(PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: uid,
                    action: CollaboratorAction::Edit,
                });
                plan.entries
                    .push(plan_entry(account, Some(uid), AgentPlanOutcome::AddEdit));
            }
        }
    }

    plan
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentAccountOutcome {
    Added,
    Upgraded,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAccountResult {
    pub account_id: String,
    pub label: String,
    pub username: String,
    pub user_id: Option<u64>,
    pub outcome: AgentAccountOutcome,
    pub detail: Option<String>,
}

fn account_identity(label: &str, username: &str, account_id: &str) -> String {
    if !label.is_empty() && !username.is_empty() {
        format!("{label} (@{username})")
    } else if !username.is_empty() {
        format!("@{username}")
    } else if !label.is_empty() {
        label.to_string()
    } else if !account_id.is_empty() {
        format!("Account {account_id}")
    } else {
        "Agent account".into()
    }
}

impl AgentAccountResult {
    pub fn identity(&self) -> String {
        account_identity(&self.label, &self.username, &self.account_id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentAddSummary {
    pub accounts: Vec<AgentAccountResult>,
    pub save_error: Option<String>,
}

impl AgentAddSummary {
    pub fn count(&self, outcome: AgentAccountOutcome) -> usize {
        self.accounts
            .iter()
            .filter(|account| account.outcome == outcome)
            .count()
    }

    pub fn added(&self) -> usize {
        self.count(AgentAccountOutcome::Added)
    }

    pub fn upgraded(&self) -> usize {
        self.count(AgentAccountOutcome::Upgraded)
    }

    pub fn skipped(&self) -> usize {
        self.count(AgentAccountOutcome::Skipped)
    }

    pub fn failed(&self) -> usize {
        self.count(AgentAccountOutcome::Failed)
    }

    pub fn has_changes(&self) -> bool {
        self.added() > 0 || self.upgraded() > 0
    }

    pub fn headline(&self) -> String {
        format!(
            "{} added, {} upgraded, {} skipped, {} failed",
            self.added(),
            self.upgraded(),
            self.skipped(),
            self.failed()
        )
    }
}

fn summary_from_plan(plan: AgentAccessPlan) -> AgentAddSummary {
    let accounts = plan
        .entries
        .into_iter()
        .map(|entry| {
            let (outcome, detail) = match entry.outcome {
                AgentPlanOutcome::AddEdit => (AgentAccountOutcome::Added, None),
                AgentPlanOutcome::UpgradeToEdit => (AgentAccountOutcome::Upgraded, None),
                AgentPlanOutcome::SkipOwner => (
                    AgentAccountOutcome::Skipped,
                    Some("experience owner".into()),
                ),
                AgentPlanOutcome::SkipDisabled => {
                    (AgentAccountOutcome::Skipped, Some("disabled".into()))
                }
                AgentPlanOutcome::SkipAlreadyHasAccess(action) => (
                    AgentAccountOutcome::Skipped,
                    Some(format!("already has {}", action.label())),
                ),
                AgentPlanOutcome::SkipDuplicate => (
                    AgentAccountOutcome::Skipped,
                    Some("duplicate account".into()),
                ),
                AgentPlanOutcome::Failed(error) => (AgentAccountOutcome::Failed, Some(error)),
            };
            AgentAccountResult {
                account_id: entry.account_id,
                label: entry.label,
                username: entry.username,
                user_id: entry.user_id,
                outcome,
                detail,
            }
        })
        .collect();
    AgentAddSummary {
        accounts,
        save_error: None,
    }
}

fn mark_save_failed(summary: &mut AgentAddSummary, error: String) {
    for account in &mut summary.accounts {
        if matches!(
            account.outcome,
            AgentAccountOutcome::Added | AgentAccountOutcome::Upgraded
        ) {
            account.outcome = AgentAccountOutcome::Failed;
            account.detail = Some("not saved".into());
        }
    }
    summary.save_error = Some(error);
}

/// Fetches the dashboard accounts, resolves usernames, and saves the batched
/// Edit grants through the existing `permissions_batched` path.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_agent_collaborator_sync(
    api: &CloudApi,
    snapshot: &CollaborateSnapshot,
    config: &VaultPlatformConfig,
) -> Result<AgentAddSummary> {
    if !snapshot.can_manage {
        return Err(Error::new(
            "Only the experience owner can add collaborators.",
        ));
    }
    let accounts = fetch_dashboard_accounts(config)?;
    let plan = plan_agent_access(&accounts, snapshot, |username| {
        let hit = api.lookup_username(username)?;
        Ok(hit.map(|found| found.subject_id))
    });
    let grants = plan.grants.clone();
    let revokes = plan.revokes.clone();
    let mut summary = summary_from_plan(plan);
    if !grants.is_empty() || !revokes.is_empty() {
        if let Err(error) = api.save_collaborator_changes(snapshot.universe_id, &grants, &revokes) {
            mark_save_failed(&mut summary, error.to_string());
        }
    }
    Ok(summary)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::cloud::Endpoints;
    use crate::collaborators::CollaboratorEntry;
    use crate::mock::{MockReply, MockRequest, MockServer};
    use crate::session::{Cookie, Profile, Session};

    fn test_session() -> Session {
        Session::unchecked(
            Cookie::new("_|WARNING:-DO-NOT-SHARE-THIS.|_test").unwrap(),
            Profile {
                id: 101,
                name: "owner".into(),
                display_name: "Owner".into(),
            },
        )
    }

    fn user_entry(id: u64, name: &str, action: CollaboratorAction) -> CollaboratorEntry {
        CollaboratorEntry {
            subject_type: SubjectType::User,
            subject_id: id,
            name: name.into(),
            display_name: None,
            group_id: None,
            group_name: None,
            role_rank: None,
            action,
            allowed_actions: vec![CollaboratorAction::Play, CollaboratorAction::Edit],
            is_owner: false,
        }
    }

    fn snapshot_with(collaborators: Vec<CollaboratorEntry>) -> CollaborateSnapshot {
        CollaborateSnapshot {
            universe_id: 777,
            owner_type: CreatorKind::User,
            owner_id: 1,
            owner_name: "owner".into(),
            can_manage: true,
            can_cloud_edit: true,
            can_collaborate: Some(true),
            team_create_enabled: Some(true),
            team_create_reason: None,
            collaborators,
            active_members: Vec::new(),
            friends: Vec::new(),
        }
    }

    fn account(
        id: &str,
        label: &str,
        username: &str,
        user_id: Option<u64>,
        enabled: bool,
    ) -> VaultAgentAccount {
        VaultAgentAccount {
            id: id.into(),
            label: label.into(),
            username: username.into(),
            roblox_user_id: user_id,
            display_name: String::new(),
            enabled,
            status: String::new(),
        }
    }

    #[test]
    fn parses_dashboard_state_accounts_and_rejects_missing_list() {
        let value = serde_json::json!({
            "roblox": {
                "accounts": [
                    {
                        "id": "agent-1",
                        "label": "Agent 1",
                        "username": "VaultAgent1",
                        "robloxUserId": 12345,
                        "displayName": "Agent One",
                        "enabled": true,
                        "status": "online"
                    },
                    {
                        "id": 2,
                        "label": "Agent 2",
                        "username": "VaultAgent2",
                        "robloxUserId": "67890",
                        "displayName": "",
                        "enabled": false,
                        "status": "paused"
                    },
                    {
                        "id": "agent-3",
                        "label": "",
                        "username": "VaultAgent3",
                        "robloxUserId": null,
                        "enabled": true
                    }
                ]
            }
        });
        let accounts = parse_dashboard_accounts(&value).unwrap();
        assert_eq!(accounts.len(), 3);
        assert_eq!(accounts[0].id, "agent-1");
        assert_eq!(accounts[0].label, "Agent 1");
        assert_eq!(accounts[0].roblox_user_id, Some(12345));
        assert_eq!(accounts[0].display_name, "Agent One");
        assert!(accounts[0].enabled);
        assert_eq!(accounts[1].id, "2");
        assert_eq!(accounts[1].roblox_user_id, Some(67890));
        assert_eq!(accounts[1].display_name, "VaultAgent2");
        assert!(!accounts[1].enabled);
        assert_eq!(accounts[2].label, "VaultAgent3");
        assert_eq!(accounts[2].roblox_user_id, None);

        let error = parse_dashboard_accounts(&serde_json::json!({ "roblox": {} })).unwrap_err();
        assert!(error.to_string().contains("roblox.accounts"));
    }

    #[test]
    fn config_requires_url_and_token_and_redacts_token() {
        let missing_url = VaultPlatformConfig::from_lookup(|_| None).unwrap_err();
        assert!(missing_url.to_string().contains(VAULT_PLATFORM_URL_ENV));

        let missing_token = VaultPlatformConfig::from_lookup(|key| {
            (key == VAULT_PLATFORM_URL_ENV).then(|| "http://127.0.0.1:8788/".to_string())
        })
        .unwrap_err();
        assert!(missing_token
            .to_string()
            .contains(VAULT_PLATFORM_ADMIN_TOKEN_ENV));

        let config = VaultPlatformConfig::from_lookup(|key| match key {
            VAULT_PLATFORM_URL_ENV => Some("http://127.0.0.1:8788/".to_string()),
            VAULT_PLATFORM_ADMIN_TOKEN_ENV => Some("secret-token".to_string()),
            _ => None,
        })
        .unwrap();
        assert_eq!(config.base_url, "http://127.0.0.1:8788");
        assert_eq!(
            config.dashboard_state_url(),
            "http://127.0.0.1:8788/api/dashboard/state"
        );
        let debug = format!("{config:?}");
        assert!(!debug.contains("secret-token"));
    }

    #[test]
    fn plan_adds_upgrades_and_skips_accounts() {
        let collaborators = vec![
            user_entry(2, "admin_agent", CollaboratorAction::Admin),
            user_entry(3, "edit_agent", CollaboratorAction::Edit),
            user_entry(4, "play_agent", CollaboratorAction::Play),
        ];
        let snapshot = snapshot_with(collaborators);
        let accounts = vec![
            account("1", "Disabled", "disabled_agent", Some(10), false),
            account("2", "Owner", "owner", Some(1), true),
            account("3", "Admin", "admin_agent", Some(2), true),
            account("4", "Edit", "edit_agent", Some(3), true),
            account("5", "Play", "play_agent", Some(4), true),
            account("6", "New by name", "new_agent", None, true),
            account("7", "New by id", "id_agent", Some(6), true),
            account("8", "Duplicate", "new_agent_dup", Some(5), true),
            account("9", "Missing", "ghost_agent", None, true),
            account("10", "Lookup error", "boom_agent", None, true),
        ];
        let mut looked_up = Vec::new();
        let plan = plan_agent_access(&accounts, &snapshot, |username| {
            looked_up.push(username.to_string());
            match username {
                "new_agent" => Ok(Some(5)),
                "ghost_agent" => Ok(None),
                "boom_agent" => Err(Error::new("lookup unavailable")),
                _ => Ok(None),
            }
        });

        let looked_up_names: Vec<&str> = looked_up.iter().map(String::as_str).collect();
        assert_eq!(
            looked_up_names,
            vec!["new_agent", "ghost_agent", "boom_agent"]
        );
        assert_eq!(
            plan.grants,
            vec![
                PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: 4,
                    action: CollaboratorAction::Edit,
                },
                PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: 5,
                    action: CollaboratorAction::Edit,
                },
                PermissionChange {
                    subject_type: SubjectType::User,
                    subject_id: 6,
                    action: CollaboratorAction::Edit,
                },
            ]
        );
        assert_eq!(
            plan.revokes,
            vec![PermissionChange {
                subject_type: SubjectType::User,
                subject_id: 4,
                action: CollaboratorAction::Play,
            }]
        );

        let outcomes: Vec<AgentPlanOutcome> = plan
            .entries
            .iter()
            .map(|entry| entry.outcome.clone())
            .collect();
        assert_eq!(outcomes[0], AgentPlanOutcome::SkipDisabled);
        assert_eq!(outcomes[1], AgentPlanOutcome::SkipOwner);
        assert_eq!(
            outcomes[2],
            AgentPlanOutcome::SkipAlreadyHasAccess(CollaboratorAction::Admin)
        );
        assert_eq!(
            outcomes[3],
            AgentPlanOutcome::SkipAlreadyHasAccess(CollaboratorAction::Edit)
        );
        assert_eq!(outcomes[4], AgentPlanOutcome::UpgradeToEdit);
        assert_eq!(outcomes[5], AgentPlanOutcome::AddEdit);
        assert_eq!(outcomes[6], AgentPlanOutcome::AddEdit);
        assert_eq!(outcomes[7], AgentPlanOutcome::SkipDuplicate);
        assert!(
            matches!(&outcomes[8], AgentPlanOutcome::Failed(message) if message.contains("was not found"))
        );
        assert!(
            matches!(&outcomes[9], AgentPlanOutcome::Failed(message) if message.contains("lookup unavailable"))
        );
    }

    #[test]
    fn plan_fails_a_play_collaborator_that_cannot_be_granted_edit() {
        let mut existing = user_entry(4, "play_agent", CollaboratorAction::Play);
        existing.allowed_actions = vec![CollaboratorAction::Play];
        let snapshot = snapshot_with(vec![existing]);
        let accounts = vec![account("1", "Play", "play_agent", Some(4), true)];
        let plan = plan_agent_access(&accounts, &snapshot, |_| Ok(None));
        assert!(plan.grants.is_empty());
        assert!(plan.revokes.is_empty());
        assert!(matches!(
            &plan.entries[0].outcome,
            AgentPlanOutcome::Failed(message) if message.contains("not allowed")
        ));
    }

    #[test]
    fn fetch_dashboard_accounts_sends_bearer_and_hides_token_from_errors() {
        let mock = MockServer::start(Arc::new(|req: &MockRequest| {
            if req.path == "/api/dashboard/state" {
                if req.header("authorization") == Some("Bearer good-token") {
                    assert!(req.header("cookie").is_none());
                    return MockReply::json(
                        200,
                        r#"{"roblox":{"accounts":[{"id":"a1","label":"Agent 1","username":"agent_one","robloxUserId":42,"displayName":"Agent One","enabled":true,"status":"online"}]}}"#,
                    );
                }
                return MockReply::json(401, r#"{"error":"unauthorized"}"#);
            }
            MockReply::json(404, "{}")
        }))
        .unwrap();

        let good = VaultPlatformConfig {
            base_url: mock.base.clone(),
            admin_token: "good-token".into(),
        };
        let accounts = fetch_dashboard_accounts(&good).unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].username, "agent_one");

        let bad = VaultPlatformConfig {
            base_url: mock.base.clone(),
            admin_token: "wrong-token".into(),
        };
        let error = fetch_dashboard_accounts(&bad).unwrap_err().to_string();
        assert!(error.contains("rejected the admin token"));
        assert!(!error.contains("wrong-token"));
    }

    #[test]
    fn run_agent_sync_resolves_and_saves_batched_changes() {
        let mock = MockServer::start(Arc::new(|req: &MockRequest| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/api/dashboard/state") => {
                    if req.header("authorization") != Some("Bearer test-token") {
                        return MockReply::json(401, r#"{"error":"unauthorized"}"#);
                    }
                    MockReply::json(
                        200,
                        r#"{"roblox":{"accounts":[
                            {"id":"a1","label":"Agent 1","username":"agent_one","robloxUserId":501,"displayName":"Agent One","enabled":true,"status":"online"},
                            {"id":"a2","label":"Agent 2","username":"agent_two","robloxUserId":502,"displayName":"Agent Two","enabled":true,"status":"online"},
                            {"id":"a3","label":"Agent 3","username":"agent_three","robloxUserId":null,"displayName":"Agent Three","enabled":true,"status":"ready"},
                            {"id":"a4","label":"Agent 4","username":"agent_four","robloxUserId":504,"displayName":"Agent Four","enabled":true,"status":"online"}
                        ]}}"#,
                    )
                }
                ("POST", "/users/v1/usernames/users") => {
                    let body = String::from_utf8_lossy(&req.body);
                    assert!(body.contains("agent_three"));
                    MockReply::json(
                        200,
                        r#"{"data":[{"id":503,"name":"agent_three","displayName":"Agent Three"}]}"#,
                    )
                }
                ("POST", "/develop/v2/universes/777/permissions_batched") => {
                    MockReply::json(200, "{}")
                }
                ("DELETE", "/develop/v2/universes/777/permissions_batched") => {
                    MockReply::json(200, "{}")
                }
                _ => MockReply::json(404, "{}"),
            }
        }))
        .unwrap();

        let api = CloudApi::new(test_session(), Endpoints::mock(&mock.base), None);
        let snapshot = snapshot_with(vec![
            user_entry(502, "agent_two", CollaboratorAction::Play),
            user_entry(504, "agent_four", CollaboratorAction::Admin),
        ]);
        let config = VaultPlatformConfig {
            base_url: mock.base.clone(),
            admin_token: "test-token".into(),
        };
        let summary = run_agent_collaborator_sync(&api, &snapshot, &config).unwrap();
        assert_eq!(summary.added(), 2);
        assert_eq!(summary.upgraded(), 1);
        assert_eq!(summary.skipped(), 1);
        assert_eq!(summary.failed(), 0);
        assert!(summary.has_changes());

        let requests = mock.requests();
        let grant_post = requests
            .iter()
            .find(|req| {
                req.method == "POST" && req.path == "/develop/v2/universes/777/permissions_batched"
            })
            .expect("batched grant POST");
        let grant_body = String::from_utf8_lossy(&grant_post.body);
        assert!(grant_body.contains("\"subjectId\":501"));
        assert!(grant_body.contains("\"subjectId\":502"));
        assert!(grant_body.contains("\"subjectId\":503"));
        assert!(!grant_body.contains("\"subjectId\":504"));
        assert!(grant_body.contains("\"action\":\"Edit\""));

        let revoke_delete = requests
            .iter()
            .find(|req| {
                req.method == "DELETE"
                    && req.path == "/develop/v2/universes/777/permissions_batched"
            })
            .expect("batched revoke DELETE");
        let revoke_body = String::from_utf8_lossy(&revoke_delete.body);
        assert!(revoke_body.contains("\"subjectId\":502"));
        assert!(revoke_body.contains("\"action\":\"Play\""));
    }

    #[test]
    fn failed_batch_save_marks_planned_accounts_failed() {
        let mut summary = AgentAddSummary {
            accounts: vec![
                AgentAccountResult {
                    account_id: "a1".into(),
                    label: "Agent 1".into(),
                    username: "agent_one".into(),
                    user_id: Some(501),
                    outcome: AgentAccountOutcome::Added,
                    detail: None,
                },
                AgentAccountResult {
                    account_id: "a2".into(),
                    label: "Agent 2".into(),
                    username: "agent_two".into(),
                    user_id: Some(502),
                    outcome: AgentAccountOutcome::Skipped,
                    detail: Some("already has Edit".into()),
                },
            ],
            save_error: None,
        };
        mark_save_failed(&mut summary, "HTTP 500".into());
        assert_eq!(summary.added(), 0);
        assert_eq!(summary.failed(), 1);
        assert_eq!(summary.skipped(), 1);
        assert_eq!(summary.save_error.as_deref(), Some("HTTP 500"));
        assert!(!summary.has_changes());
    }
}
