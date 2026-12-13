//! Skills published by MCP servers (MCP Skills extension, SEP-2640).
//!
//! Verified loading of a skill's `SKILL.md` and files. The discovery
//! (listing eligible servers' skills into the session's MCP snapshot) is
//! kernel MCP code in `agent::mcp_skills`, whose [`McpSkill`] this reads.

use base64::Engine as _;
use querymt_agent_runtime::agent::mcp_skills::{McpSkill, sanitize_description};
use rmcp::{
    RoleClient,
    model::{
        GetSkillRequestParams, ReadResourceRequestParams, ResourceContents, Skill, SkillResource,
        SkillResources,
    },
    service::Peer,
};

/// Largest `SKILL.md` or supporting file accepted from a server.
pub const MCP_SKILL_MAX_BYTES: u64 = 256 * 1024;

/// Longest a server may take for one skill load request (`skills/get` or a
/// resource read). A stalled server must not hang the `skill` tool call.
pub const MCP_SKILL_LOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A verified, parsed MCP skill.
#[derive(Debug)]
pub struct LoadedMcpSkill {
    pub description: String,
    /// Markdown body without frontmatter.
    pub body: String,
    /// Skill-relative file keys a `file` argument accepts; `None` for a
    /// dynamic skill, whose files are not listed.
    pub files: Option<Vec<String>>,
}

fn rejected(id: &str, message: impl std::fmt::Display) -> String {
    format!("MCP skill '{id}' rejected: {message}")
}

/// Fetch the skill's current entry (`skills/get`), bounded by
/// [`MCP_SKILL_LOAD_TIMEOUT`].
async fn fetch_current_entry(skill: &McpSkill, id: &str) -> Result<Skill, String> {
    let response = tokio::time::timeout(
        MCP_SKILL_LOAD_TIMEOUT,
        skill
            .peer
            .get_skill(GetSkillRequestParams::new(skill.skill.uri.clone())),
    )
    .await
    .map_err(|_| {
        rejected(
            id,
            format!(
                "skills/get timed out after {}s",
                MCP_SKILL_LOAD_TIMEOUT.as_secs()
            ),
        )
    })?
    .map_err(|error| rejected(id, format!("skills/get failed: {error}")))?;
    Ok(response.skill)
}

/// Re-check the entry returned at load time against the listed one.
pub fn check_entry(listed: &Skill, current: &Skill) -> Result<(), String> {
    current.validate().map_err(|error| error.to_string())?;
    if current.uri != listed.uri {
        return Err(format!(
            "its URI changed from {} to {}",
            listed.uri, current.uri
        ));
    }
    if current.name() != listed.name() {
        return Err(format!(
            "its name changed from '{}' to '{}'",
            listed.name(),
            current.name()
        ));
    }
    Ok(())
}

/// Pick exactly the content whose URI equals `uri` and return its bytes.
/// Other contents are ignored. Text is taken as UTF-8 bytes, a blob must be
/// valid base64.
pub fn select_content(uri: &str, contents: Vec<ResourceContents>) -> Result<Vec<u8>, String> {
    for content in contents {
        match content {
            ResourceContents::TextResourceContents {
                uri: content_uri,
                text,
                ..
            } if content_uri == uri => return Ok(text.into_bytes()),
            ResourceContents::BlobResourceContents {
                uri: content_uri,
                blob,
                ..
            } if content_uri == uri => {
                // Bound the work before decoding: base64 inflates by 4/3.
                if blob.len() as u64 > MCP_SKILL_MAX_BYTES / 3 * 4 + 8 {
                    return Err(format!(
                        "{uri} exceeds the {MCP_SKILL_MAX_BYTES} byte limit"
                    ));
                }
                return base64::engine::general_purpose::STANDARD
                    .decode(blob.as_bytes())
                    .map_err(|error| format!("{uri} is not valid base64: {error}"));
            }
            _ => {}
        }
    }
    Err(format!("the server returned no content for {uri}"))
}

/// Read one resource and return the bytes of exactly that URI, bounded by
/// [`MCP_SKILL_MAX_BYTES`].
pub async fn read_uri_bytes(peer: &Peer<RoleClient>, uri: &str) -> Result<Vec<u8>, String> {
    let result = tokio::time::timeout(
        MCP_SKILL_LOAD_TIMEOUT,
        peer.read_resource(ReadResourceRequestParams::new(uri)),
    )
    .await
    .map_err(|_| {
        format!(
            "reading {uri} timed out after {}s",
            MCP_SKILL_LOAD_TIMEOUT.as_secs()
        )
    })?
    .map_err(|error| format!("reading {uri} failed: {error}"))?;
    let bytes = select_content(uri, result.contents)?;
    if bytes.len() as u64 > MCP_SKILL_MAX_BYTES {
        return Err(format!(
            "{uri} is {} bytes, over the {MCP_SKILL_MAX_BYTES} byte limit",
            bytes.len()
        ));
    }
    Ok(bytes)
}

