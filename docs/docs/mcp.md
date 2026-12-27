# MCP Integration

QueryMT includes support for integrating with **Model Context Protocol (MCP)** servers, leveraging the `rmcp` crate. In the context of QueryMT, MCP servers typically act as providers of tools or services that Large Language Models (LLMs) can interact with. This allows you to define complex functionalities or access external systems through a standardized MCP interface, and then make these capabilities available to your LLMs as tools.

Key components for MCP integration are found in the `crates/querymt/src/mcp/` directory.

## Core Concepts

*   **MCP Server:** An external process or service implementing the MCP protocol (as defined by `rmcp`). It exposes a set of "tools" (in the MCP sense, which are similar to functions) that can be invoked.
*   **`querymt::mcp::config::McpServerConfig`**: A configuration struct in QueryMT that specifies how to connect to an MCP server.
    *   `name`: A unique name for this MCP server configuration.
    *   `transport`: An `enum@querymt::mcp::config::McpServerTransportConfig` that defines the communication protocol and parameters. Supported transports include:
        *   **`Http`**: Connects to an MCP server over HTTP using the Streamable HTTP transport. Requires a `url` and optional `token`.
        *   **`Stdio`:** Spawns an MCP server as a child process and communicates with it over `stdin`/`stdout`. Requires the `command` to execute, optional `args`, and `envs`.
*   **`rmcp::RoleClient`**: The `rmcp` client used by QueryMT to communicate with an MCP server.
*   **`querymt::mcp::adapter::McpToolAdapter`**: A crucial adapter that bridges the gap between an MCP tool (`rmcp::model::Tool`) and QueryMT's tool system (`struct@querymt::chat::Tool` and `trait@querymt::tool_decorator::CallFunctionTool`).
    *   It converts the MCP tool's input schema into a `serde_json::Value` that QueryMT's LLMs can understand.
    *   It implements `CallFunctionTool`, so an MCP tool can be registered with `LLMBuilder` just like any other native Rust tool. When the LLM decides to call this tool, the `McpToolAdapter` forwards the call to the actual MCP server via the `rmcp` client.

## Workflow

1.  **Configure MCP Servers:**
    *   You define your MCP server connections in a configuration file (e.g., `mcp_config.toml`) that QueryMT can load using `mcp::config::Config::load()`. This file lists each MCP server and its transport details.

    ```toml
    # Example mcp_config.toml
    [[mcp]]
    name = "my_calculator_service"
    protocol = "stdio" # or "http"
    command = "/path/to/mcp_calculator_server_binary"
    # args = ["--port", "8080"] # if needed
    # envs = { VAR1 = "value1" } # optional environment variables

    [[mcp]]
    name = "external_data_api"
    protocol = "http"
    url = "https://api.example.com/mcp_endpoint"
    # token = "some-secret-token" # optional Bearer token
    ```

2.  **Start MCP Clients:**
    *   Your application uses `mcp::config::Config::create_mcp_clients()` to establish connections to all configured MCP servers. This returns a map of server names to `RunningService<RoleClient, Box<dyn DynService<RoleClient>>>` instances.

3.  **Discover Tools from MCP Server:**
    *   Once connected, you can query an MCP server for the list of tools it provides. The `rmcp` client would typically have a method like `list_tools()`. Each tool returned will be an `rmcp::model::Tool`.

4.  **Adapt MCP Tools for QueryMT:**
    *   For each `rmcp::model::Tool` you want to make available to your LLMs:
        *   Create an `McpToolAdapter` instance using `McpToolAdapter::try_new(mcp_tool, server, server_name)`, where:
            - `mcp_tool` is the `rmcp::model::Tool` from the server
            - `server` is the `ServerSink` from the `RunningService` for that MCP server
            - `server_name` is the unique name of the MCP server from your configuration
        This adapter converts the MCP tool's schema and handles the call forwarding.

5.  **Register Adapted Tools with `LLMBuilder`:**
    *   Add the `McpToolAdapter` instances to your `LLMBuilder` using the `add_tool()` method.

    ```rust
    // Conceptual Code
    use querymt::builder::LLMBuilder;
    use querymt::mcp::{config::Config as McpConfig, adapter::McpToolAdapter};
    // ... other imports ...

    let mcp_config = McpConfig::load("mcp_config.toml").await?;
    let mcp_clients = mcp_config.create_mcp_clients().await?;

    let calculator_client_service = mcp_clients.get("my_calculator_service").unwrap();
    let server = calculator_client_service.peer();
    let tools = server.list_all_tools().await?;
    let mcp_calc_tool_description = tools.into_iter().find(|t| t.name == "add").unwrap();

    let adapted_calc_tool = McpToolAdapter::try_new(
        mcp_calc_tool_description,
        calculator_client_service.client().sink().clone(),
        "my_calculator_service".to_string()
    )?;

    let llm = provider_registry
        .builder("some_provider")
        // ... other configs ...
        .add_tool(adapted_calc_tool) // Register the MCP tool adapter
        .build()
        .await?;
    ```

