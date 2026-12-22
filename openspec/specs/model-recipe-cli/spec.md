# model-recipe-cli Specification

## Purpose

Defines how `qmt` uses model recipes: running a prompt or chat with a recipe, choosing the provider that runs it, trusting a pinned provider build, applying a matching recipe to an explicitly named model, and the `qmt recipes` commands that list, show, add, download, share, author and publish recipes.

## Requirements

### Requirement: Running with a recipe
`qmt --recipe <reference>` (short `-r`) SHALL run the prompt, or the interactive chat, with the referenced recipe: on a provider that runs it, with the recipe's model files and effective options. Besides the recipe references, `<reference>` SHALL accept the path of a local recipe file. `--recipe` together with `--model` or `-o model=…` SHALL be refused with an error naming both options.

#### Scenario: Prompt with a ready recipe
- **GIVEN** a saved recipe `qwen4-q4` whose files are cached
- **WHEN** the user runs `qmt -r qwen4-q4 "hello"`
- **THEN** the answer is generated with the recipe's model file and options, and nothing is asked

#### Scenario: Chat with a recipe
- **WHEN** the user runs `qmt -r qwen4-q4` on a terminal with no prompt
- **THEN** the interactive chat starts on the recipe's model

#### Scenario: Recipe together with a model
- **WHEN** the user runs `qmt -r qwen4-q4 --model other.gguf "hello"`
- **THEN** the command fails with an error naming `--recipe` and `--model`, and nothing runs

#### Scenario: llama.cpp provider not configured
- **GIVEN** no configured provider has a type with the base `llama_cpp`, and recipe `qwen4-q4` is for `llama_cpp` without a pin
- **WHEN** the user runs `qmt -r qwen4-q4 "hello"`
- **THEN** the command fails with an error saying no provider of type `llama_cpp` is set up and how to add one

### Requirement: Choosing the provider for a recipe
`qmt --recipe` SHALL run on the provider given with `--provider`, and SHALL fail with an error naming both types when that provider does not run the recipe. Without `--provider`: one provider that runs the recipe SHALL be used; several SHALL fail with an error listing them and naming `--provider`; none SHALL use the recipe's pinned artifact when it has one. A recipe the chosen provider's build does not support SHALL fail with an error naming the option.

#### Scenario: One provider runs the recipe
- **GIVEN** one configured provider, named `fubar`, whose plugin reports `llama_cpp`
- **WHEN** the user runs `qmt -r qwen4-q4 "hello"`
- **THEN** the run uses `fubar`

#### Scenario: Two providers run the recipe
- **GIVEN** providers `llama_cpp` and `fubar` both run recipe `qwen4-q4`
- **WHEN** the user runs `qmt -r qwen4-q4 "hello"`
- **THEN** the command fails with an error listing `llama_cpp` and `fubar` and naming `--provider`, and nothing runs

#### Scenario: Provider chosen with a flag
- **GIVEN** the same two providers
- **WHEN** the user runs `qmt -r qwen4-q4 -p fubar "hello"`
- **THEN** the run uses `fubar`

#### Scenario: Provider of another type chosen
- **GIVEN** a provider `mrs` whose plugin reports `mistralrs`
- **WHEN** the user runs `qmt -r qwen4-q4 -p mrs "hello"`
- **THEN** the command fails with an error naming `llama_cpp` and `mistralrs`

#### Scenario: Recipe the chosen build does not support
- **GIVEN** a recipe that sets an option the provider `fubar` does not accept
- **WHEN** the user runs `qmt -r <id> -p fubar "hello"`
- **THEN** the command fails with an error naming the option and `fubar`, and nothing is downloaded

### Requirement: Trusting a pinned artifact in qmt
Before `qmt --recipe` or `qmt recipes pull` fetches or loads a pinned artifact that is not trusted, and whose signature does not verify for QueryMT's trusted signer, it SHALL print the artifact, its digest and the signature result to stderr and ask. `--yes` SHALL NOT answer this question. `--trust-provider sha256:<digest>` SHALL answer yes for that digest only. Without a terminal and without that flag the command SHALL fail, naming `--trust-provider` and the digest.

#### Scenario: Pin confirmed at the terminal
- **GIVEN** a recipe that needs its pinned artifact, which is unsigned and not trusted
- **WHEN** the user runs `qmt -r <id> "hello"` on a terminal and answers yes to the question about the artifact
- **THEN** the artifact is recorded as trusted, fetched and loaded, and the run continues