/// The skill-relative keys of a manifest's supporting files (everything but
/// `SKILL.md`). Entries whose relative path is not a plain path are not
/// listed, since the `file` argument would reject them.
fn listable_files(skill: &Skill, files: &[SkillResource]) -> Vec<String> {
    let Some(root) = skill.uri.strip_suffix("SKILL.md") else {
        return Vec::new();
    };
    let mut keys: Vec<String> = files
        .iter()
        .filter(|file| file.uri != skill.uri)
        .filter_map(|file| file.uri.strip_prefix(root))
        .filter(|rel| normalize_file_path(rel).is_ok())
        .map(str::to_string)
        .collect();
    keys.sort();
    keys
}

/// Validate and normalize a skill-relative `file` argument. Applies to every
/// skill kind and runs before anything is read or requested.
///
/// Rejected: empty, absolute or scheme-qualified paths; queries, fragments
/// and backslashes; empty, `.` and `..` segments, also percent-encoded;
/// encoded separators (`%2f`, `%5c`) and control characters.
pub fn normalize_file_path(file: &str) -> Result<String, String> {
    let bad = |why: &str| Err(format!("invalid file path '{file}': {why}"));
    if file.is_empty() {
        return bad("empty");
    }
    if file.starts_with('/') {
        return bad("absolute paths are not allowed");
    }
    if file.contains(['?', '#']) {
        return bad("queries and fragments are not allowed");
    }
    if file.contains('\\') {
        return bad("backslashes are not allowed");
    }
    if file.chars().any(char::is_control) {
        return bad("control characters are not allowed");
    }
    for (index, segment) in file.split('/').enumerate() {
        if segment.is_empty() {
            return bad("empty segments are not allowed");
        }
        if index == 0 && segment.contains(':') {
            return bad("scheme-qualified or drive paths are not allowed");
        }
        let decoded = percent_decode(segment);
        if decoded == "." || decoded == ".." {
            return bad("'.' and '..' segments are not allowed");
        }
        if decoded.contains(['/', '\\', '?', '#']) || decoded.chars().any(char::is_control) {
            return bad("encoded separators are not allowed");
        }
        if index == 0 && decoded.contains(':') {
            return bad("scheme-qualified or drive paths are not allowed");
        }
    }
    Ok(file.to_string())
}

/// Decode `%XX` escapes (invalid escapes stay as written); invalid UTF-8 is
/// replaced, which can only make a check stricter.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = text.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Read a supporting file of an MCP skill.
///
/// `path` is already normalized. For a file manifest only listed files are
/// readable: that is decided from the listed entry before any request, then
/// the current entry is re-checked and the bytes are verified against it. A
/// dynamic skill resolves the path under its root and reads it unverified,
/// bounded by [`MCP_SKILL_MAX_BYTES`].
pub async fn load_mcp_file(skill: &McpSkill, path: &str) -> Result<String, String> {
    let id = skill.callable_id();
    let root = skill
        .skill
        .uri
        .strip_suffix("SKILL.md")
        .ok_or_else(|| rejected(&id, "its URI does not end in SKILL.md"))?
        .to_string();
    let uri = format!("{root}{path}");

    let bytes = match &skill.skill.resources {
        SkillResources::Files(files) => {
            if !listable_files(&skill.skill, files)
                .iter()
                .any(|key| key == path)
            {
                return Err(rejected(
                    &id,
                    format!("file '{path}' is not listed in its manifest"),
                ));
            }
            let current = fetch_current_entry(skill, &id).await?;
            check_entry(&skill.skill, &current)
                .map_err(|error| rejected(&id, format!("integrity error: {error}")))?;
            let SkillResources::Files(current_files) = &current.resources else {
                return Err(rejected(
                    &id,
                    "integrity error: the manifest changed to dynamic",
                ));
            };
            let entry = current_files
                .iter()
                .find(|file| file.uri == uri)
                .ok_or_else(|| {
                    rejected(
                        &id,
                        format!("file '{path}' is no longer listed in its manifest"),
                    )
                })?;
            if entry.size > MCP_SKILL_MAX_BYTES {
                return Err(rejected(
                    &id,
                    format!(
                        "file '{path}' is declared as {} bytes, over the {MCP_SKILL_MAX_BYTES} byte limit",
                        entry.size
                    ),
                ));
            }
            let bytes = read_uri_bytes(&skill.peer, &uri)
                .await
                .map_err(|error| rejected(&id, error))?;
            entry
                .verify(&bytes)
                .map_err(|error| rejected(&id, format!("integrity error: {error}")))?;
            bytes
        }
        SkillResources::Dynamic => read_uri_bytes(&skill.peer, &uri)
            .await
            .map_err(|error| rejected(&id, error))?,
        _ => {
            return Err(rejected(
                &id,
                "integrity error: unsupported resources declaration",
            ));
        }
    };
    String::from_utf8(bytes).map_err(|_| rejected(&id, format!("file '{path}' is not valid UTF-8")))
}

