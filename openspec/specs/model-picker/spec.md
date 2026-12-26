# model-picker Specification

## Purpose

Lets the user find and choose a model with the keyboard alone, wherever the model picker appears: the Start and session composers, the delegate dialog and setup.

## Requirements

### Requirement: Highlighted model row
The model picker SHALL highlight one selectable model row at a time, shown apart from the hover and the current-model marks. When the picker opens, the highlight SHALL be on the current model if it is listed, else on the first model. When the search text changes, the highlight SHALL move to the first model of the new results. Group headings and "more" lines SHALL never be highlighted.

#### Scenario: Picker opens on the current model
- **GIVEN** the session uses `claude-sonnet-4-5`
- **WHEN** the user opens the model picker
- **THEN** the `claude-sonnet-4-5` row is highlighted and scrolled into view

#### Scenario: Search moves the highlight to the best match
- **WHEN** the user types a search
- **THEN** the first model of the results is highlighted

### Requirement: Arrow keys move the highlight
While the picker's search field has focus, Down and Up SHALL move the highlight to the next and previous model, skipping group headings, and wrapping from the last model to the first and back. The highlighted row SHALL be scrolled into view. The arrow keys SHALL NOT move the text cursor of the search field.

#### Scenario: Down across a provider group
- **GIVEN** the highlight is on the last model of the "Anthropic" group
- **WHEN** the user presses Down
- **THEN** the first model of the next group is highlighted

#### Scenario: Wrap around
- **GIVEN** the highlight is on the last listed model
- **WHEN** the user presses Down
- **THEN** the first listed model is highlighted

#### Scenario: Highlight below the visible area
- **WHEN** the user presses Down until the highlight is on a row below the visible part of the list
- **THEN** the list scrolls so that row is visible

#### Scenario: Only listed models are reachable
- **GIVEN** a provider has more models than the list shows without a search
- **WHEN** the user moves the highlight through that group
- **THEN** only the listed rows are highlighted

### Requirement: Enter picks the highlighted model
Enter in the picker's search field SHALL choose the highlighted model exactly as clicking its row does. With no models listed, Enter SHALL do nothing.

#### Scenario: Choose with Enter
- **GIVEN** the user typed `sonnet` and pressed Down once
- **WHEN** the user presses Enter
- **THEN** the second result becomes the chosen model and the picker closes

#### Scenario: Nothing matches
- **GIVEN** the search matches no model
- **WHEN** the user presses Enter
- **THEN** nothing is chosen and the picker stays open

### Requirement: What a pick changes
Picking a model, by click or Enter, SHALL change the route of the delegate being edited while the delegate dialog is editing one. Otherwise it SHALL change the open session's model on the session page, and the model for new sessions on the Start page and in setup.

#### Scenario: Enter in the delegate dialog
- **GIVEN** the delegate dialog is editing delegate `coder` in an open session
- **WHEN** the user highlights a model and presses Enter
- **THEN** `coder` is routed to that model and the session's own model does not change

#### Scenario: Enter on the Start page
- **WHEN** the user picks a model with Enter on the Start page
- **THEN** it becomes the model for new sessions

### Requirement: Delegates of the next session
While the next session runs on the agent's own machine and its profile has delegates, Options on the Start page SHALL say under the profile what they run on and SHALL let the user choose a model and an effort for each with the model picker. Without delegates, on another machine, and with an agent that cannot say who the delegates are, Options SHALL show nothing about them. The choices SHALL belong to the profile they were made for, SHALL be kept until a session starts and SHALL not be saved. They SHALL be set before the first message is sent. When the agent refuses one, nothing SHALL be sent, the text and files SHALL stay, and the app SHALL say why and offer to choose another model or to use the profile's default; neither SHALL send the message.

#### Scenario: Two profiles with the same delegate
- **GIVEN** the user chose a model for `coder` of one profile
- **WHEN** the user chooses another profile that has a `coder`, and then the first one again
- **THEN** the other profile's `coder` uses its default, and the first one's has the chosen model again