#### Scenario: Yes flag does not trust a pin
- **GIVEN** the same recipe
- **WHEN** the user runs `qmt -r <id> -y "hello"` on a terminal
- **THEN** the question about the artifact is still asked

#### Scenario: Trust flag with the digest
- **GIVEN** the same recipe, whose pin has the digest `sha256:3f2a…`
- **WHEN** the user runs `echo hello | qmt -r <id> -y --trust-provider sha256:3f2a…`
- **THEN** the artifact is recorded as trusted and the run continues without a question

#### Scenario: Trust flag with another digest
- **WHEN** the user runs the same command with `--trust-provider` naming another digest
- **THEN** the command fails with an error naming the recipe's digest, and nothing is fetched

#### Scenario: Pin without a terminal
- **WHEN** the user runs `echo hello | qmt -r <id> -y` for that recipe
- **THEN** the command fails at once with an error naming `--trust-provider` and the digest

#### Scenario: Pin signed by the trusted signer
- **GIVEN** a recipe that needs its pinned artifact, whose signature verifies for QueryMT's trusted signer
- **WHEN** the user runs `qmt -r <id> "hello"`
- **THEN** no question about the artifact is asked, and the artifact is recorded as trusted

### Requirement: Choosing a variant
A variant SHALL be chosen with `--variant <id>`, or by writing a recipe id as `<id>@<variant>`. Naming two different variants, or a variant the recipe lacks, SHALL fail with an error; for a missing variant the error lists the recipe's variants.

#### Scenario: Variant by flag
- **WHEN** the user runs `qmt -r https://example.com/qwen38.toml --variant instruct "hello"`
- **THEN** the run uses the options of variant `instruct`

#### Scenario: Variant in the id
- **WHEN** the user runs `qmt -r qwen38-27b-iq4xs@instruct "hello"`
- **THEN** the run uses the options of variant `instruct`

#### Scenario: Variant the recipe lacks
- **WHEN** the user runs `qmt -r qwen38-27b-iq4xs --variant fast "hello"`
- **THEN** the command fails with an error naming `fast` and listing `instruct`

### Requirement: Explicit values win over the recipe
With `--recipe`, the values of `--temperature`, `--top-p`, `--top-k`, `--max-tokens`, `--reasoning-effort` and `-o <key>=<value>` SHALL replace the recipe's options of the same name, and recipe options SHALL replace the provider's configured options.

#### Scenario: Flag replaces a recipe option
- **GIVEN** a recipe that sets `temperature = 1.0` and `top_k = 20`
- **WHEN** the user runs `qmt -r qwen4-q4 --temperature 0.2 "hello"`
- **THEN** the run uses temperature 0.2 and top-k 20

#### Scenario: Option flag replaces a recipe option
- **GIVEN** a recipe that sets `n_ctx = 131072`
- **WHEN** the user runs `qmt -r qwen4-q4 -o n_ctx=32768 "hello"`
- **THEN** the run uses a context of 32,768 tokens

### Requirement: One question before saving or downloading
When `--recipe` names a recipe that is not saved and not in a catalog, or whose files are missing, `qmt` SHALL print the recipe's summary to stderr and ask once before saving it and downloading. The summary SHALL give the title, the origin, the model file and its repository, the download size when known, and the caveats. Answering no SHALL save and download nothing and exit with a non-zero status. `--yes` (short `-y`) SHALL answer yes.

#### Scenario: New recipe from a URL
- **GIVEN** a recipe URL whose recipe is not saved and whose files are not cached
- **WHEN** the user runs `qmt -r https://example.com/qwen4.toml "hello"` and answers yes
- **THEN** the recipe is saved, its files are downloaded, and the answer is generated

#### Scenario: User declines
- **WHEN** the user answers no to the question
- **THEN** nothing is saved or downloaded, and the command exits with a non-zero status

#### Scenario: Yes flag
- **WHEN** the user runs `qmt -r https://example.com/qwen4.toml -y "hello"`
- **THEN** the summary is printed, no question is asked, and the recipe is saved, downloaded and run

#### Scenario: Catalog recipe that is ready
- **GIVEN** a catalog recipe whose files are cached
- **WHEN** the user runs `qmt -r <id> "hello"`
- **THEN** nothing is asked and nothing is saved

### Requirement: No question without a terminal
When a question is needed and stdin or stderr is not a terminal, `qmt` SHALL NOT wait for an answer: without `--yes` it SHALL fail with an error that names `--yes` and `qmt recipes pull`.

