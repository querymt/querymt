//! Discovery of the skills MCP servers publish (MCP Skills extension,
//! SEP-2640), done when a server connects: which servers are eligible, the
//! listing filter and the bounded listing call.
//!
//! This is kernel MCP code (deviations.md DEV-80): `McpSkill` holds an `rmcp`
//! peer and the callers are the kernel's connection code. The verified loading
//! of a skill's `SKILL.md` and files stays with the skills extension, which
//! reads [`McpSkill`].

use rmcp::{RoleClient, model::Skill, service::Peer};
use std::sync::Arc;

/// Longest description shown to the model, in characters (the Agent Skills
/// description limit).
const MCP_SKILL_DESCRIPTION_MAX: usize = 1024;

/// Longest a server may take to list its skills. Discovery is best-effort and
/// runs while a session is being created, so a stalled server must not block
/// it; on timeout the server simply contributes no skills.
const MCP_SKILL_LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// One valid skill published by a connected MCP server.
pub struct McpSkill {
    pub server_name: String,
    /// The validated listing entry; its description is already sanitized.
    pub skill: Skill,
    pub peer: Peer<RoleClient>,
}

impl McpSkill {
    /// The skill name from the frontmatter. [`Skill::validate`] guarantees it
    /// never contains `.`.
    pub fn name(&self) -> &str {
        self.skill.name()
    }

    /// Callable ID: `<server>.<name>`.
    pub fn callable_id(&self) -> String {
        format!("{}.{}", self.server_name, self.name())
    }
}

impl std::fmt::Debug for McpSkill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpSkill")
            .field("server_name", &self.server_name)
            .field("uri", &self.skill.uri)
            .finish()
    }
}

/// Remove control characters, collapse whitespace runs (including newlines)
/// to one space and truncate to [`MCP_SKILL_DESCRIPTION_MAX`] characters with
/// an ellipsis.
pub fn sanitize_description(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MCP_SKILL_DESCRIPTION_MAX + 4));
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if ch.is_control() {
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    if out.chars().count() > MCP_SKILL_DESCRIPTION_MAX {
        let mut truncated: String = out.chars().take(MCP_SKILL_DESCRIPTION_MAX - 1).collect();
        truncated.push('…');
        truncated
    } else {
        out
    }
}

/// Whether a server's name allows unambiguous `server.skill` callable IDs.
fn server_name_is_eligible(server_name: &str) -> bool {
    !server_name.contains('.')
}

/// Keep only the usable entries of a listing: those that pass
/// [`Skill::validate`] (which includes the Agent Skills naming rule, so a name
/// never contains `.`) and whose name is unique within the server. Descriptions
/// are sanitized. Dropped entries are logged with the server name and URI.
///
/// Servers built on rmcp already validate what they send; this is the defence
/// against the ones that do not.
fn filter_listed_skills(server_name: &str, listed: Vec<Skill>) -> Vec<Skill> {
    let mut seen = std::collections::HashSet::new();
    let mut kept = Vec::new();
    for mut skill in listed {
        if let Err(error) = skill.validate() {
            log::warn!(
                "MCP server '{server_name}': excluding invalid skill '{}': {error}",
                skill.uri
            );
            continue;
        }
        if !seen.insert(skill.name().to_string()) {
            log::warn!(
                "MCP server '{server_name}': excluding duplicate skill name '{}' ({})",
                skill.name(),
                skill.uri
            );
            continue;
        }
        skill.frontmatter.description = sanitize_description(&skill.frontmatter.description);
        kept.push(skill);
    }
    kept
}

/// List the skills of one connected server.
///
/// Returns `None` when the server is not eligible (no skills extension, or a
/// name containing `.`, which is logged) or when listing failed (logged);
/// returns `Some(skills)` otherwise. Never fails the connection, and never
/// waits longer than [`MCP_SKILL_LIST_TIMEOUT`].
pub async fn discover_server_skills(
    server_name: &str,
    peer: &Peer<RoleClient>,
) -> Option<Vec<Arc<McpSkill>>> {
    let declares = peer
        .peer_info()
        .is_some_and(|info| info.capabilities.supports_skills());
    if !declares {
        return None;
    }
    if !server_name_is_eligible(server_name) {
        log::warn!(
            "MCP server '{server_name}' declares skills but its name contains '.'; \
             its skills are not offered (rename the server to enable them)"
        );
        return None;
    }
    discover_with_timeout(server_name, peer, MCP_SKILL_LIST_TIMEOUT).await
}

