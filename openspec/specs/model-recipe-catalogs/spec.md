# model-recipe-catalogs Specification

## Purpose

Defines recipe catalogs: files of many recipes published at a URL, so recipes can be distributed and kept current without a QueryMT release. Covers the catalog file, configured sources, refresh and offline behaviour, building a catalog from a folder, and the seed catalog converted from club-3090.

## Requirements

### Requirement: Catalog file
A catalog SHALL be a JSON document of at most 4 MiB with `format` (integer, `1`), `name` (string, 1–64 characters) and `recipes` (array). Each entry of `recipes` SHALL be a recipe with the same keys as the TOML document, as a JSON object. A document with another `format`, or that is not valid JSON, SHALL be unusable as a whole, with an error naming the cause.

#### Scenario: Catalog with two recipes
- **WHEN** a catalog document has `format = 1` and two valid recipe objects
- **THEN** both recipes are available from that catalog

#### Scenario: Newer catalog format
- **WHEN** a catalog document has `format = 2`
- **THEN** the catalog is unusable, with an error saying it needs a newer QueryMT

### Requirement: Invalid catalog entries are skipped one by one
An invalid recipe in a catalog SHALL be skipped and reported with its id (or its position when it has none) and the cause; the catalog's other recipes SHALL stay available. When two entries have the same id, the first SHALL be used and the second reported.

#### Scenario: One entry sets a forbidden option
- **GIVEN** a catalog with three recipes, one of which sets `config.system`
- **WHEN** the catalog is read
- **THEN** two recipes are available and the third is reported, naming `config.system`

#### Scenario: Duplicate id in a catalog
- **GIVEN** a catalog with two entries with `id = "qwen4-q4"`
- **WHEN** the catalog is read
- **THEN** the first entry is available and the second is reported as a duplicate

### Requirement: Catalog sources
Catalog sources SHALL be read from `recipes/sources.toml` in the QueryMT configuration directory:
- `builtin` (boolean, default `true`): use the catalog QueryMT ships with, named `querymt`.
- `[[source]]` entries (default none), each with `name` (string, 1–32 characters from `a-z`, `0-9`, `-`, unique, not `querymt`) and `url` (string, an `https://` URL).

Without the file, the built-in catalog alone SHALL be used. The built-in catalog comes first, then the sources in file order.

#### Scenario: No sources file
- **WHEN** `recipes/sources.toml` does not exist
- **THEN** recipes come from the built-in catalog `querymt` only

#### Scenario: Extra source after the built-in
- **GIVEN** `sources.toml` lists a source `club` and both catalogs have a recipe `qwen4-q4`
- **WHEN** the id `qwen4-q4` is looked up in the catalogs
- **THEN** the built-in catalog's recipe is returned

#### Scenario: Built-in catalog turned off
- **GIVEN** `sources.toml` has `builtin = false` and one source `club`
- **WHEN** recipes are listed
- **THEN** only recipes from `club` and saved recipes are listed

### Requirement: Invalid sources file
An invalid `recipes/sources.toml` (unknown key, a `url` that is not `https://`, a duplicate or reserved `name`) SHALL be reported with an error naming the file and the key. Its sources SHALL NOT be used, and the built-in catalog SHALL be used.

#### Scenario: Source with a plain HTTP URL
- **WHEN** `sources.toml` has a source with `url = "http://example.com/c.json"`
- **THEN** an error names `sources.toml` and `source[0].url`, and only the built-in catalog is used

#### Scenario: Reserved source name
- **WHEN** `sources.toml` has a source named `querymt`
- **THEN** an error names `source[0].name`, and only the built-in catalog is used

### Requirement: Catalogs are cached and refreshed daily
Each catalog SHALL be kept as a local copy. A copy older than 24 hours SHALL be fetched again from the source's URL over HTTPS, with a 10-second limit. A fetched document that is unusable SHALL NOT replace the copy. Recipes SHALL be listed from the local copies without waiting for a fetch.

#### Scenario: Fresh copy is not fetched
- **GIVEN** a catalog's copy was fetched 2 hours ago
- **WHEN** recipes are listed
- **THEN** no request is sent for that catalog

#### Scenario: Stale copy is refreshed
- **GIVEN** a catalog's copy was fetched 30 hours ago
- **WHEN** catalogs are refreshed
- **THEN** the catalog is fetched and the copy replaced

#### Scenario: Fetch fails
- **GIVEN** a catalog's copy is 30 hours old and its host is unreachable
- **WHEN** catalogs are refreshed
- **THEN** the old copy stays in use, and the failure is reported naming the catalog and the cause

#### Scenario: Fetched catalog is broken
- **GIVEN** a source's URL now returns a document that is not valid JSON
- **WHEN** catalogs are refreshed
- **THEN** the previous copy stays in use and the error is reported

### Requirement: Built-in catalog works offline
QueryMT SHALL carry a copy of the built-in catalog from the time it was built. Until the built-in catalog has been fetched once, that copy SHALL be used.

#### Scenario: First run without network
- **GIVEN** a new installation with no network access
- **WHEN** recipes are listed
- **THEN** the recipes of the copy carried with QueryMT are listed

#### Scenario: Fetched copy replaces the carried one
- **GIVEN** the built-in catalog was fetched and has a recipe the carried copy lacks
- **WHEN** recipes are listed
- **THEN** that recipe is listed

