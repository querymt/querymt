## ADDED Requirements

### Requirement: Local vLLM recipe sessions
A local session SHALL list recipes and variants under matching provider names, expose readiness and refuse missing files before binding. Selecting a ready `vllm_cpp` recipe SHALL retain its recipe id, apply the selected variant over the base options and load from the cache without a Hub lookup. It SHALL preserve unrelated local provider settings, the session system prompt and existing llama.cpp behavior. A node SHALL NOT offer or run vLLM recipes for peers.

#### Scenario: Local variant uses cached weights
- **WHEN** a user selects a ready snapshot or standalone GGUF variant, then resumes the session offline
- **THEN** the session reports the selected recipe id, uses the cached snapshot directory or GGUF path with the variant's settings, and makes no Hub request even with repository defaults on the provider

#### Scenario: Missing snapshot cannot replace a session model
- **WHEN** one indexed shard is absent and the user tries to select the recipe
- **THEN** the recipe is missing, selection identifies the missing download and the previous model remains selected

#### Scenario: vLLM recipes are local only
- **WHEN** a peer lists a node with ready vLLM and llama.cpp recipes and requests a vLLM recipe by id
- **THEN** no vLLM recipe is listed or served, no peer download starts and llama.cpp offers and selection are unchanged

#### Scenario: Snapshot preview identifies the repository
- **WHEN** the agent returns a snapshot recipe before download
- **THEN** the client sees its canonical repository reference and revision, not an empty model filename or invented GGUF metadata