#### Scenario: The model of a delegate is refused
- **WHEN** the user starts a session and the agent refuses the model chosen for `coder`
- **THEN** no message is sent, and the Start page shows the reason, the text and the files
- **AND** after "Use profile default" and Start the message is sent once, in the session created before

### Requirement: Searching models
The model search SHALL match against each model's name, id, provider and serving node together, following the app's search rules (picker-search), over all sources. While searching, the "Recent" group SHALL be hidden and every match SHALL be listed, in two groups: "Ready to use" (what can be used now, wherever it is) and "To download". Each group SHALL be ordered by match quality alone, and the group with the best match SHALL come first, "Ready to use" when both have it. Recipes listed apart SHALL follow both.

#### Scenario: Words across fields
- **WHEN** the user searches `anthropic sonnet`
- **THEN** Anthropic's Sonnet models are listed

#### Scenario: Version written differently
- **WHEN** the user searches `sonnet 4.5` and a model's id is `claude-sonnet-4-5`
- **THEN** that model is listed

#### Scenario: Best match first
- **WHEN** the user searches `gpt5`
- **THEN** models whose name or id is `gpt-5…` are listed before models that only match loosely

### Requirement: Models are listed by source
Without a search, the model picker SHALL list the models after "Recent" by source, in this order: each provider the agent runs itself, "This machine" (cached files and the recipes whose files are on the agent's disk), each other machine by name with everything it serves, and "Download" (the recipes of this machine that are not on its disk). Recipes SHALL be ordered by title, a recipe that is downloading first and recipes the provider does not support last, and SHALL come before cached files. There SHALL be one row per recipe and provider (not per variant; see "Options of a recipe"). A source without models SHALL NOT be listed. A long source SHALL be cut and continued by a "more" line.

#### Scenario: Ready and downloadable recipes
- **GIVEN** the agent lists a ready recipe "Qwen4 35B · 24 GB" and a not-downloaded recipe "Gemma 4 31B · 24 GB" that fits
- **WHEN** the user opens the model picker
- **THEN** "Qwen4 35B · 24 GB" is listed under "This machine" and "Gemma 4 31B · 24 GB" under "Download"

#### Scenario: Another machine serves several providers
- **GIVEN** the mesh node `workstation` serves models of the providers `anthropic` and `codex`
- **WHEN** the user opens the model picker
- **THEN** one group headed `workstation` lists them, each row naming its provider

#### Scenario: Agent without recipes
- **GIVEN** an agent that lists no recipes
- **WHEN** the user opens the model picker
- **THEN** there is no "Download" group

### Requirement: Column of sources in the main window
In the main window's picker a column at the left SHALL list "Recent" and every source, each with the number of its models, and the list SHALL show the one chosen there: "Recent" when the picker opens. A source SHALL list all its models, the recent and the current one too, and the highlight SHALL start on the current model when the source has it. A provider with an account SHALL show how much of its busiest limit is used, or that a limit is reached; "Download" SHALL show the progress of a running download; a provider whose models could not be listed SHALL keep its line. Tab and Shift+Tab in the search field SHALL choose the next and previous line of the column. Setup, the delegate dialog and the quick panel SHALL have no column and list every source in one list. In the quick panel's model sheet Tab and Shift+Tab in the search field SHALL move the highlight to the first model of the next and previous source, around the ends of the list.

#### Scenario: Choose a source
- **GIVEN** the current model is `gpt-5-mini` of the provider `openai`
- **WHEN** the user opens the picker and chooses `openai` in the column
- **THEN** the list shows the models of `openai` alone, with the highlight on `gpt-5-mini`

#### Scenario: Next source with the keyboard
- **GIVEN** the list shows "Recent"
- **WHEN** the user presses Tab in the search field
- **THEN** the list shows the first provider's models, and typing still searches

#### Scenario: Next source in the quick panel
- **GIVEN** the quick panel's model sheet is open with the highlight in "Recent"
- **WHEN** the user presses Tab
- **THEN** the highlight is on the first model of the first provider, and the agent mode is unchanged

### Requirement: The column filters a search
While searching, the list SHALL show the matches of all sources whichever source was chosen before; the first line of the column SHALL read "All matches", and every line SHALL count its matches. Choosing a source SHALL narrow the list to its matches, choosing it again or "All matches" SHALL show all, and a source without a match SHALL NOT be chosen. Clearing the search SHALL show the source chosen before it.

#### Scenario: Narrow a search
- **GIVEN** the list shows `google` and the user searches `gpt`, which only models of `openai` match
- **WHEN** the user chooses `openai` in the column and then clears the search
- **THEN** the matches of `openai` were shown, and the list shows `google` again

### Requirement: Few recent models
When the main window's picker shows "Recent" with fewer than five models, models that can be used now SHALL follow under "Also ready to use": the first of each source, then the second of each, up to eight rows in all. Models that must be downloaded SHALL NOT be among them.

#### Scenario: First use
- **GIVEN** no model was picked yet
- **WHEN** the user opens the picker in the main window
- **THEN** the current model is followed by models of the other sources under "Also ready to use"

### Requirement: Recipes that cannot be used here are listed apart
A recipe of this machine that is not on its disk and whose fit is `no` SHALL be listed apart, last under "Download"; a recipe of another machine that is not on that machine's disk SHALL be listed apart, last under that machine. A row that says how many there are SHALL show and hide them, by click or Enter; they SHALL be hidden at first, except while searching those of this machine. A recipe whose download runs, failed or did not start for lack of space SHALL NOT be listed apart.

#### Scenario: Recipe that does not fit and is not downloaded
- **GIVEN** a not-downloaded recipe that needs two 24 GB GPUs on a machine with one
- **WHEN** the user opens the model picker
- **THEN** the last row reads "1 recipe does not fit this machine", and Enter on it lists the recipe with its fit reason

#### Scenario: Ready recipe that does not fit
- **GIVEN** a recipe whose files are on disk and whose fit is `no`
- **WHEN** the user opens the model picker
- **THEN** it is listed under "This machine" with its fit reason

### Requirement: Recipe rows
A recipe row SHALL show the recipe's title, one line in words (where its files are, whether it fits with the reason when it does not, or the cause of a problem, and the status `experimental`), and its state: nothing extra when ready, a button with the download size when not downloaded ("14.4 GB", or "Download" when the size is unknown; while another recipe downloads the size alone), and a progress bar with the percentage while downloading. It SHALL show a mark for the status `caveats`. A row that stands for a variant SHALL name it on its options button; its accessible name SHALL be the title followed by the variant's name.

#### Scenario: Row of a recipe that is not downloaded
- **GIVEN** an experimental recipe of 15,408,000,000 bytes that is not downloaded
- **WHEN** its row is shown
- **THEN** the row shows the title, "Fits this machine · experimental" and a download button that reads "14.4 GB"

#### Scenario: Row of a production recipe that is ready
- **WHEN** the row of a ready recipe with status `production` is shown
- **THEN** it shows the title and "On disk", with no size and no mark

#### Scenario: Row of a variant
- **GIVEN** a session whose model is variant "No thinking" of "Qwen3.8 27B · 24 GB"
- **WHEN** the user opens the model picker
- **THEN** the current model's row reads "Qwen3.8 27B · 24 GB" with "No thinking" on its options button

### Requirement: Options of a recipe
The row of a recipe with variants SHALL show a button with the name of the option the row stands for: "Default" for the recipe as written, else the variant's name. The button SHALL open a menu that lists every option with a sentence on what it changes and a mark on the current one. The sentence SHALL come from the settings the option changes, never from its name; for settings the app does not know the menu SHALL show the name alone, with the settings in a tooltip, and for a recipe of another machine it SHALL say that the machine does not tell. An option the provider does not support SHALL say so with the reason, and choosing it SHALL do nothing. A recipe without variants, and one of which no option can be used, SHALL have no button. This SHALL be the same in the main window, in setup, in the delegate dialog and in the quick panel.

Choosing an option SHALL use the model with it when the files are on disk; the main window's picker and the quick panel's sheet SHALL then stay open when it is another option of the model in use. Otherwise it SHALL only make the row stand for that option, and SHALL NOT start, stop or repeat a download: the options of a recipe use the same files. When the recipe downloads, the option its row stands for SHALL be the one chosen at the end. What a row was made to stand for SHALL be forgotten when the picker closes. A recipe SHALL be listed once per provider and node, also in "Recent" and in search. The row, and Enter on it, SHALL stand for the option the user made it stand for, else for the one in use, else for the recipe as written, else (when the provider does not support that) for the first variant it does.

With the caret at the end of the search text, Right SHALL open the menu of the highlighted row; there Up and Down SHALL move through the options, Enter SHALL choose one, and Escape and Left SHALL close the menu alone. Tab, and a row that leaves the list, SHALL close it too. The keyboard SHALL stay in the search field.

#### Scenario: Choose an option on a row
- **GIVEN** a ready recipe with variant "No thinking"
- **WHEN** the user opens the menu on the recipe's row and chooses "No thinking"
- **THEN** that variant becomes the chosen model and the picker closes

#### Scenario: Another option of the model in use
- **GIVEN** a session on a recipe as written
- **WHEN** the user chooses "No thinking" in the menu on its row
- **THEN** the session's model is that variant, and the picker stays open and shows the effort as inactive

#### Scenario: What an option changes
- **GIVEN** a variant that sets `enable_thinking = false` and `temperature = 0.7`
- **WHEN** the menu is open
- **THEN** its sentence reads "Answers at once, without thinking first. Own sampling."

#### Scenario: Option of a recipe that is not on the disk
- **GIVEN** a recipe that is not downloaded, with variant "No thinking"
- **WHEN** the user chooses "No thinking" in the menu, and then the row's download button
- **THEN** the choice only changes the row, the button starts the download, and "No thinking" is chosen when it completes

#### Scenario: Another option while it downloads
- **GIVEN** the user started the download of a recipe and it runs
- **WHEN** the user chooses another of its options
- **THEN** the download goes on, no other starts, and the option chosen last is used when it completes

#### Scenario: Unsupported option
- **GIVEN** a variant the provider does not support
- **WHEN** the user chooses it in the menu
- **THEN** nothing is picked, and its line gives the reason

#### Scenario: Options with the keyboard
- **GIVEN** the highlight is on a recipe with variants and the caret is at the end of the search text
- **WHEN** the user presses Right, Down and Enter
- **THEN** the menu opened, and the second option is chosen

### Requirement: Effort of a recipe that does not think
When the settings of the chosen recipe or variant turn thinking off (`enable_thinking = false`, a variant's settings over the recipe's), every control of the reasoning effort for it SHALL be inactive and SHALL say why; the effort chosen before SHALL be kept, and SHALL apply again with a model that thinks. The app SHALL read the settings from the recipe's document, once, and SHALL NOT conclude it from a name. While it does not know them (the document is not read yet, a recipe of another machine, any other model) the controls SHALL stay active.

#### Scenario: Variant without thinking
- **GIVEN** a session with effort "High" on a recipe whose variant "No thinking" sets `enable_thinking = false`
- **WHEN** the user chooses that variant
- **THEN** the effort is inactive and says that "No thinking" does not think, and after choosing the recipe as written it is active at "High" again

#### Scenario: Recipe of another machine
- **WHEN** the user chooses a variant named "No thinking" of a recipe on another machine
- **THEN** the effort stays active

### Requirement: Recipe rows name their provider
When a recipe is listed under more than one provider, each of its rows SHALL show the provider's name, and picking a row SHALL choose the recipe on that provider. A recipe listed under one provider SHALL show no provider name.

#### Scenario: Recipe listed under two providers
- **GIVEN** the agent lists "Qwen4 35B · 24 GB" under the providers `llama_cpp` and `fubar`
- **WHEN** the user opens the model picker and picks the row that shows `fubar`
- **THEN** there are two rows for it, one showing `llama_cpp` and one `fubar`, and the chosen model is the recipe on `fubar`

#### Scenario: Recipe listed under one provider
- **GIVEN** the agent lists a recipe under one provider
- **WHEN** its row is shown
- **THEN** the row shows no provider name

### Requirement: Recipes a build does not support
A recipe row whose provider's build does not support the recipe SHALL be listed after the other recipes of its source, SHALL say "Not supported" with the agent's reason, and SHALL have no action: Enter and a click do nothing, and the named action reads the reason.

#### Scenario: Row of an unsupported recipe
- **GIVEN** the agent lists a ready recipe as unsupported under `fubar`, with a reason naming the option `dspark_window`
- **WHEN** the user opens the model picker
- **THEN** its row is listed after the supported ready recipes and reads "Not supported" with that reason

#### Scenario: Enter on an unsupported recipe
- **GIVEN** the highlight is on that row
- **WHEN** the user presses Enter
- **THEN** nothing is picked or downloaded, and the picker stays open

### Requirement: Pinned recipes ask before a provider is loaded
A recipe row on a host-added provider whose artifact is not trusted SHALL show a mark that says so. Enter on it SHALL ask the agent to trust the artifact. When the agent trusts it without confirmation, the row's action SHALL follow. Otherwise the picker SHALL show, in place of the list, the artifact, its digest, the signer and the signature result, with "Trust and continue" and "Cancel"; nothing SHALL be fetched before the user confirms.

#### Scenario: Row of an untrusted pinned recipe
- **GIVEN** the agent lists a recipe under a host-added provider whose artifact is not trusted
- **WHEN** its row is shown
- **THEN** the row shows the mark

#### Scenario: Pin trusted without a question
- **GIVEN** the highlight is on that row, and the agent trusts the artifact without confirmation
- **WHEN** the user presses Enter
- **THEN** no confirmation is shown and the recipe's download starts

#### Scenario: Pin needs confirmation
- **GIVEN** the highlight is on that row, and the agent answers that confirmation is required for an artifact whose signature did not verify
- **WHEN** the user presses Enter
- **THEN** the picker shows the artifact, its digest and that no signature verified, with "Trust and continue" and "Cancel", and nothing is downloaded

#### Scenario: Pin confirmation declined
- **GIVEN** the confirmation is shown
- **WHEN** the user chooses "Cancel" or presses Escape
- **THEN** the list is shown again with the highlight on that recipe, and nothing is trusted or downloaded

#### Scenario: Pin confirmation accepted
- **GIVEN** the confirmation is shown
- **WHEN** the user chooses "Trust and continue"
- **THEN** the agent is asked to trust the artifact with confirmation, and the recipe's download starts

### Requirement: Enter on a recipe row
Enter on a highlighted recipe row SHALL do what the row's state allows: pick the recipe when it is ready, start its download when it is not downloaded, and nothing while it downloads. A click on the row SHALL pick a recipe that is ready and otherwise only highlight the row; a click starts a download with the row's download button alone. On a peer's recipe that is not ready it SHALL do nothing. Starting a download SHALL keep the picker open with the highlight on the row. The picker SHALL name that action for the highlighted recipe row: "Use this model", "Download 14.4 GB" or "Downloading 43%".

#### Scenario: Pick a ready recipe
- **GIVEN** the highlight is on a ready recipe
- **WHEN** the user presses Enter
- **THEN** the recipe becomes the chosen model and the picker closes

#### Scenario: Start a download
- **GIVEN** the highlight is on a recipe that is not downloaded
- **WHEN** the user presses Enter
- **THEN** the download starts, the row shows a progress bar, and the picker stays open

#### Scenario: Enter while downloading
- **GIVEN** the highlight is on a recipe that is downloading
- **WHEN** the user presses Enter
- **THEN** nothing changes

### Requirement: A downloaded recipe becomes the model that was asked for
When a download started from the picker completes, the recipe SHALL become the model of what the picker was choosing for (the session, new sessions in the mode, or the delegate), as if picked then. When its row is highlighted in the main window's picker, the list SHALL show it in its new source, with the highlight on it. It SHALL NOT when the user cancelled the download, or chose another model for that target in the meantime. The download SHALL continue when the picker is closed.

#### Scenario: Download completes with the picker open
- **GIVEN** the user started a recipe's download from a session's picker
- **WHEN** the download completes
- **THEN** the session's model is that recipe

#### Scenario: Picker closed during the download
- **GIVEN** the user started a download from the Start page's picker and closed the picker
- **WHEN** the download completes
- **THEN** the recipe is the model for new sessions

#### Scenario: Another model chosen meanwhile
- **GIVEN** the user started a download from a session's picker and then picked another model for that session
- **WHEN** the download completes
- **THEN** the session keeps the model the user picked, and the recipe's row shows it is ready

### Requirement: Cancelling a download from the picker
A downloading recipe row SHALL have a "Cancel" button, and Cmd/Ctrl+Backspace SHALL cancel the download of the highlighted row. After a cancel the row SHALL show the recipe as not downloaded, and the recipe SHALL NOT be chosen.

#### Scenario: Cancel with the keyboard
- **GIVEN** the highlight is on a downloading recipe
- **WHEN** the user presses Cmd/Ctrl+Backspace
- **THEN** the download stops and the row shows the download size again

#### Scenario: Cancel with the button
- **WHEN** the user clicks "Cancel" on a downloading row
- **THEN** the download stops and no model is chosen

### Requirement: Download problems are shown on the row
When a download cannot start or fails, the recipe's row SHALL say why, in words: "Download failed" with the cause, "No disk space" with "Needs 15 GB free; 4 GB available". While one recipe downloads, the action of other not-downloaded recipes SHALL be unavailable, with the reason naming the recipe that is downloading. Enter on a failed row SHALL start the download again.

#### Scenario: Download fails
- **WHEN** a download fails because a file no longer exists
- **THEN** the row shows "Download failed" and the cause, and Enter on it starts the download again

#### Scenario: Not enough disk space
- **WHEN** the agent refuses a download for lack of disk space
- **THEN** the row shows how much is needed and how much is free, and no download starts

#### Scenario: Second recipe while one downloads
- **GIVEN** "Qwen4 35B · 24 GB" is downloading
- **WHEN** the highlight is on another recipe that is not downloaded
- **THEN** its action reads that "Qwen4 35B · 24 GB" is downloading, and Enter does nothing

### Requirement: Download result when the picker is closed
When a download started from the picker completes or fails while the picker is closed, the app SHALL show a notification naming the recipe: that it is ready and now in use (or ready, when it was not chosen), or that the download failed with the cause.

#### Scenario: Completed in the background
- **GIVEN** the user closed the picker during a download
- **WHEN** the download completes and the recipe becomes the session's model
- **THEN** a notification says the recipe is ready and in use

#### Scenario: Failed in the background
- **GIVEN** the user closed the picker during a download
- **WHEN** the download fails
- **THEN** a notification names the recipe and the cause

### Requirement: Recipes in search
The model search SHALL match a recipe by its title, id, model file name and repository, and SHALL list each matching recipe once, standing for the matching variant when the search names one. While searching, recipes whose fit is `no` SHALL be listed too, with the fit reason.

#### Scenario: Search by model file
- **WHEN** the user searches `UD-IQ4_XS`
- **THEN** recipes whose model file name contains it are listed

#### Scenario: Variant found by search
- **WHEN** the user searches `qwen3.8 no thinking`
- **THEN** the Qwen3.8 recipe is listed with "No thinking" on its options button, and Enter picks that variant

#### Scenario: Recipe that does not fit found by search
- **GIVEN** a not-downloaded recipe that needs two 24 GB GPUs on a machine with one
- **WHEN** the user searches its title
- **THEN** it is listed with its fit reason

### Requirement: A pasted recipe reference shows a preview
When the search text is an `https://` URL or a `qmt://recipe/` link, the list SHALL be replaced by a preview of that recipe: title, where it comes from, model file and repository, download size, status, fit with its reason, and caveats. While it is being read the picker SHALL say so; when it cannot be read or is invalid the picker SHALL show the cause. Nothing SHALL be saved or downloaded by showing the preview.

#### Scenario: Paste a recipe URL
- **WHEN** the user pastes `https://example.com/qwen4.toml` into the search field
- **THEN** the picker shows "Reading recipe…" and then the recipe's preview with "From example.com"

#### Scenario: Paste a recipe link
- **WHEN** the user pastes a `qmt://recipe/…` link
- **THEN** the picker shows the recipe's preview with its origin given as a link

#### Scenario: URL is not a recipe
- **WHEN** the pasted URL returns a web page
- **THEN** the picker shows that the content is not a recipe, and Enter does nothing

#### Scenario: Recipe sets a forbidden option
- **WHEN** the pasted recipe sets `config.system`
- **THEN** the picker shows an error naming `config.system`, and Enter does nothing

### Requirement: Enter on a preview adds the recipe and uses it
Enter on a valid preview SHALL save the recipe and then act as Enter on its row: pick it when its files are on disk, else start its download. The preview SHALL name that action ("Add and use", "Add and download 14.4 GB"). When a different recipe is saved under the same id, the preview SHALL say so and the action SHALL read "Replace and use" or "Replace and download 14.4 GB". A recipe that is already saved SHALL be shown as its row.

#### Scenario: Add and download
- **GIVEN** a preview of a recipe that is not saved and not downloaded
- **WHEN** the user presses Enter
- **THEN** the recipe is saved, its download starts, the search field is cleared and the highlight is on the recipe's row

#### Scenario: Add and use
- **GIVEN** a preview of a recipe that is not saved and whose files are on disk
- **WHEN** the user presses Enter
- **THEN** the recipe is saved, becomes the chosen model, and the picker closes

#### Scenario: Different recipe saved under the id
- **GIVEN** a different recipe is saved under the previewed recipe's id
- **WHEN** the preview is shown
- **THEN** it says a different recipe with that id is saved, and the action reads "Replace and use"

#### Scenario: Recipe already saved
- **WHEN** the user pastes the link of a recipe that is already saved unchanged
- **THEN** the picker shows that recipe's row, and Enter acts on it

### Requirement: Preview of a recipe several providers run
A preview SHALL name the recipe's provider type and, for a recipe that would use its pin, the pinned artifact. When more than one provider runs the previewed recipe, the action SHALL read "Add", and Enter SHALL save the recipe, clear the search field and highlight its first row, without picking or downloading. For a recipe no provider runs, the preview SHALL show the agent's problem text and Enter SHALL do nothing.

#### Scenario: Preview names the provider type
- **WHEN** the user pastes the link of a recipe for `llama_cpp+club3090` that would use its pin
- **THEN** the preview shows the provider type `llama_cpp+club3090` and the pinned artifact

#### Scenario: Preview of a recipe two providers run
- **GIVEN** a preview of an unsaved recipe that the providers `llama_cpp` and `fubar` both run
- **WHEN** the user presses Enter
- **THEN** the recipe is saved, the search field is cleared, the highlight is on the recipe's first row, and no model is chosen

#### Scenario: Preview of a recipe no provider runs
- **GIVEN** a preview of a recipe for `llama_cpp+club3090` without a pin, and no provider of that type
- **WHEN** the user presses Enter
- **THEN** the preview shows that no provider of type `llama_cpp+club3090` is set up, and nothing is saved

### Requirement: Recipe details
In the main window's picker, Cmd/Ctrl+I on a highlighted recipe row, or the row's button "About this recipe", SHALL replace the list with what is known of the recipe: title, status, origin and source, model files, size and state, requirements with the fit, the options it sets, caveats and measured results. It SHALL hold facts only; options are chosen on the row. Escape and "Back to the list" SHALL return to the list with the highlight on that recipe. A recipe of another machine SHALL have none. The quick panel's model sheet SHALL NOT offer details.

#### Scenario: Open and leave details
- **GIVEN** the highlight is on a recipe row in the main window's picker
- **WHEN** the user presses Cmd/Ctrl+I and then Escape
- **THEN** the details are shown, then the list again with the highlight on that recipe

#### Scenario: Details list the options
- **WHEN** the details of a recipe with `n_ctx = 262144` and `kv_cache_type_k = "q4_0"` are shown
- **THEN** both options are listed with their values

#### Scenario: Quick panel
- **WHEN** the user presses Cmd/Ctrl+I on a recipe row in the quick panel's model sheet
- **THEN** nothing changes

### Requirement: Details show the provider
The recipe details SHALL show the recipe's provider type and the provider the row is for, and for a recipe on a host-added provider the pinned artifact, the signer the recipe names and whether the artifact is trusted.

#### Scenario: Details of a pinned recipe
- **WHEN** the details of a recipe on a host-added provider whose artifact is trusted are shown
- **THEN** they show the provider type, the artifact with its digest, and that it is trusted

### Requirement: Sharing and removing from the details
The details SHALL offer "Copy link" (the recipe's `qmt://recipe/` link) and "Copy as TOML" (its document), each confirmed where the button is. For a saved recipe they SHALL offer "Remove", which asks in place `Remove "<title>"?` with "Remove" and "Cancel", states that downloaded files are kept, and on "Remove" deletes the saved recipe and returns to the list. A catalog recipe SHALL have no "Remove".

#### Scenario: Copy the link
- **WHEN** the user chooses "Copy link" in a recipe's details
- **THEN** the clipboard holds the recipe's `qmt://recipe/` link and the button shows it was copied

#### Scenario: Remove a saved recipe
- **GIVEN** the details of the saved recipe "Qwen4 35B · 24 GB"
- **WHEN** the user chooses "Remove" and confirms
- **THEN** the recipe is removed, the list is shown, and its model file is listed as a cached file marked "No recipe"

#### Scenario: Catalog recipe
- **WHEN** the details of a catalog recipe are shown
- **THEN** there is no "Remove" action

### Requirement: A cached file covered by a recipe is listed once
A cached GGUF file whose default recipe is listed SHALL NOT have a row of its own, in the groups or in search results. A cached GGUF file without a recipe SHALL keep its row and, when the agent says recipes apply to it, show a "No recipe" mark that explains, on hover or keyboard focus, that it runs with the provider's defaults. The mark SHALL be shown only with agents that support recipes.

#### Scenario: Covered file
- **GIVEN** the agent lists a cached file whose default recipe is "Qwen4 35B · 24 GB"
- **WHEN** the user opens the model picker
- **THEN** the recipe's row is listed and the file has no row of its own

#### Scenario: File without a recipe
- **GIVEN** the agent lists a cached file that recipes apply to, without a default recipe
- **WHEN** the user opens the model picker
- **THEN** the file's row shows the "No recipe" mark

#### Scenario: Agent without recipe support
- **GIVEN** an agent that does not advertise the recipe methods
- **WHEN** the user opens the model picker
- **THEN** cached files are listed as before, without a "No recipe" mark, and a pasted URL is treated as search text

#### Scenario: File under another engine
- **GIVEN** the agent lists a cached file under a provider recipes do not apply to
- **WHEN** the user opens the model picker
- **THEN** the file's row is listed without a "No recipe" mark
