# querymt

Python bindings for QueryMT.

## Install

From the repository root:

```bash
python -m venv .venv
source .venv/bin/activate
pip install maturin
maturin develop --manifest-path crates/py/querymt-py/Cargo.toml
```

Then verify the module imports:

```bash
python -c "import querymt; print(querymt.__all__)"
```

## Quick Start

```python
import asyncio
import querymt


async def main() -> None:
    registry = await querymt.Registry.default()
    provider = await registry.provider("openai", model="gpt-4o-mini")
    response = await provider.chat([
        {"role": "user", "content": "Say hello briefly."}
    ])
    print(response.text)


asyncio.run(main())
```

## Examples

- `crates/py/querymt-py/examples/chat.py`
- `crates/py/querymt-py/examples/stream_chat.py`
- `crates/py/querymt-py/examples/tools_chat.py`
- `crates/py/querymt-py/examples/tools_stream_chat.py`
- `crates/py/querymt-py/examples/share_provider.py`
- `crates/py/querymt-py/examples/remote_chat.py`

## LAN Provider Sharing

`MeshRuntime.lan()` always enforces peer access, as the agent does. A connected
peer can use a model you share with `share_provider(..., allowed_models=[...])`
only when it has a saved grant on this host or the LAN default allows it.
Grants can narrow but never expand `allowed_models`.

**By default nothing is shared.** `lan_access` defaults to `"none"`, so a script
that calls `MeshRuntime.lan()` and `share_provider(...)` refuses every request
with an access error, and `share_provider` issues a `UserWarning` (through
Python's `warnings`) saying so. A peer without access does not see the provider
in this host's catalog either, so its `find_provider(...)` reports the provider
as not found on the mesh. Choose how peers get access:

- **A trusted network.** `lan_access="full"` gives peers connected from a
  private-network address (RFC 1918, loopback, link-local or IPv6 unique-local)
  Full access to what you share, unless a saved grant says otherwise:

  ```python
  runtime = await querymt.MeshRuntime.lan(lan_access="full")
  ```

- **Per-peer grants and quotas.** Pass the path to a host-managed mesh state
  file:

  ```python
  runtime = await querymt.MeshRuntime.lan(peer_access_store="/path/to/mesh_state.json")
  ```

  This option does not change the node's identity. Grants in the file must be
  for this host's `runtime.peer_id` and the authenticated calling peer. A new
  file starts with no grants; a file that cannot be opened fails startup. A
  saved grant, including No access, always wins over `lan_access`. Both options
  combine: `lan_access="full"` applies to peers the file has no grant for.

Without `peer_access_store`, grants live in memory: they start empty and are
lost when the runtime stops. Any `lan_access` value other than `"none"` or
`"full"` raises `ValueError`.

A client needs no grants of its own to use what a host shares:
`MeshRuntime.lan()` is enough. Every node must run a build with the same mesh
protocol; a peer on an older build is refused with an error saying its node must
run a compatible build.

Use the Rust `GrantStore` and `QuotaStore` APIs to provision the host file while
it is stopped. Do not run another process that writes the same store or uses
the same mesh identity while this runtime is active. This API hosts providers,
not agent sessions.

## Tool Calling

You can pass tool definitions as plain Python dictionaries matching QueryMT's `Tool` schema:

```python
TOOLS = [
    {
        "type": "function",
        "function": {
            "name": "lookup_weather",
            "description": "Look up the current weather for a city.",
            "parameters": {
                "type": "object",
                "properties": {
                    "city": {
                        "type": "string",
                        "description": "City name"
                    }
                },
                "required": ["city"],
            },
        },
    }
]
```

Use them with `chat_with_tools(...)` or `chat_stream_with_tools(...)` (thin Python wrappers over a Rust `ChatCall`).

## Helper Builders

The module exposes canonical helper builders:

- `querymt.user_message(input_parts)` creates `{role: "user", input: [...]}`.
- `querymt.assistant_message(output)` creates `{role: "assistant", output: {...}}`.
- `querymt.text_part(...)`
- `querymt.inline_attachment(...)`
- `querymt.url_attachment(...)`
- `querymt.tool_result(...)`
- `querymt.function_tool(...)`

Generated reasoning and function calls are represented only in canonical assistant
`output`; there are no generated-content input builders. Attachments use one
canonical shape instead of separate image, image-URL, PDF, audio, and
resource-link block variants.