### Requirement: Building a catalog from a folder
A catalog SHALL be buildable from a folder: every `*.toml` file in it and its subfolders is one recipe. The build SHALL fail, naming the file and the cause, when a file is not a valid recipe or two files have the same id. Recipes SHALL be written in id order, so the same folder always gives the same catalog bytes.

#### Scenario: Folder with valid recipes
- **WHEN** a catalog is built from a folder with three valid recipe files
- **THEN** the catalog holds those three recipes in id order

#### Scenario: Invalid recipe fails the build
- **WHEN** one file of the folder sets `config.system`
- **THEN** the build fails naming that file and `config.system`, and no catalog is written

#### Scenario: Same folder gives the same bytes
- **WHEN** a catalog is built twice from an unchanged folder
- **THEN** both results are byte-for-byte equal

### Requirement: Seed catalog comes from club-3090
The built-in catalog SHALL include recipes converted from club-3090 catalog entries that run on mainline llama.cpp and whose status is production, production with caveats, or experimental. Entries for other engines, and incubating, preview, upstream-gated or deprecated entries, SHALL NOT be converted.

#### Scenario: Mainline llama.cpp entry is converted
- **GIVEN** the club-3090 entry `llamacpp/qwen38-27b-single-iq4xs`, which runs on mainline llama.cpp with status experimental
- **WHEN** the catalog is converted
- **THEN** the built-in catalog has a recipe for it with status `experimental`

#### Scenario: vLLM entry is not converted
- **GIVEN** a club-3090 entry served by vLLM
- **WHEN** the catalog is converted
- **THEN** no recipe is made for it, and the conversion report lists it with the reason "engine not supported"

#### Scenario: Deprecated entry is not converted
- **GIVEN** a club-3090 llama.cpp entry with status deprecated
- **WHEN** the catalog is converted
- **THEN** no recipe is made for it, and the report lists it with its status as the reason

### Requirement: Converted recipes carry their origin
Every converted recipe SHALL have `source` set to the URL of the club-3090 file it was made from, `author = "club-3090 contributors"` and `license = "Apache-2.0"`. Its status SHALL follow the entry: production → `production`, production with caveats → `caveats` with the entry's caveats, experimental → `experimental`.

#### Scenario: Origin of a converted recipe
- **WHEN** the recipe converted from `llamacpp/qwen38-27b-single-iq4xs` is read
- **THEN** its `source` is the URL of that entry's compose file in the club-3090 repository, and its `license` is `Apache-2.0`

#### Scenario: Caveats are carried over
- **GIVEN** a club-3090 entry with status production with caveats and a status note
- **WHEN** it is converted
- **THEN** the recipe has `status = "caveats"` and the note as a caveat

### Requirement: Converted options and files
A converted recipe SHALL have `provider.factory = "llama_cpp"` and no pin, and SHALL take its weight files from the entry's Hugging Face repository and file names, its `[config]` from the entry's llama.cpp options that have a QueryMT counterpart, and `requires.gpus` from the entry's card count with `requires.vram_gb = 24`. Options that only concern serving (address, port, served name, parallel slots, output format) SHALL be left out.

#### Scenario: Options of a single-card entry
- **GIVEN** an entry run with `-c 262144 -ub 512 -fa on --cache-type-k q4_0 --cache-type-v q4_0 --spec-type draft-mtp --spec-draft-n-max 2 --port 8080`
- **WHEN** it is converted
- **THEN** the recipe sets `n_ctx = 262144`, `n_ubatch = 512`, `flash_attention = "enabled"`, both KV cache types to `q4_0` and `speculative = { type = "mtp", n_max = 2 }`, and has no option for the port

#### Scenario: Requirements of a dual-card entry
- **WHEN** a dual-card entry is converted
- **THEN** the recipe has `requires.gpus = 2` and `requires.vram_gb = 24`

#### Scenario: Provider type of a converted recipe
- **WHEN** a mainline llama.cpp entry is converted
- **THEN** the recipe has `provider.factory = "llama_cpp"` and no `provider.artifact`

### Requirement: Reasoning modes become a variant
When a club-3090 entry has both a thinking and an instruct sampler row, the converted recipe SHALL carry the entry's default row in `[config]` and the other as a variant: `instruct` (name "No thinking", with `enable_thinking = false`) or `thinking` (name "Thinking", with `enable_thinking = true`).

#### Scenario: Thinking by default
- **GIVEN** an entry whose default is the thinking row (temperature 1.0, top-p 0.95) with an instruct row (temperature 0.7, top-p 0.80, presence penalty 1.5)
- **WHEN** it is converted
- **THEN** `[config]` has temperature 1.0 and top-p 0.95, and variant `instruct` has temperature 0.7, top-p 0.80, presence penalty 1.5 and `enable_thinking = false`

### Requirement: Entries that cannot be converted faithfully
An entry that uses an llama.cpp option with no QueryMT counterpart and that changes how the model loads or generates SHALL NOT be converted, and the report SHALL list it with the option. An entry that relies on a patched chat template SHALL be converted with status `experimental` and a caveat saying QueryMT uses the model's own template.

#### Scenario: Option without a counterpart
- **GIVEN** an entry run with an option QueryMT's llama.cpp provider does not have
- **WHEN** the catalog is converted
- **THEN** no recipe is made for it, and the report lists the entry and that option

#### Scenario: Patched chat template
- **GIVEN** a production entry that mounts a patched chat template
- **WHEN** it is converted
- **THEN** the recipe has status `experimental` and a caveat about the chat template