#### Scenario: Piped prompt with a missing download
- **GIVEN** a recipe whose files are not cached
- **WHEN** the user runs `echo hello | qmt -r qwen4-q4`
- **THEN** the command fails at once with an error naming `--yes` and `qmt recipes pull`

#### Scenario: Piped prompt with a ready recipe
- **GIVEN** a saved recipe whose files are cached
- **WHEN** the user runs `echo hello | qmt -r qwen4-q4`
- **THEN** the answer is generated

### Requirement: Download progress in the terminal
While `qmt` downloads a recipe's files it SHALL show, on stderr, one progress line with bytes done, total bytes, speed and remaining time, totalled over all files. Without a terminal it SHALL print a line when the download starts and when it ends. Interrupting (Ctrl+C) SHALL stop the download and exit with a non-zero status.

#### Scenario: Progress on a terminal
- **WHEN** a recipe with two missing files is downloaded on a terminal
- **THEN** one progress line shows the bytes of both files together, with speed and remaining time

#### Scenario: Interrupted download
- **WHEN** the user presses Ctrl+C during the download
- **THEN** the download stops and the command exits with a non-zero status without running the model

### Requirement: Warnings before a run
Before running a recipe whose fit is `no`, `qmt` SHALL print the fit's reason to stderr as a warning and continue. Before running a recipe with caveats that was not just summarised, it SHALL print the number of caveats and how to read them (`qmt recipes show <id>`).

#### Scenario: Recipe that does not fit
- **GIVEN** a ready recipe that requires a 24 GB GPU on a machine with a 16 GB GPU
- **WHEN** the user runs `qmt -r <id> "hello"`
- **THEN** a warning with the reason is printed to stderr and the run continues

### Requirement: A matching recipe is applied to an explicit model
When `qmt` runs on a provider whose type has the base `llama_cpp`, with a model given as a Hugging Face file reference that a ready recipe covers under that provider, it SHALL apply the file's default recipe and print one line to stderr naming the recipe and `--no-recipe`. Explicit flags and `-o` values SHALL still win. With `--no-recipe`, or for a model given as a local path, no recipe SHALL be applied.

#### Scenario: Explicit model with a covering recipe
- **GIVEN** a ready recipe `qwen4-q4` covers `hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf`
- **WHEN** the user runs `qmt -p llama_cpp --model hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf "hello"`
- **THEN** the run uses the recipe's options, and stderr has a line naming `qwen4-q4` and `--no-recipe`

#### Scenario: Recipe turned off
- **WHEN** the same command is run with `--no-recipe`
- **THEN** the run uses the provider's configuration and the explicit flags only, and no recipe line is printed

#### Scenario: Local file path
- **WHEN** the user runs `qmt -p llama_cpp --model /models/qwen.gguf "hello"`
- **THEN** no recipe is applied

### Requirement: Listing recipes
`qmt recipes list` (also plain `qmt recipes`) SHALL print a table with a header and one line per saved or catalog recipe, with its id, title, size and state (`ready` or `not downloaded`). Recipes whose fit is `no` SHALL be left out unless `--all` is given. Stale catalogs SHALL be refreshed first, waiting at most 5 seconds for each; on a failed fetch the local copy is listed and a note is printed to stderr. `--json` SHALL print every fact, the model file included, as a JSON array.

#### Scenario: Default list
- **GIVEN** three recipes, one of which does not fit this machine
- **WHEN** the user runs `qmt recipes`
- **THEN** a header and two recipes are listed, and a note below the table says one more is hidden and names `--all`

#### Scenario: List everything
- **WHEN** the user runs `qmt recipes list --all`
- **THEN** all three recipes are listed, a `FIT` column is shown, and the third says `does not fit`

#### Scenario: Catalog host unreachable
- **GIVEN** a stale catalog whose host is unreachable
- **WHEN** the user runs `qmt recipes list`
- **THEN** the recipes of the local copy are listed and a note on stderr names the catalog

#### Scenario: Invalid saved file
- **GIVEN** a file in the saved recipes folder that is not a valid recipe
- **WHEN** the user runs `qmt recipes list`
- **THEN** the valid recipes are listed and a warning on stderr names the file and the cause

### Requirement: The list leaves out what does not tell recipes apart
A column that would say the same on every line SHALL be left out of the list: the provider type (`TYPE`) when every recipe is for the same type, the origin (`FROM`) when every recipe comes from the same place, and the fit (`FIT`) unless a recipe is known not to fit. Below the table, after a blank line, a note SHALL name how many recipes are hidden and `--all` (when any is), and a hint SHALL say how to run a recipe.

