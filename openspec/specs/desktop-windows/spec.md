# desktop-windows Specification

## Purpose

How QueryMT Desktop opens its main window and its quick panel window: what the user gets at startup, when a window is asked for again before it has appeared, and when the desktop refuses to open one.

## Requirements

### Requirement: Main window at startup
Started without `--quick`, the app SHALL open one main window and bring the app to the front. The quick panel's shortcut, tray icon and `--quick` forwarding SHALL work from the moment that window is open. Started with `--quick` and no running instance, the app SHALL open the quick panel and no main window.

#### Scenario: Normal start opens the main window
- **WHEN** the app is started without `--quick`
- **THEN** one main window titled "QueryMT" appears in front, and pressing the quick panel shortcut afterwards opens the panel

#### Scenario: Panel-only start opens no main window
- **GIVEN** no instance of the app is running
- **WHEN** the app is started with `--quick`
- **THEN** the quick panel appears and no main window is open

### Requirement: Startup fails loudly without a window
When the main window cannot be opened at startup, the app SHALL exit with a non-zero status and an error that says the window could not be opened and why. It SHALL NOT keep running without a window.

#### Scenario: The desktop refuses the main window at startup
- **WHEN** the app is started without `--quick` and the desktop refuses to open the window
- **THEN** the process ends with a non-zero status and its error output names the failure to open the window

### Requirement: One main window
A request for the main window (the tray menu, an invite link, a second launch, the quick panel's "open in main window") SHALL reopen it when it is closed and bring it to the front. Requests that arrive while the main window is still opening SHALL NOT open another window; what each of them asked for SHALL be applied, in the order they arrived, once the window is open.

#### Scenario: Reopen the closed main window
- **GIVEN** the app runs in the background with the main window closed
- **WHEN** the user chooses to open the main window from the tray
- **THEN** one main window opens and comes to the front

#### Scenario: Two requests while the main window opens
- **GIVEN** the main window is closed
- **WHEN** the tray asks for the main window and, before it has appeared, the quick panel asks to open session A in it
- **THEN** exactly one main window opens, and it shows session A

#### Scenario: Main window already open
- **GIVEN** the main window is open
- **WHEN** the quick panel asks to open session A in it
- **THEN** the same window shows session A and comes to the front, and no window is opened

### Requirement: A failed reopen leaves the app running
When the main window cannot be reopened, the app SHALL log a warning and keep running, with the quick panel and the tray still working. What the failed requests asked for SHALL be dropped. A later request SHALL try to open the window again.

#### Scenario: Reopen is refused, then succeeds
- **GIVEN** the main window is closed
- **WHEN** a request to open it fails, and the user asks again later
- **THEN** the first request leaves a warning in the log and no window, the app keeps running, and the second request opens the main window

### Requirement: One quick panel
A request to show the quick panel while it is closed SHALL open one panel window. A request to show it again before it has appeared SHALL NOT open a second one. A request to dismiss or toggle it before it has appeared SHALL cancel the opening, so that no panel is left on screen.

#### Scenario: Show twice before the panel appears
- **GIVEN** the quick panel is closed
- **WHEN** the panel is asked to show twice before its window has appeared
- **THEN** exactly one panel window opens

#### Scenario: Toggle before the panel appears
- **GIVEN** the quick panel is closed
- **WHEN** the shortcut toggles the panel twice before its window has appeared
- **THEN** no panel window is left open, and the next toggle opens the panel with the same session and draft as before

### Requirement: The quick panel falls back to a normal window
Where the desktop refuses the panel's preferred kind of window (an overlay surface on Wayland), the app SHALL open the panel as a normal window instead. When every kind is refused, the app SHALL log a warning, open no panel and keep running, and a later request SHALL try again.

#### Scenario: Overlay surface refused
- **GIVEN** a Wayland desktop that refuses overlay surfaces, such as GNOME
- **WHEN** the user summons the quick panel
- **THEN** the panel opens as a normal window and takes keyboard focus

#### Scenario: Every window kind refused
- **WHEN** the user summons the quick panel and the desktop refuses every kind of window the panel can use
- **THEN** no panel appears, a warning is logged, the app keeps running, and summoning the panel again tries once more