6.  **LLM Interaction:**
    *   When the LLM (configured with the adapted MCP tools) decides to use one of these tools:
        *   QueryMT's `ToolEnabledProvider` will invoke the `call()` method on the corresponding `McpToolAdapter`.
        *   The adapter will then use its `ServerSink` to send a `CallToolRequestParam` to the target MCP server.
        *   The MCP server executes its internal logic for that tool and returns a result.
        *   The `McpToolAdapter` receives this result and passes it back (as a JSON string) into the QueryMT tool-calling flow.
        *   The LLM receives this result and continues the conversation.

## Skills

Skill discovery is available only on connected MCP peers that declare the MCP Skills extension (`io.modelcontextprotocol/skills`). QueryMT sends `skills/list` on connection and again on `resources/list_changed`. Discovered skills appear in the agent's `skill` tool as `<server>.<skill-name>`, scoped to the sessions that attach the server. This includes HTTP and stdio MCP servers supplied by an ACP client.

Native MCP-over-ACP is a separate, tools-only binding. It does not negotiate the Skills extension or send skills requests.

*   Loading a skill fetches its entry with `skills/get`, reads `SKILL.md` through `resources/read`, and verifies the size and `sha256` digest from the manifest. Content over 256 KiB, or that does not match, is rejected.
*   Server skills ask for approval by default; allow them with `"<server>.*" = "allow"` under `[agent.skills.permissions]`.
*   Servers whose name contains a `.` offer no skills. `skills.mcp = false` turns the feature off.

See [Skills Configuration](agent/configuration.md#skills-configuration) for permissions, visibility rules and the `file` argument.

## Changing MCP servers of a session

An ACP client supplies MCP servers in `mcpServers` of `session/new`, `session/load` and `session/resume`. A running session's client-supplied servers are replaced through `session/resume`, without restarting the session:

```mermaid
sequenceDiagram
    participant C as Client
    participant A as Agent
    participant S as MCP servers
    C->>A: session/resume (mcpServers)
    A->>A: validate the list, compare with the session's servers
    alt nothing changed
        A-->>C: response (nothing connected or closed; skipped servers, if any)
    else a turn is running
        A-->>C: error: MCP servers can only change while the session is idle
    else idle
        A->>S: connect added and changed servers
        A->>A: commit: new tool set in one update
        A->>S: close replaced and dropped servers
        A-->>C: response (skipped servers, if any)
    end
```

*   **What counts as a change.** Servers are compared by name and settings. The order of servers, of a server's environment variables and of its headers does not matter; the order of its arguments does. Only added, changed and removed servers are touched; a connected server with the same settings keeps its connection (and its stdio process).
*   **Idle only.** A changed list is rejected while a turn of the session runs, with the error "MCP servers can only change while the session is idle"; send it again when the turn is over. A prompt that arrives while a change is applied waits for it and is offered the new tools.
*   **What stays untouched.** The session itself: its history, mode, model and the approvals given "for this session" stay, and no session start or end hook runs. Servers from the agent configuration, from `.agents/mcp.json` and from runtime attachments stay too; an empty `mcpServers` removes only the client-supplied ones. Removing a client-supplied server that overrode a configured one of the same name connects the configured one again; if that fails the resume fails and the session keeps what it had.
*   **Sending the same list again retries.** A client-supplied server that was skipped, or whose connection the agent saw end, is connected again when the list is sent again. The end of a stdio server's process is noticed; a dead HTTP server may not be, and then sending the same list does not reconnect it (its tool calls fail; send the list without it and then with it again to reconnect it). A server that fails is skipped and reported in `_meta.querymt.skippedMcpServers` of the response with its `kind` (`connect_failed` for a connection failure, with the error text), and the resume still succeeds. Every `session/resume` response of a local session lists the servers the session currently skips; the entry is left out when there are none.
*   **One list per session.** The client-supplied servers are shared by all clients attached to the session: a resume from any client replaces the list for all of them.
*   **`session/load` does not change servers.** For a session that is already running, `session/load` keeps its current client-supplied servers whatever `mcpServers` it carries. For a session that is not running, load and resume start it with the request's servers.
*   **Sessions on another node.** Client-supplied servers are not applied to a session hosted on another mesh node. The resume succeeds as without servers, and each requested server is reported with kind `unsupported_remote`.

An agent that supports this reports `features.session_mcp_replace: true` in its `querymt/capabilities` response.

## Benefits of MCP Integration

*   **Decoupling:** Keep complex tool logic or integrations with external systems separate from your main LLM application code, managed within dedicated MCP servers.
*   **Standardization:** Use the MCP protocol as a standard way for LLMs to discover and invoke external capabilities.
*   **Reusability:** MCP servers and their tools can potentially be reused across multiple LLM applications or by other systems.
*   **Language Independence (for MCP servers):** MCP servers can be written in any language, as long as they implement the MCP protocol.

By integrating with MCP servers, QueryMT allows LLMs to leverage a broader ecosystem of tools and services in a structured and maintainable way.