#### Scenario: A column that is the same everywhere is left out
- **GIVEN** three saved recipes for `llama_cpp`
- **WHEN** the user runs `qmt recipes`
- **THEN** the table has no `TYPE` and no `FROM` column

#### Scenario: Recipes from two places
- **GIVEN** a saved recipe and a catalog recipe
- **WHEN** the user runs `qmt recipes`
- **THEN** a `FROM` column names `saved` and the catalog

### Requirement: The list fits the terminal
On a terminal the list SHALL shorten each title, with `…`, so that no line is wider than the terminal, and SHALL dim the header unless `NO_COLOR` is set. When output is piped nothing SHALL be shortened or dimmed.

#### Scenario: A long title on a narrow terminal
- **GIVEN** a recipe whose title is wider than the terminal leaves room for
- **WHEN** the user runs `qmt recipes` on that terminal
- **THEN** the title is cut with `…`, the state stays whole and no line is wider than the terminal

#### Scenario: Piped output
- **WHEN** the user runs `qmt recipes | cat`
- **THEN** every title is whole and the output holds no escape sequences

### Requirement: Showing a recipe
`qmt recipes show <reference>` SHALL print the recipe without saving or downloading: title, id, status, origin and source, model files with their repository, size, state, requirements with the fit and its reason, the options it sets, each variant with the options it changes, caveats and measured results. `--json` SHALL print the same as one JSON object.

#### Scenario: Show a recipe from a link
- **WHEN** the user runs `qmt recipes show qmt://recipe/<payload>`
- **THEN** the recipe's details are printed, and nothing is saved or downloaded

#### Scenario: Show an invalid recipe
- **WHEN** the referenced document sets `config.system`
- **THEN** the command fails with an error naming `config.system`

### Requirement: Provider facts in list and show
`qmt recipes list` SHALL show each recipe's provider type whenever the listed recipes are not all for the same type, and `--json` SHALL always carry it as `provider_type`. `qmt recipes show` SHALL print the provider type, the pin and whether it is trusted, and for each provider that runs the recipe its name and whether its build supports the recipe, with the reason when not. The summary printed before a question SHALL name the provider type and the provider the recipe will run on.

#### Scenario: List shows the provider type
- **GIVEN** a recipe for `llama_cpp` and a recipe for `llama_cpp+club3090`
- **WHEN** the user runs `qmt recipes list`
- **THEN** a `TYPE` column shows each recipe's provider type

#### Scenario: Show names the providers that run it
- **GIVEN** providers `llama_cpp` and `fubar` both run recipe `qwen4-q4`, and `fubar` does not accept one of its options
- **WHEN** the user runs `qmt recipes show qwen4-q4`
- **THEN** the output lists `llama_cpp` as supported and `fubar` as not supported, naming the option

#### Scenario: Show a pinned recipe
- **WHEN** the user runs `qmt recipes show <id>` for a recipe with a pin that is not trusted
- **THEN** the output gives the artifact, its digest, the signer the recipe names, and that the artifact is not trusted

### Requirement: Adding, downloading and removing recipes
- `qmt recipes add <reference>` SHALL print the summary, ask once, and save the recipe; `--replace` allows replacing a different saved recipe with the same id.
- `qmt recipes pull <reference>` SHALL save the recipe when it is not saved and download its missing files, asking once.
- `qmt recipes remove <id>` SHALL delete a saved recipe and keep its downloaded files.

`--yes` SHALL answer yes. After `add` and `pull`, the command SHALL print how to run the recipe (`qmt -r <id>`).

#### Scenario: Add from a URL
- **WHEN** the user runs `qmt recipes add https://example.com/qwen4.toml` and answers yes
- **THEN** the recipe is saved, and the output names its id and `qmt -r qwen4-q4`

#### Scenario: Add over a different saved recipe
- **GIVEN** a different recipe is saved under the id `qwen4-q4`
- **WHEN** the user runs `qmt recipes add https://example.com/qwen4.toml` without `--replace`
- **THEN** the command fails with an error naming `qwen4-q4` and `--replace`

#### Scenario: Pull a catalog recipe
- **GIVEN** a catalog recipe whose files are not cached
- **WHEN** the user runs `qmt recipes pull <id> -y`
- **THEN** its files are downloaded with a progress line, and the output names `qmt -r <id>`

#### Scenario: Remove a catalog recipe
- **WHEN** the user runs `qmt recipes remove <id>` for an id only a catalog has
- **THEN** the command fails with an error saying the recipe is not saved