/// Load one MCP skill: fetch and re-check its current entry, read and verify
/// its `SKILL.md`, parse it and require the listed name. Every failure names
/// the skill and returns no content.
pub async fn load_mcp_skill(skill: &McpSkill) -> Result<LoadedMcpSkill, String> {
    let id = skill.callable_id();
    let current = fetch_current_entry(skill, &id).await?;
    check_entry(&skill.skill, &current)
        .map_err(|error| rejected(&id, format!("integrity error: {error}")))?;

    let entry = match &current.resources {
        SkillResources::Files(files) => {
            let entry = files
                .iter()
                .find(|file| file.uri == current.uri)
                .ok_or_else(|| {
                    rejected(&id, "integrity error: the manifest has no SKILL.md entry")
                })?;
            if entry.size > MCP_SKILL_MAX_BYTES {
                return Err(rejected(
                    &id,
                    format!(
                        "SKILL.md is declared as {} bytes, over the {MCP_SKILL_MAX_BYTES} byte limit",
                        entry.size
                    ),
                ));
            }
            Some(entry)
        }
        SkillResources::Dynamic => None,
        _ => {
            return Err(rejected(
                &id,
                "integrity error: unsupported resources declaration",
            ));
        }
    };

    let bytes = read_uri_bytes(&skill.peer, &current.uri)
        .await
        .map_err(|error| rejected(&id, error))?;
    if let Some(entry) = entry {
        entry
            .verify(&bytes)
            .map_err(|error| rejected(&id, format!("integrity error: {error}")))?;
    }
    let text =
        String::from_utf8(bytes).map_err(|_| rejected(&id, "SKILL.md is not valid UTF-8"))?;
    let (metadata, body) = crate::parser::parse_skill_str(&text, &current.uri)
        .map_err(|error| rejected(&id, format!("{error:#}")))?;
    if metadata.name != skill.name() {
        return Err(rejected(
            &id,
            format!(
                "SKILL.md names itself '{}', the server listed '{}'",
                metadata.name,
                skill.name()
            ),
        ));
    }
    // Advertise only files `load_mcp_file` will accept: it checks the cached
    // listing first and then requires the file in the current manifest, so a
    // cached manifest narrows the list to the files present in both. A
    // dynamic current entry lists nothing.
    let files = match &current.resources {
        SkillResources::Files(current_files) => {
            let current_keys = listable_files(&current, current_files);
            match &skill.skill.resources {
                SkillResources::Files(cached_files) => Some(
                    listable_files(&skill.skill, cached_files)
                        .into_iter()
                        .filter(|key| current_keys.contains(key))
                        .collect(),
                ),
                _ => Some(current_keys),
            }
        }
        _ => None,
    };
    Ok(LoadedMcpSkill {
        description: sanitize_description(&metadata.description),
        body,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_accepts_plain_relative_paths() {
        for ok in ["a.md", "refs/guide.md", "a-b_c/d.txt", "100%.txt"] {
            assert_eq!(normalize_file_path(ok).as_deref(), Ok(ok), "{ok}");
        }
    }

    #[test]
    fn normalize_rejects_unsafe_paths() {
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../x",
            "./x",
            "a/./x",
            "a/..",
            "a//b",
            "a/",
            "C:/x",
            "file:x",
            "x:y/z",
            "a?b",
            "a#b",
            "a\\b",
            "%2e%2e/x",
            "%2E./x",
            ".%2e/x",
            "a/%2e%2E/x",
            "a%2fb",
            "a%2Fb",
            "a%5cb",
            "a%3fb",
            "%2fetc",
            "a\nb",
        ] {
            assert!(
                normalize_file_path(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[tokio::test]
    async fn advertised_files_are_the_ones_load_mcp_file_accepts() {
        use querymt_agent_runtime::test_utils::mcp_harness::{
            HarnessOptions, McpHarness, ScriptedSkill,
        };
        let base = || ScriptedSkill::new("a", "A").with_file("x.md", b"X");
        let h = McpHarness::start(HarnessOptions {
            skills: Some(vec![base().with_file("y.md", b"Y")]),
            ..HarnessOptions::default()
        })
        .await;
        let skill = h.tool_state.load().skills[0].clone();

        // `y.md` was listed when cached but is gone now: not advertised.
        h.set_skills(vec![base()]);
        let loaded = load_mcp_skill(&skill).await.unwrap();
        assert_eq!(loaded.files, Some(vec!["x.md".to_string()]));
        assert!(load_mcp_file(&skill, "y.md").await.is_err());

        // `z.md` is new on the server but not in the cached listing, which
        // `load_mcp_file` checks first: not advertised either.
        h.set_skills(vec![base().with_file("y.md", b"Y").with_file("z.md", b"Z")]);
        let loaded = load_mcp_skill(&skill).await.unwrap();
        assert_eq!(
            loaded.files,
            Some(vec!["x.md".to_string(), "y.md".to_string()])
        );
        assert!(load_mcp_file(&skill, "z.md").await.is_err());
        assert_eq!(load_mcp_file(&skill, "y.md").await.unwrap(), "Y");

        // A current dynamic entry lists no files.
        h.set_skills(vec![ScriptedSkill::new("a", "A").dynamic()]);
        assert_eq!(load_mcp_skill(&skill).await.unwrap().files, None);
    }
}
