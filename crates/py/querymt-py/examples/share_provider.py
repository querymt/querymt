import asyncio

import querymt


async def main() -> None:
    registry = await querymt.Registry.default()
    # lan_access="full" gives every peer on your private network Full access to
    # what is shared below (here: gpt-4o-mini on your OpenAI key). The default,
    # "none", shares nothing until a grant exists. Use it only on a network you
    # trust, or pass peer_access_store=... to grant peers one by one.
    runtime = await querymt.MeshRuntime.lan(node_name="python-share", lan_access="full")
    share = await runtime.share_provider(
        registry=registry,
        provider="openai",
        allowed_models=["gpt-4o-mini"],
    )

    print(f"sharing openai on peer_id={runtime.peer_id}")
    await share.wait()


if __name__ == "__main__":
    asyncio.run(main())