### Requirement: Sharing a recipe
`qmt recipes export <id>` SHALL print the recipe's TOML document to stdout, and with `--link` its `qmt://recipe/` link instead. The output SHALL contain nothing else, so it can be redirected or piped.

#### Scenario: Export as a file
- **WHEN** the user runs `qmt recipes export qwen4-q4 > qwen4.toml`
- **THEN** `qwen4.toml` is a valid recipe equal to the saved document

#### Scenario: Export as a link
- **WHEN** the user runs `qmt recipes export qwen4-q4 --link`
- **THEN** stdout is one `qmt://recipe/…` line that resolves to the same recipe

### Requirement: Writing a recipe from a working command
`qmt recipes init <model>` SHALL print a recipe document for the model file `<model>` (a Hugging Face file reference), with the options given as `-o <key>=<value>`, `--temperature`, `--top-p`, `--top-k` and `--max-tokens`, and with `--id` and `--title` when given (else derived from the file name). An option recipes cannot set, or a model that is not a Hugging Face file reference, SHALL fail with an error naming it. The printed document SHALL be a valid recipe.

#### Scenario: Recipe from options
- **WHEN** the user runs `qmt recipes init hf:unsloth/Qwen4-35B-A3B-GGUF:Qwen4-35B-A3B-UD-Q4_K_XL.gguf -o flash_attention=enabled -o kv_cache_type_k=q8_0 --temperature 1.0`
- **THEN** stdout is a valid recipe with that model file and those three options

#### Scenario: Option recipes cannot set
- **WHEN** the user runs `qmt recipes init hf:owner/repo:m.gguf -o n_threads=8`
- **THEN** the command fails with an error naming `n_threads`

#### Scenario: Local model path
- **WHEN** the user runs `qmt recipes init /models/m.gguf`
- **THEN** the command fails with an error asking for `hf:<owner>/<repo>:<path>`

### Requirement: Provider type of a new recipe
`qmt recipes init` SHALL accept `--type <provider type>` (default `llama_cpp`) and write it as `provider.factory`. For a type that names a build, options outside the allowed lists SHALL be accepted; an option no recipe may set SHALL still fail with an error naming it.

#### Scenario: Default provider type
- **WHEN** the user runs `qmt recipes init hf:owner/repo:m.gguf`
- **THEN** the printed recipe has `provider.factory = "llama_cpp"`

#### Scenario: Recipe for a patched build
- **WHEN** the user runs `qmt recipes init hf:owner/repo:m.gguf --type llama_cpp+club3090 -o dspark_window=4`
- **THEN** stdout is a valid recipe with `provider.factory = "llama_cpp+club3090"` and the option `dspark_window = 4`

### Requirement: Building and checking a catalog
`qmt recipes pack <folder>` SHALL build a catalog from the folder and print it to stdout, or write it to the file given with `-o`. `--name <name>` sets the catalog's name (default: the folder's name). With `--check` and `-o`, it SHALL write nothing and exit with a non-zero status when the file differs from what would be built.

#### Scenario: Pack a folder
- **WHEN** the user runs `qmt recipes pack recipes/ -o catalog.json`
- **THEN** `catalog.json` is a catalog with every recipe of the folder

#### Scenario: Catalog out of date
- **GIVEN** a recipe file was changed after `catalog.json` was built
- **WHEN** the user runs `qmt recipes pack recipes/ -o catalog.json --check`
- **THEN** the command exits with a non-zero status, says the catalog is out of date, and leaves the file unchanged

### Requirement: Managing catalog sources
- `qmt recipes sources` SHALL list the catalogs in use with name, URL, number of recipes and the time of the last fetch.
- `qmt recipes sources add <name> <url>` SHALL add a source, after fetching it to check that it is a usable catalog.
- `qmt recipes sources remove <name>` SHALL remove one.
- `qmt recipes update` SHALL fetch every catalog now and print, for each, the number of recipes or the failure; it exits with a non-zero status when a fetch failed.

#### Scenario: Add a catalog
- **WHEN** the user runs `qmt recipes sources add club https://example.com/catalog.json` and the URL returns a usable catalog
- **THEN** the source is saved, and `qmt recipes sources` lists `club` with its recipe count

#### Scenario: Add a URL that is not a catalog
- **WHEN** the URL returns a document that is not a catalog
- **THEN** the command fails with the cause and no source is saved

#### Scenario: Update with one failing catalog
- **GIVEN** two catalogs, one of whose hosts is unreachable
- **WHEN** the user runs `qmt recipes update`
- **THEN** the output gives the recipe count of the first and the failure of the second, and the command exits with a non-zero status