async fn discover_with_timeout(
    server_name: &str,
    peer: &Peer<RoleClient>,
    timeout: std::time::Duration,
) -> Option<Vec<Arc<McpSkill>>> {
    let listing = match tokio::time::timeout(timeout, peer.list_all_skills()).await {
        Ok(listing) => listing,
        Err(_) => {
            log::warn!(
                "MCP server '{server_name}': listing skills timed out after {}s",
                timeout.as_secs_f32()
            );
            return None;
        }
    };
    match listing {
        Ok(listed) => Some(
            filter_listed_skills(server_name, listed)
                .into_iter()
                .map(|skill| {
                    Arc::new(McpSkill {
                        server_name: server_name.to_string(),
                        skill,
                        peer: peer.clone(),
                    })
                })
                .collect(),
        ),
        Err(error) => {
            log::warn!("MCP server '{server_name}': listing skills failed: {error}");
            None
        }
    }
}

/// Whether a connected server can contribute skills: it declares the
/// extension and its name allows unambiguous `server.skill` IDs.
pub fn is_skill_server(server_name: &str, peer: &Peer<RoleClient>) -> bool {
    server_name_is_eligible(server_name)
        && peer
            .peer_info()
            .is_some_and(|info| info.capabilities.supports_skills())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{SkillFrontmatter, SkillResources};

    fn listed(uri: &str, name: &str) -> Skill {
        Skill::new(
            uri,
            SkillFrontmatter::new(name, "d"),
            SkillResources::Dynamic,
        )
    }

    #[test]
    fn filter_drops_invalid_entries_and_keeps_valid_siblings() {
        let long = "a".repeat(65);
        let invalid = [
            listed("skill://bad/README.md", "bad"),
            listed("skill://one/SKILL.md", "two"),
            listed("skill://v1.2/SKILL.md", "v1.2"),
            listed("skill://Upper/SKILL.md", "Upper"),
            listed("skill://a--b/SKILL.md", "a--b"),
            listed("skill://-lead/SKILL.md", "-lead"),
            listed(&format!("skill://{long}/SKILL.md"), &long),
        ];
        for bad in invalid {
            let uri = bad.uri.clone();
            let kept = filter_listed_skills("srv", vec![bad, listed("skill://ok/SKILL.md", "ok")]);
            let names: Vec<_> = kept.iter().map(Skill::name).collect();
            assert_eq!(names, ["ok"], "{uri} must be dropped");
        }
    }

    #[test]
    fn filter_keeps_the_first_of_two_entries_with_the_same_name() {
        let kept = filter_listed_skills(
            "srv",
            vec![
                listed("skill://a/x/SKILL.md", "x"),
                listed("skill://b/x/SKILL.md", "x"),
            ],
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].uri, "skill://a/x/SKILL.md");
    }

    #[tokio::test]
    async fn stalled_skill_listing_times_out_instead_of_blocking() {
        use crate::test_utils::mcp_harness::{HarnessOptions, McpHarness, ScriptedSkill};
        let h = McpHarness::start(HarnessOptions {
            skills: Some(vec![ScriptedSkill::new("a", "A")]),
            ..HarnessOptions::default()
        })
        .await;
        let peer = h.running.peer().clone();
        let timeout = std::time::Duration::from_millis(100);
        assert!(
            discover_with_timeout("harness", &peer, timeout)
                .await
                .is_some()
        );

        h.set_stall_list(true);
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            discover_with_timeout("harness", &peer, timeout),
        )
        .await
        .expect("discovery must be bounded by its own timeout");
        assert!(outcome.is_none(), "a stalled server contributes no skills");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn sanitize_collapses_whitespace_and_strips_controls() {
        assert_eq!(sanitize_description("  a\n\n b\t\tc\u{7}d  "), "a b cd");
        assert_eq!(sanitize_description(""), "");
    }

    #[test]
    fn sanitize_truncates_to_the_limit() {
        let long = "word ".repeat(500);
        let out = sanitize_description(&long);
        assert_eq!(out.chars().count(), MCP_SKILL_DESCRIPTION_MAX);
        assert!(out.ends_with('…'));
        assert!(!out.contains('\n'));
    }
}
