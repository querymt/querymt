# desktop-ui-driver Specification

## Purpose

A developer-only way to drive the running QueryMT Desktop app from a script or a coding agent (clicks, typing, screenshots), so a UI change can be checked in the real app. It is never available in the builds users install.

## Requirements

### Requirement: The driver starts only when asked for in a debug build
The app SHALL accept driver commands only when all three hold: it was built with the `driver` Cargo feature, it is a debug build, and the environment variable `GPUI_KIT_DRIVER` is `stdin` or `socket:<path>`. In every other case the app SHALL start and behave as it does without the driver, and SHALL read no commands from standard input or any socket.

#### Scenario: Debug build with the feature and the variable
- **WHEN** a debug build with the `driver` feature is started with `GPUI_KIT_DRIVER=stdin` and the line `windows` on standard input
- **THEN** the app writes one JSON line with `"ok":true` that lists the main window, and quits when its input ends

#### Scenario: Variable set on a build without the feature
- **WHEN** a build without the `driver` feature is started with `GPUI_KIT_DRIVER=stdin`
- **THEN** the app starts normally, reads nothing from standard input and stays open when its input ends

#### Scenario: Feature built in but the variable unset
- **WHEN** a debug build with the `driver` feature is started with `GPUI_KIT_DRIVER` unset
- **THEN** the app starts normally and accepts no driver commands

### Requirement: Shipped builds never offer the driver
The installers and bundles of QueryMT Desktop and the web build SHALL be built without the `driver` feature. A release build SHALL NOT start the driver even when it was built with the feature and `GPUI_KIT_DRIVER` is set.

#### Scenario: Release build with the feature
- **WHEN** a release build that has the `driver` feature is started with `GPUI_KIT_DRIVER=stdin`
- **THEN** the app starts normally and accepts no driver commands

#### Scenario: Packaged app
- **WHEN** the packaging and web build commands are inspected
- **THEN** none of them enables the `driver` feature

### Requirement: The main window is driven
With the driver running, the main window SHALL be listed by the driver, SHALL take its pointer and keyboard input, and on macOS and Linux SHALL be saved to a screenshot on request. A main window reopened later SHALL be driven as well.

#### Scenario: Type into the composer and take a screenshot
- **GIVEN** the driver is running and the main window shows a session
- **WHEN** the script sends `click id:composer-input`, `type hello` and `screenshot <file>.png`
- **THEN** each command replies with `"ok":true`, the composer holds "hello", and the PNG shows the main window with that text

### Requirement: The quick panel is not driven
The quick panel window SHALL NOT be listed by the driver and SHALL NOT take driver input. Started with `--quick` and no main window, the app SHALL NOT start the driver.

#### Scenario: Panel open beside the main window
- **GIVEN** the driver is running and the quick panel is open
- **WHEN** the script sends `windows`
- **THEN** the reply lists the main window and not the quick panel

### Requirement: Primary controls have stable ids
In a build with the `driver` feature, the composer input SHALL be found by `id:composer-input`, the send button by `id:composer-send`, and each page entry of the sidebar by an id equal to its visible label. These ids SHALL be the ones the app's UI tests and film scenes use for the same controls.

#### Scenario: Go to a page by its sidebar entry
- **GIVEN** the driver is running and the sidebar is expanded
- **WHEN** the script sends `click id:Mesh`
- **THEN** the reply has `"ok":true` and the main window shows the Mesh page

#### Scenario: Send a prompt by id
- **GIVEN** the driver is running, the main window shows a session and the composer holds text
- **WHEN** the script sends `click id:composer-send`
- **THEN** the reply has `"ok":true` and the prompt is sent
