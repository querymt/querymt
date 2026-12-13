//! The members `[[remote_agents]]` make, as the composition root wraps the
//! data of `querymt_agent_mesh::remote_setup::remote_members_from_config`
//! (`api/agent.rs`). Moved from the mesh's `test_helpers` (DEV-104).

use querymt_agent_core::delegation::roster::MemberOrigin;
use querymt_agent_runtime::config::{MeshPeerConfig, RemoteAgentConfig};
use querymt_agent_runtime::delegation::roster::{Member, MemberAgent};

pub fn remote_members_from_config(
    remotes: &[RemoteAgentConfig],
    peers: &[MeshPeerConfig],
) -> anyhow::Result<Vec<Member>> {
    Ok(
        querymt_agent_mesh::remote_setup::remote_members_from_config(remotes, peers)?
            .into_iter()
            .map(|(info, remote)| {
                Member::built(info, MemberOrigin::Config, MemberAgent::Remote(remote))
            })
            .collect(),
    )
}
